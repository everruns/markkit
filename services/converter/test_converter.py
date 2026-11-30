import json, os, tempfile, unittest, uuid
from pathlib import Path
from converter import Artifacts, Converter, Database, Failure, http_server


class ConversionTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        root = Path(self.temp.name)
        self.db = Database("sqlite://" + str(root / "jobs.db"))
        self.schema = None
        if url := os.getenv("TEST_CONVERTER_DATABASE_URL"):
            import psycopg
            from urllib.parse import urlsplit, urlunsplit, parse_qsl, urlencode, quote

            self.schema = "test_converter_" + uuid.uuid4().hex
            with psycopg.connect(url) as connection:
                connection.execute("CREATE SCHEMA " + self.schema)
            parts = urlsplit(url)
            scoped = urlunsplit(
                parts._replace(
                    query=urlencode(
                        [
                            *parse_qsl(parts.query),
                            ("options", "-c search_path=" + self.schema),
                        ],
                        quote_via=quote,
                    )
                )
            )
            self.db = Database(scoped)
        self.store = Artifacts(root / "artifacts")
        self.converter = Converter(
            self.db,
            self.store,
            str(Path(__file__).resolve().parents[2] / "target/debug/markkit"),
        )

    def tearDown(self):
        if self.schema:
            import psycopg

            with psycopg.connect(
                os.environ["TEST_CONVERTER_DATABASE_URL"]
            ) as connection:
                connection.execute("DROP SCHEMA " + self.schema + " CASCADE")
        self.temp.cleanup()

    def test_http_authorization_and_ready_result(self):
        import base64, threading, urllib.request, urllib.error

        server = http_server(self.converter, "test-only", "127.0.0.1", 0)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        base = "http://127.0.0.1:" + str(server.server_port)

        def request(path, tenant="org-a", token="test-only", body=None):
            req = urllib.request.Request(
                base + path,
                json.dumps(body).encode() if body else None,
                {"Authorization": "Bearer " + token, "X-Everruns-Org": tenant},
            )
            with urllib.request.urlopen(req, timeout=3) as response:
                return response.status, json.load(response)

        try:
            status, job = request(
                "/v1/conversions",
                body={
                    "content_base64": base64.b64encode(
                        b"<doclang><text>Invoice 42</text></doclang>"
                    ).decode(),
                    "file_name": "invoice.dclg",
                },
            )
            self.assertEqual(status, 202)
            self.converter.work_once("cpu")
            status, ready = request("/v1/conversions/" + job["id"])
            self.assertEqual(status, 200)
            self.assertIn("Invoice 42", ready["result"]["markdown"])
            for tenant, token, expected in [
                ("org-b", "test-only", 404),
                ("org-a", "wrong", 401),
            ]:
                with self.assertRaises(urllib.error.HTTPError) as caught:
                    request("/v1/conversions/" + job["id"], tenant, token)
                self.assertEqual(caught.exception.code, expected)
        finally:
            server.shutdown()
            server.server_close()
            thread.join()

    def test_concurrent_claims_and_expired_lease_recovery(self):
        from concurrent.futures import ThreadPoolExecutor

        job = self.converter.submit("org-a", b"Hello", "hello.txt")
        with ThreadPoolExecutor(max_workers=4) as workers:
            claimed = list(workers.map(lambda _: self.db.claim("cpu"), range(4)))
        self.assertEqual(sum(row is not None for row in claimed), 1)
        original = next(row for row in claimed if row)
        with self.db.connect() as connection:
            connection.execute(
                "UPDATE document_conversion_jobs SET lease_until=0 WHERE id=?",
                (job["id"],),
            )
        resumed = self.db.claim("cpu")
        self.assertNotEqual(resumed["lease"], original["lease"])
        with self.assertRaises(Failure):
            self.db.update(original, status="ready")
        self.assertEqual(resumed["attempts"], 1)

    def test_tenant_scoped_idempotency(self):
        a = self.converter.submit("org-a", b"Hello", "hello.txt")
        b = self.converter.submit("org-a", b"Hello", "hello.txt")
        other = self.converter.submit("org-b", b"Hello", "hello.txt")
        self.assertEqual(a["id"], b["id"])
        self.assertNotEqual(a["id"], other["id"])
        self.assertIsNone(self.db.get("org-b", a["id"]))

    def test_real_cpu_image_and_pdf_preprocessing(self):
        import io
        from PIL import Image
        import pypdfium2

        png = io.BytesIO()
        Image.new("RGB", (8, 8), "white").save(png, format="PNG")
        pdf = io.BytesIO()
        with pypdfium2.PdfDocument.new() as document:
            page = document.new_page(72, 72)
            page.close()
            document.save(pdf)
        for filename, data, dimensions in [
            ("scan.png", png.getvalue(), (8, 8)),
            ("scan.pdf", pdf.getvalue(), (144, 144)),
        ]:
            with self.subTest(filename=filename):
                job = self.converter.submit("org-a", data, filename, mode="visual")
                self.assertTrue(self.converter.work_once("cpu"))
                row = self.db.get("org-a", job["id"])
                self.assertEqual(row["pool"], "gpu", row["error"])
                self.assertEqual(row["page_count"], 1)
                with Image.open(
                    io.BytesIO(self.store.get(row, "page-0.png"))
                ) as rendered:
                    self.assertEqual(rendered.size, dimensions)

    def test_image_frames_orientation_and_transparency(self):
        import io
        from PIL import Image

        transparent = io.BytesIO()
        Image.new("RGBA", (8, 8), (255, 0, 0, 0)).save(transparent, format="PNG")
        tiff = io.BytesIO()
        Image.new("RGB", (4, 4), "white").save(
            tiff,
            format="TIFF",
            save_all=True,
            append_images=[Image.new("RGB", (4, 4), "black")],
        )
        photo = io.BytesIO()
        exif = Image.Exif()
        exif[274] = 6
        Image.new("RGB", (3, 2), "white").save(photo, format="JPEG", exif=exif)
        for filename, data, count, size in [
            ("transparent.png", transparent.getvalue(), 1, (8, 8)),
            ("stack.tiff", tiff.getvalue(), 2, (4, 4)),
            ("rotated.jpg", photo.getvalue(), 1, (2, 3)),
        ]:
            with self.subTest(filename=filename):
                job = self.converter.submit("org-a", data, filename, mode="visual")
                self.converter.work_once("cpu")
                row = self.db.get("org-a", job["id"])
                self.assertEqual(row["pool"], "gpu", row["error"])
                self.assertEqual(row["page_count"], count)
                with Image.open(io.BytesIO(self.store.get(row, "page-0.png"))) as image:
                    self.assertEqual(image.size, size)
                    if filename == "transparent.png":
                        self.assertEqual(image.getpixel((0, 0)), (255, 255, 255))
                if count == 2:
                    with Image.open(
                        io.BytesIO(self.store.get(row, "page-1.png"))
                    ) as image:
                        self.assertEqual(image.getpixel((0, 0)), (0, 0, 0))

    def test_content_type_survives_the_service_boundary(self):
        job = self.converter.submit(
            "org-a",
            b"<h1>Title</h1><p>Visible body</p>",
            "-report",
            content_type="text/html",
        )
        self.converter.work_once("cpu")
        ready = self.db.get("org-a", job["id"])
        self.assertEqual(ready["status"], "ready")
        result = json.loads(self.store.get(ready, ready["result_key"]))
        self.assertEqual(result["format"], "html")
        self.assertIn("# Title", result["markdown"])

    def test_real_markkit_conversion_survives_service_restart(self):
        job = self.converter.submit(
            "org-a",
            b"<doclang><heading>Invoice</heading><text>Total 42</text></doclang>",
            "invoice.dclg",
        )
        self.assertTrue(self.converter.work_once("cpu"))
        restarted = Database(self.db.url)
        ready = restarted.get("org-a", job["id"])
        self.assertEqual(ready["status"], "ready")
        result = json.loads(self.store.get(ready, ready["result_key"]))
        self.assertIn("Total 42", result["markdown"])
        self.assertEqual(result["document"]["ir_version"], 3)
        self.assertTrue(result["fragments"])
        self.assertEqual(result["representation_id"], job["id"])

    def test_stale_worker_cannot_publish(self):
        job = self.converter.submit("org-a", b"Hello", "hello.txt")
        claimed = self.db.claim("cpu")
        with self.db.connect() as c:
            c.execute(
                "UPDATE document_conversion_jobs SET lease='another-worker' WHERE id=?",
                (job["id"],),
            )
        with self.assertRaises(Failure):
            self.converter.complete(
                claimed, {"markdown": "stale"}, json.loads(claimed["config"])
            )
        self.assertNotEqual(self.db.get("org-a", job["id"])["status"], "ready")

    def test_artifacts_are_write_once(self):
        job = self.converter.submit("org-a", b"Hello", "hello.txt")
        self.store.put(job, "page-0.dclg", b"first")
        self.store.put(job, "page-0.dclg", b"stale overwrite")
        self.assertEqual(self.store.get(job, "page-0.dclg"), b"first")

    def test_cancel_fences_completion(self):
        job = self.converter.submit("org-a", b"Hello", "hello.txt")
        claimed = self.db.claim("cpu")
        with self.db.connect() as c:
            c.execute(
                "UPDATE document_conversion_jobs SET status='cancelled' WHERE id=?",
                (job["id"],),
            )
        with self.assertRaises(Failure):
            self.db.update(claimed, status="ready")

    def test_inference_transport_contract_truncation_and_redirects(self):
        import http.server, threading, urllib.error
        from unittest.mock import patch

        state = {"finish": "stop", "redirect": False, "requests": []}

        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def do_POST(self):
                state["requests"].append(
                    json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                )
                if state["redirect"]:
                    self.send_response(302)
                    self.send_header("Location", "/capture")
                    self.end_headers()
                    return
                data = json.dumps(
                    {
                        "choices": [
                            {
                                "finish_reason": state["finish"],
                                "message": {
                                    "content": "<doclang><text>Visible</text></doclang>"
                                },
                            }
                        ]
                    }
                ).encode()
                self.send_response(200)
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)

        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            with patch.dict(
                os.environ,
                {
                    "CONVERTER_VLM_URL": f"http://127.0.0.1:{server.server_port}",
                    "CONVERTER_SERVED_REVISION": "pinned-test-revision",
                },
            ):
                config = {"model": "500m", "model_revision": "pinned-test-revision"}
                raw = self.converter.infer(b"image fixture", config)
                self.assertIn(b"Visible", raw)
                self.assertEqual(
                    state["requests"][0]["mm_processor_kwargs"], {"fine_route": True}
                )
                self.assertFalse(state["requests"][0]["skip_special_tokens"])
                state["finish"] = "length"
                with self.assertRaisesRegex(Failure, "model_output_incomplete"):
                    self.converter.infer(b"image", config)
                state["redirect"] = True
                with self.assertRaises(urllib.error.HTTPError) as caught:
                    self.converter.infer(b"image", config)
                self.assertEqual(caught.exception.code, 302)
        finally:
            server.shutdown()
            server.server_close()
            thread.join()

    def test_missing_gpu_pin_fails_closed(self):
        job = self.converter.submit("org-a", b"fake", "scan.png", mode="visual")
        claimed = self.db.claim("cpu")
        self.db.update(claimed, pool="gpu", status="pending", page_count=1)
        claimed = self.db.claim("gpu")
        with self.assertRaisesRegex(Failure, "model_revision_required"):
            self.converter.process(claimed)

    def test_errors_do_not_store_document_or_stderr(self):
        job = self.converter.submit("org-a", b"PRIVATE SOURCE", "bad.dclg")
        self.converter.work_once("cpu")
        row = self.db.get("org-a", job["id"])
        self.assertEqual(row["error"], "native_conversion_failed")
        self.assertNotIn("PRIVATE", str(row))


if __name__ == "__main__":
    unittest.main()
