"""Durable document conversion API and CPU/GPU workers.

Markkit owns parsing/IR. PostgreSQL and shared artifact storage allow workers on
separate nodes. SQLite and a local directory are a single-host development mode.
Only the platform may submit work; tenant scope is mandatory on every job read.
"""

from __future__ import annotations
import argparse, base64, binascii, contextlib, hashlib, http.server, json, os
from pathlib import Path
import sqlite3, subprocess, tempfile, threading, time, uuid, urllib.request, urllib.error

MAX_INPUT = 8 * 1024 * 1024
MAX_OUTPUT = 32 * 1024 * 1024
MAX_PAGES = 200
LEASE_SECONDS = 180


class Failure(Exception):
    pass


class Database:
    def __init__(self, url):
        self.url = url
        self.pg = url.startswith(("postgres://", "postgresql://"))
        with self.connect() as c:
            if self.pg:
                c.execute("SELECT pg_advisory_xact_lock(610338401)")
            c.execute("""CREATE TABLE IF NOT EXISTS document_conversion_jobs (
                id TEXT PRIMARY KEY, tenant TEXT NOT NULL, config TEXT NOT NULL,
                status TEXT NOT NULL, pool TEXT NOT NULL, attempts INTEGER NOT NULL DEFAULT 0,
                lease TEXT, lease_until DOUBLE PRECISION, available DOUBLE PRECISION NOT NULL DEFAULT 0, created DOUBLE PRECISION NOT NULL,
                error TEXT, result_key TEXT, progress INTEGER NOT NULL DEFAULT 0, page_count INTEGER NOT NULL DEFAULT 0)""")
            c.execute(
                "CREATE INDEX IF NOT EXISTS document_conversion_due ON document_conversion_jobs(pool,status,created)"
            )

    @contextlib.contextmanager
    def connect(self):
        if self.pg:
            import psycopg
            from psycopg.rows import dict_row

            connection = psycopg.connect(self.url, row_factory=dict_row)
        else:
            connection = sqlite3.connect(self.url.removeprefix("sqlite://"), timeout=30)
            connection.row_factory = sqlite3.Row

        class Cursor:
            def execute(_, sql, args=()):
                return connection.execute(
                    sql.replace("?", "%s") if self.pg else sql, args
                )

        try:
            yield Cursor()
            connection.commit()
        except BaseException:
            connection.rollback()
            raise
        finally:
            connection.close()

    def get(self, tenant, identifier):
        with self.connect() as c:
            row = c.execute(
                "SELECT * FROM document_conversion_jobs WHERE tenant=? AND id=?",
                (tenant, identifier),
            ).fetchone()
            return dict(row) if row else None

    def claim(self, pool):
        with self.connect() as c:
            if not self.pg:
                c.execute("BEGIN IMMEDIATE")
            sql = "SELECT * FROM document_conversion_jobs WHERE pool=? AND available<=? AND (status='pending' OR (status='running' AND lease_until<?)) ORDER BY created LIMIT 1"
            if self.pg:
                sql += " FOR UPDATE SKIP LOCKED"
            row = c.execute(sql, (pool, time.time(), time.time())).fetchone()
            if not row:
                return None
            row = dict(row)
            lease = uuid.uuid4().hex
            c.execute(
                "UPDATE document_conversion_jobs SET status='running',lease=?,lease_until=?,attempts=attempts+1 WHERE id=?",
                (lease, time.time() + LEASE_SECONDS, row["id"]),
            )
            row["lease"] = lease
            return row

    def update(self, job, **fields):
        allowed = {
            "status",
            "pool",
            "progress",
            "page_count",
            "error",
            "lease_until",
            "result_key",
            "available",
        }
        if not fields or not set(fields) <= allowed:
            raise Failure("invalid_job_update")
        with self.connect() as c:
            cursor = c.execute(
                "UPDATE document_conversion_jobs SET "
                + ",".join(k + "=?" for k in fields)
                + " WHERE id=? AND lease=? AND status='running' AND lease_until>?",
                (*fields.values(), job["id"], job["lease"], time.time()),
            )
            if cursor.rowcount != 1:
                raise Failure("job_lease_lost")


class Artifacts:
    def __init__(self, root, bucket=None):
        self.root = Path(root)
        self.bucket = bucket
        if bucket:
            import boto3

            self.s3 = boto3.client(
                "s3", endpoint_url=os.getenv("CONVERTER_S3_ENDPOINT")
            )
        else:
            self.root.mkdir(parents=True, exist_ok=True)

    def key(self, job, name):
        if not job["id"].isalnum() or "/" in name or ".." in name:
            raise Failure("invalid_artifact_key")
        return "document-conversions/" + job["id"] + "/" + name

    def put(self, job, name, data):
        if len(data) > MAX_OUTPUT:
            raise Failure("artifact_exceeds_limit")
        key = self.key(job, name)
        if self.bucket:
            try:
                self.s3.put_object(
                    Bucket=self.bucket, Key=key, Body=data, IfNoneMatch="*"
                )
            except self.s3.exceptions.ClientError as error:
                if error.response["ResponseMetadata"]["HTTPStatusCode"] != 412:
                    raise
        else:
            target = self.root / key
            target.parent.mkdir(parents=True, exist_ok=True)
            temp = target.with_name(target.name + "." + uuid.uuid4().hex)
            temp.write_bytes(data)
            try:
                os.link(temp, target)
            except FileExistsError:
                pass
            finally:
                temp.unlink()

    def get(self, job, name):
        key = self.key(job, name)
        if self.bucket:
            try:
                response = self.s3.get_object(Bucket=self.bucket, Key=key)
                with response["Body"] as stream:
                    data = stream.read(MAX_OUTPUT + 1)
            except self.s3.exceptions.NoSuchKey:
                return None
        else:
            try:
                with (self.root / key).open("rb") as stream:
                    data = stream.read(MAX_OUTPUT + 1)
            except FileNotFoundError:
                return None
        if len(data) > MAX_OUTPUT:
            raise Failure("artifact_exceeds_limit")
        return data


class Converter:
    def __init__(self, db, artifacts, binary="markkit"):
        self.db, self.artifacts, self.binary = db, artifacts, binary

    def submit(
        self, tenant, data, filename, mode="native", model="500m", content_type=None
    ):
        if not tenant or len(tenant) > 128 or len(data) > MAX_INPUT:
            raise Failure("invalid_input")
        if mode not in ("native", "visual", "auto") or model not in ("500m", "2b"):
            raise Failure("unsupported_conversion_profile")
        if not filename or len(filename) > 255 or "/" in filename or "\\" in filename:
            raise Failure("invalid_file_name")
        if content_type is not None and (
            not isinstance(content_type, str) or len(content_type) > 128
        ):
            raise Failure("invalid_content_type")
        config = dict(
            content_type=content_type,
            native_revision=os.getenv("MARKKIT_REVISION", "development"),
            filename=filename,
            mode=mode,
            model=model,
            profile="markkit-ir-3/granite-v2/1",
            source_digest=hashlib.sha256(data).hexdigest(),
            model_revision=os.getenv("GRANITE_" + model.upper() + "_REVISION"),
        )
        encoded = json.dumps(config, sort_keys=True)
        identifier = hashlib.sha256((tenant + "\0" + encoded).encode()).hexdigest()
        job = dict(id=identifier, tenant=tenant)
        # Content-addressed, tenant-scoped immutable inputs precede the queue row.
        self.artifacts.put(job, "input", data)
        with self.db.connect() as c:
            c.execute(
                "INSERT INTO document_conversion_jobs(id,tenant,config,status,pool,created) VALUES(?,?,?,'pending','cpu',?) ON CONFLICT(id) DO NOTHING",
                (identifier, tenant, encoded, time.time()),
            )
        return self.db.get(tenant, identifier)

    def bridge(self, data, filename, content_type=None):
        # The OS subprocess deadline supplies a hard bound around native parsers.
        with tempfile.TemporaryFile() as output, tempfile.TemporaryFile() as errors:
            result = subprocess.run(
                [
                    self.binary,
                    "document",
                    "--file-name=" + filename,
                    "--max-input-size",
                    str(MAX_INPUT),
                    "--max-output-size",
                    str(MAX_OUTPUT),
                    "--max-nodes",
                    "250000",
                    "--max-nesting-depth",
                    "128",
                    "--timeout",
                    "90",
                    *(["--content-type=" + content_type] if content_type else []),
                ],
                input=data,
                stdout=output,
                stderr=errors,
                timeout=100,
            )
            if result.returncode:
                raise Failure("native_conversion_failed")
            output.seek(0)
            payload = output.read(MAX_OUTPUT + 1)
        if len(payload) > MAX_OUTPUT:
            raise Failure("converted_document_exceeds_limit")
        return json.loads(payload)

    def prepare_pages(self, job, data, filename, route_gpu=True):
        import io
        from PIL import Image, ImageOps

        content_type = (
            (json.loads(job["config"]).get("content_type") or "")
            .split(";", 1)[0]
            .strip()
            .lower()
        )
        if (
            content_type == "application/pdf"
            or filename.lower().endswith(".pdf")
            or data.startswith(b"%PDF-")
        ):
            import pypdfium2

            with pypdfium2.PdfDocument(data) as pdf:
                if len(pdf) > MAX_PAGES:
                    raise Failure("page_limit_exceeded")
                for index in range(len(pdf)):
                    # Page rendering is bounded before allocating the bitmap.
                    page = pdf[index]
                    try:
                        w, h = page.get_size()
                        if w <= 0 or h <= 0 or w * h * 4 > 24_000_000:
                            raise Failure("page_pixel_limit_exceeded")
                        # Match native Markkit's page-content-only policy.
                        bitmap = page.render(
                            scale=2, draw_annots=False, may_draw_forms=False
                        )
                        try:
                            image = bitmap.to_pil()
                            buffer = io.BytesIO()
                            image.save(buffer, format="PNG")
                            self.artifacts.put(
                                job, f"page-{index}.png", buffer.getvalue()
                            )
                        finally:
                            bitmap.close()
                    finally:
                        page.close()
                count = len(pdf)
        else:
            with Image.open(io.BytesIO(data)) as image:
                count = getattr(image, "n_frames", 1)
                if count > MAX_PAGES:
                    raise Failure("page_limit_exceeded")
                if count > 1 and image.format != "TIFF":
                    raise Failure("animated_image_not_supported")
                for index in range(count):
                    image.seek(index)
                    if image.width * image.height > 24_000_000:
                        raise Failure("page_pixel_limit_exceeded")
                    # Render visible pixels: honor display orientation and flatten
                    # alpha on paper white, rather than exposing hidden RGB data.
                    with ImageOps.exif_transpose(image) as oriented:
                        with oriented.convert("RGBA") as rgba:
                            with Image.new("RGBA", rgba.size, "white") as background:
                                background.alpha_composite(rgba)
                                with background.convert("RGB") as rendered:
                                    buffer = io.BytesIO()
                                    rendered.save(buffer, format="PNG")
                    self.artifacts.put(job, f"page-{index}.png", buffer.getvalue())
        self.db.update(job, page_count=count, progress=0)
        if route_gpu:
            self.db.update(job, status="pending", pool="gpu")
        return count

    def infer(self, image, config):
        endpoint = os.environ["CONVERTER_VLM_URL"].rstrip("/")
        if os.environ.get("CONVERTER_SERVED_REVISION") != config["model_revision"]:
            raise Failure("serving_revision_mismatch")
        model = "ibm-granite/granite-docling-v2-" + config["model"]
        body = dict(
            model=model,
            messages=[
                dict(
                    role="user",
                    content=[
                        dict(
                            type="image_url",
                            image_url=dict(
                                url="data:image/png;base64,"
                                + base64.b64encode(image).decode()
                            ),
                        ),
                        dict(type="text", text="<doclang>"),
                    ],
                )
            ],
            temperature=0,
            max_tokens=16384,
            skip_special_tokens=False,
        )
        # Use a fixed fine route for 500M initially. Adaptive density routing is
        # a separate serving optimization; no accuracy assumption depends on it.
        if config["model"] == "500m":
            body["mm_processor_kwargs"] = {"fine_route": True}
        headers = {"Content-Type": "application/json"}
        if key := os.getenv("CONVERTER_VLM_TOKEN"):
            headers["Authorization"] = "Bearer " + key
        request = urllib.request.Request(
            endpoint + "/chat/completions", json.dumps(body).encode(), headers
        )

        class NoRedirect(urllib.request.HTTPRedirectHandler):
            def redirect_request(self, *args, **kwargs):
                return None

        with urllib.request.build_opener(NoRedirect).open(
            request, timeout=120
        ) as response:
            payload = response.read(MAX_OUTPUT + 1)
        if len(payload) > MAX_OUTPUT:
            raise Failure("model_response_exceeds_limit")
        result = json.loads(payload)["choices"][0]
        if result.get("finish_reason") != "stop":
            raise Failure("model_output_incomplete")
        return result["message"]["content"].encode()

    def process(self, job):
        config = json.loads(job["config"])
        data = self.artifacts.get(job, "input")
        if data is None:
            raise Failure("input_unavailable")
        if hashlib.sha256(data).hexdigest() != config["source_digest"]:
            raise Failure("input_digest_mismatch")
        if job["pool"] == "cpu":
            native = None
            if config["mode"] != "visual":
                try:
                    native = self.bridge(
                        data, config["filename"], config.get("content_type")
                    )
                except Failure:
                    if config["mode"] == "native":
                        raise
                pages = (native or {}).get("layout") or {}
                native_complete = not any(
                    not any(
                        span.get("text", "").strip() for span in page.get("spans", [])
                    )
                    for page in pages.get("pages", [])
                )
                if native and (
                    config["mode"] == "native"
                    or (native["markdown"].strip() and native_complete)
                ):
                    if native.get("format") == "pdf":
                        native["page_count"] = self.prepare_pages(
                            job, data, config["filename"], route_gpu=False
                        )
                    self.complete(job, native, config)
                    return
            self.prepare_pages(job, data, config["filename"])
            return
        if not config.get("model_revision"):
            raise Failure("model_revision_required")
        import xml.etree.ElementTree as ET

        combined = ET.Element("doclang", version="0.9")
        for index in range(job["page_count"]):
            raw = self.artifacts.get(job, f"page-{index}.dclg")
            if raw is None:
                image = self.artifacts.get(job, f"page-{index}.png")
                if image is None:
                    raise Failure("page_unavailable")
                raw = self.infer(image, config)
                # Markkit rejects DTDs, entity expansion and malformed predictions
                # before ElementTree assembles page content.
                self.bridge(raw, "prediction.dclg")
                self.artifacts.put(job, f"page-{index}.dclg", raw)
                raw = self.artifacts.get(job, f"page-{index}.dclg")
            page = ET.fromstring(raw)
            if index:
                ET.SubElement(combined, "page_break")
            mapping = {}
            for node in page.iter():
                if node.tag.startswith("{https://www.doclang.ai/ns/v0}"):
                    node.tag = node.tag.split("}", 1)[1]
                if node.tag == "thread":
                    old = node.attrib.get("thread_id")
                    mapping.setdefault(old, str(index * 1000000 + len(mapping) + 1))
            for node in page.iter():
                if (
                    node.tag in ("thread", "xref")
                    and node.attrib.get("thread_id") in mapping
                ):
                    node.set("thread_id", mapping[node.attrib["thread_id"]])
            # Page-specific head resolutions cannot be lifted into one global
            # head. Make them explicit before assembling the document.
            resolution = next(
                (n.attrib for n in page.iter() if n.tag == "default_resolution"), {}
            )
            for node in page.iter():
                locations = [child for child in node if child.tag == "location"]
                for axis, location in enumerate(locations):
                    location.attrib.setdefault(
                        "resolution",
                        resolution.get("width" if axis % 2 == 0 else "height", "512"),
                    )
            for child in page:
                if child.tag != "head":
                    combined.append(child)
            self.db.update(job, progress=index + 1)
        result = self.bridge(ET.tostring(combined), "converted.dclg")
        result["producer"] = dict(
            model="ibm-granite/granite-docling-v2-" + config["model"],
            revision=config["model_revision"],
            fine_route=config["model"] == "500m",
        )
        self.complete(job, result, config)

    def complete(self, job, result, config):
        result.setdefault("page_count", job.get("page_count", 0))
        result.update(
            representation_id=job["id"],
            source_digest=config["source_digest"],
            profile=config["profile"],
            conversion=config,
        )
        key = "result-" + job["lease"] + ".json"
        self.artifacts.put(job, key, json.dumps(result).encode())
        self.db.update(job, status="ready", error=None, result_key=key)

    def work_once(self, pool):
        job = self.db.claim(pool)
        if not job:
            return False
        done = threading.Event()

        def heartbeat():
            while not done.wait(30):
                try:
                    self.db.update(job, lease_until=time.time() + LEASE_SECONDS)
                except Exception:
                    return

        thread = threading.Thread(target=heartbeat, daemon=True)
        thread.start()
        try:
            self.process(job)
        except Exception as error:
            # Never persist parser stderr, upstream responses or document text.
            code = str(error) if isinstance(error, Failure) else "conversion_failed"
            try:
                self.db.update(
                    job,
                    status="pending" if job["attempts"] < 3 else "failed",
                    error=code,
                    available=time.time() + min(5 * (2 ** job["attempts"]), 300),
                )
            except Failure:
                pass
        finally:
            done.set()
            thread.join()
        return True


def http_server(converter, token, host, port):
    if not token:
        raise Failure("service_token_required")

    class Handler(http.server.BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def send_json(self, status, value):
            data = json.dumps(value).encode()
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def dispatch(self):
            if self.command == "GET" and self.path == "/health":
                return self.send_json(200, {"status": "ok"})
            import hmac

            if not hmac.compare_digest(
                self.headers.get("Authorization", ""), "Bearer " + token
            ):
                return self.send_json(401, {"error": "unauthorized"})
            tenant = self.headers.get("X-Everruns-Org", "")
            if not tenant:
                return self.send_json(400, {"error": "tenant_required"})
            if self.command == "POST" and self.path == "/v1/conversions":
                size = int(self.headers.get("Content-Length", "0"))
                if size <= 0 or size > 12 * 1024 * 1024:
                    return self.send_json(413, {"error": "input_exceeds_limit"})
                body = json.loads(self.rfile.read(size))
                data = base64.b64decode(body["content_base64"], validate=True)
                job = converter.submit(
                    tenant,
                    data,
                    body["file_name"],
                    body.get("mode", "native"),
                    body.get("model", "500m"),
                    body.get("content_type"),
                )
            else:
                prefix = "/v1/conversions/"
                if not self.path.startswith(prefix):
                    return self.send_json(404, {"error": "not_found"})
                parts = self.path[len(prefix) :].split("/")
                job = converter.db.get(tenant, parts[0])
                if (
                    job
                    and len(parts) == 3
                    and parts[1] == "pages"
                    and self.command == "GET"
                ):
                    page = int(parts[2])
                    if (
                        job["status"] != "ready"
                        or page < 0
                        or page >= job["page_count"]
                    ):
                        return self.send_json(404, {"error": "page_unavailable"})
                    data = converter.artifacts.get(job, f"page-{page}.png")
                    if data is None:
                        return self.send_json(404, {"error": "page_unavailable"})
                    self.send_response(200)
                    self.send_header("Content-Type", "image/png")
                    self.send_header("Content-Length", str(len(data)))
                    self.end_headers()
                    self.wfile.write(data)
                    return
                if len(parts) != 1:
                    return self.send_json(404, {"error": "not_found"})
                if not job:
                    return self.send_json(404, {"error": "not_found"})
                if self.command == "DELETE":
                    with converter.db.connect() as c:
                        c.execute(
                            "UPDATE document_conversion_jobs SET status='cancelled',lease=NULL WHERE id=? AND tenant=? AND status IN ('pending','running')",
                            (job["id"], tenant),
                        )
                    job = converter.db.get(tenant, job["id"])
                elif self.command != "GET":
                    return self.send_json(405, {"error": "method_not_allowed"})
            output = {
                k: job[k] for k in ("id", "status", "progress", "page_count", "error")
            }
            if job["status"] == "ready":
                output["result"] = json.loads(
                    converter.artifacts.get(job, job["result_key"])
                )
            self.send_json(200 if job["status"] == "ready" else 202, output)

        def do_GET(self):
            self.handle_request()

        def do_POST(self):
            self.handle_request()

        def do_DELETE(self):
            self.handle_request()

        def handle_request(self):
            self.connection.settimeout(30)
            try:
                self.dispatch()
            except (Failure, ValueError, KeyError, binascii.Error):
                self.send_json(400, {"error": "invalid_conversion_request"})
            except Exception:
                self.send_json(503, {"error": "conversion_unavailable"})

    return http.server.ThreadingHTTPServer((host, port), Handler)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("role", choices=["api", "cpu", "gpu"])
    parser.add_argument("--once", action="store_true")
    args = parser.parse_args()
    db = Database(
        os.environ.get("CONVERTER_DATABASE_URL", "sqlite://conversions.sqlite")
    )
    artifacts = Artifacts(
        os.environ.get("CONVERTER_STORAGE_ROOT", "artifacts"),
        os.getenv("CONVERTER_S3_BUCKET"),
    )
    converter = Converter(db, artifacts, os.getenv("MARKKIT_BIN", "markkit"))
    if args.role == "api":
        http_server(
            converter,
            os.environ.get("CONVERTER_TOKEN", ""),
            "0.0.0.0",
            int(os.getenv("PORT", "8090")),
        ).serve_forever()
    else:
        while True:
            worked = converter.work_once(args.role)
            if args.once:
                return
            if not worked:
                time.sleep(1)


if __name__ == "__main__":
    main()
