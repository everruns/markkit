use markkit_converter::{
    artifacts::Artifacts,
    config::{Mode, Model, Settings},
    database::Queue,
    worker::Converter,
};
use std::{sync::Arc, time::Duration};

async fn fixture() -> (tempfile::TempDir, Converter) {
    let dir = tempfile::tempdir().unwrap();
    let queue = Queue::connect(&format!(
        "sqlite://{}",
        dir.path().join("jobs.db").display()
    ))
    .await
    .unwrap();
    let artifacts = Artifacts::local(dir.path().join("artifacts")).unwrap();
    let settings = Settings {
        native_revision: "test-rust-build".into(),
        native_binary: env!("CARGO_BIN_EXE_markkit-converter").into(),
        native_timeout: Duration::from_secs(10),
        vlm_url: None,
        vlm_token: None,
        served_revision: None,
        small_revision: None,
        large_revision: None,
    };
    (
        dir,
        Converter {
            queue,
            artifacts,
            settings: Arc::new(settings),
        },
    )
}

#[tokio::test]
async fn real_native_conversion_publishes_a_durable_immutable_result() {
    let (_dir, converter) = fixture().await;
    let job = converter
        .submit(
            "org-a",
            b"<doclang><heading>Invoice</heading><text>Total 42</text></doclang>",
            "invoice.dclg",
            Mode::Native,
            Model::Small,
            None,
        )
        .await
        .unwrap();
    assert!(converter.work_once("cpu").await.unwrap());
    let ready = converter
        .queue
        .get("org-a", &job.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ready.status, "ready");
    let bytes = converter
        .artifacts
        .get(&job.id, ready.result_key.as_deref().unwrap())
        .await
        .unwrap()
        .unwrap();
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["document"]["ir_version"], 3);
    assert_eq!(value["representation_id"], job.id);
    assert!(value["markdown"].as_str().unwrap().contains("Total 42"));
}

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use http_body_util::BodyExt;
use markkit_converter::{Failure, config::PIN_500M, helper};
use serde_json::{Value, json};
use sha2::Digest;
use tower::ServiceExt;

async fn result(converter: &Converter, id: &str) -> Value {
    let job = converter.queue.get("org-a", id).await.unwrap().unwrap();
    assert_eq!(job.status, "ready", "{:?}", job);
    serde_json::from_slice(
        &converter
            .artifacts
            .get(id, job.result_key.as_deref().unwrap())
            .await
            .unwrap()
            .unwrap(),
    )
    .unwrap()
}
fn png() -> Vec<u8> {
    let image = image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
        3,
        2,
        image::Rgba([255, 0, 0, 0]),
    ));
    let mut bytes = std::io::Cursor::new(Vec::new());
    image.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
    bytes.into_inner()
}
fn pdf() -> Vec<u8> {
    let stream = "0 0 0 rg 10 10 30 30 re f BT /F1 12 Tf 10 55 Td (Hello) Tj ET";
    let objects=["<< /Type /Catalog /Pages 2 0 R >>".to_string(),"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 72 72] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>".into(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),format!("<< /Length {} >>\nstream\n{stream}\nendstream",stream.len())];
    let mut bytes = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, object) in objects.iter().enumerate() {
        offsets.push(bytes.len());
        bytes.extend_from_slice(format!("{} 0 obj\n{object}\nendobj\n", i + 1).as_bytes());
    }
    let xref = bytes.len();
    bytes.extend_from_slice(b"xref\n0 6\n0000000000 65535 f \n");
    for offset in offsets {
        bytes.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    bytes.extend_from_slice(
        format!("trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF").as_bytes(),
    );
    bytes
}

#[tokio::test]
async fn idempotency_tenant_scope_and_write_once_artifacts() {
    let (_dir, c) = fixture().await;
    let a = c
        .submit(
            "org-a",
            b"Hello",
            "hello.txt",
            Mode::Native,
            Model::Small,
            None,
        )
        .await
        .unwrap();
    let retry = c
        .submit(
            "org-a",
            b"Hello",
            "hello.txt",
            Mode::Native,
            Model::Small,
            None,
        )
        .await
        .unwrap();
    assert_eq!(a.id, retry.id);
    let b = c
        .submit(
            "org-b",
            b"Hello",
            "hello.txt",
            Mode::Native,
            Model::Small,
            None,
        )
        .await
        .unwrap();
    assert_ne!(a.id, b.id);
    assert!(c.queue.get("org-b", &a.id).await.unwrap().is_none());
    c.artifacts
        .put(&a.id, "input", b"replacement".to_vec())
        .await
        .unwrap();
    assert_eq!(
        c.artifacts.get(&a.id, "input").await.unwrap().unwrap(),
        b"Hello"
    );
    assert!(c.artifacts.get(&a.id, "../input").await.is_err());
    assert!(
        c.submit(
            "org-a",
            b"x",
            "../../secret",
            Mode::Native,
            Model::Small,
            None
        )
        .await
        .is_err()
    );
}
#[tokio::test]
async fn concurrent_claims_cancel_and_stale_completion_are_fenced() {
    let (_dir, c) = fixture().await;
    let a = c
        .submit(
            "org-a",
            b"Hello",
            "hello.txt",
            Mode::Native,
            Model::Small,
            None,
        )
        .await
        .unwrap();
    let (first, second) = tokio::join!(c.queue.claim("cpu"), c.queue.claim("cpu"));
    let claimed = [first.unwrap(), second.unwrap()];
    assert_eq!(claimed.iter().flatten().count(), 1);
    let job = claimed.into_iter().flatten().next().unwrap();
    c.queue.cancel("org-a", &a.id).await.unwrap();
    assert_eq!(
        c.queue.complete(&job, "stale.json", 1).await,
        Err(Failure("job_lease_lost"))
    );
    assert_eq!(
        c.queue.heartbeat(&job).await,
        Err(Failure("job_lease_lost"))
    );
    assert_eq!(
        c.queue.checkpoint(&job, 1, 1).await,
        Err(Failure("job_lease_lost"))
    );
    assert_eq!(
        c.queue.route_gpu(&job, 1).await,
        Err(Failure("job_lease_lost"))
    );
    assert_eq!(
        c.queue.fail(&job, Failure("stale")).await,
        Err(Failure("job_lease_lost"))
    );
    assert_eq!(
        c.queue.get("org-a", &a.id).await.unwrap().unwrap().status,
        "cancelled"
    );
}
#[tokio::test]
async fn expired_lease_is_reclaimed_after_restart() {
    let (dir, c) = fixture().await;
    let a = c
        .submit(
            "org-a",
            b"Hello",
            "hello.txt",
            Mode::Native,
            Model::Small,
            None,
        )
        .await
        .unwrap();
    let stale = c.queue.claim("cpu").await.unwrap().unwrap();
    let connection = sqlx::AnyPool::connect(&format!(
        "sqlite://{}",
        dir.path().join("jobs.db").display()
    ))
    .await
    .unwrap();
    sqlx::query("UPDATE document_conversion_jobs SET lease_until=0 WHERE id=$1")
        .bind(&a.id)
        .execute(&connection)
        .await
        .unwrap();
    let restarted = Queue::connect(&format!(
        "sqlite://{}",
        dir.path().join("jobs.db").display()
    ))
    .await
    .unwrap();
    let live = restarted.claim("cpu").await.unwrap().unwrap();
    assert_ne!(live.lease, stale.lease);
    assert_eq!(live.attempts, 2);
    assert_eq!(
        c.queue.complete(&stale, "stale.json", 0).await,
        Err(Failure("job_lease_lost"))
    );
    restarted.complete(&live, "result.json", 0).await.unwrap();
}
#[tokio::test]
async fn authenticated_http_checks_scope_before_body_and_protects_pages() {
    let (_dir, c) = fixture().await;
    let app = markkit_converter::api::router(c.clone(), "secret").unwrap();
    assert!(markkit_converter::api::router(c.clone(), "").is_err());
    let response = app
        .clone()
        .oneshot(
            Request::post("/v1/conversions")
                .body(Body::from("not json"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let response = app
        .clone()
        .oneshot(Request::get("/health").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = json!({"content_base64":STANDARD.encode("Visible"),"file_name":"-report","content_type":"text/plain"});
    let response = app
        .clone()
        .oneshot(
            Request::post("/v1/conversions")
                .header("authorization", "Bearer secret")
                .header("x-everruns-org", "org-a")
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let value: Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let id = value["id"].as_str().unwrap();
    assert!(c.work_once("cpu").await.unwrap());
    assert!(
        result(&c, id).await["markdown"]
            .as_str()
            .unwrap()
            .contains("Visible")
    );
    for suffix in ["", "/pages/0"] {
        let response = app
            .clone()
            .oneshot(
                Request::get(format!("/v1/conversions/{id}{suffix}"))
                    .header("authorization", "Bearer secret")
                    .header("x-everruns-org", "org-b")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }
}
#[tokio::test]
async fn real_png_orientation_and_white_alpha_preprocessing() {
    let (_dir, c) = fixture().await;
    let image = png();
    let job = c
        .submit(
            "org-a",
            &image,
            "scan.png",
            Mode::Visual,
            Model::Small,
            None,
        )
        .await
        .unwrap();
    c.work_once("cpu").await.unwrap();
    let queued = c.queue.get("org-a", &job.id).await.unwrap().unwrap();
    assert_eq!(queued.pool, "gpu");
    assert_eq!(queued.page_count, 1);
    assert_ne!(queued.status, "ready");
    let page = c
        .artifacts
        .get(&job.id, "page-0.png")
        .await
        .unwrap()
        .unwrap();
    let decoded = image::load_from_memory(&page).unwrap().into_rgb8();
    assert_eq!(decoded.dimensions(), (3, 2));
    assert!(decoded.pixels().all(|p| p.0 == [255, 255, 255]));
    // Inject a real EXIF orientation=6 into a JPEG APP1 segment.
    let mut jpeg = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(3, 2)
        .write_to(&mut jpeg, image::ImageFormat::Jpeg)
        .unwrap();
    let jpeg = jpeg.into_inner();
    let mut exif =
        b"Exif\0\0II\x2a\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0".to_vec();
    let mut rotated = jpeg[..2].to_vec();
    rotated.extend_from_slice(&[255, 225]);
    rotated.extend_from_slice(&((exif.len() + 2) as u16).to_be_bytes());
    rotated.append(&mut exif);
    rotated.extend_from_slice(&jpeg[2..]);
    let job = c
        .submit(
            "org-a",
            &rotated,
            "rotated.jpg",
            Mode::Visual,
            Model::Small,
            None,
        )
        .await
        .unwrap();
    c.work_once("cpu").await.unwrap();
    let page = c
        .artifacts
        .get(&job.id, "page-0.png")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        image::load_from_memory(&page)
            .unwrap()
            .into_rgb8()
            .dimensions(),
        (2, 3)
    );
}
#[tokio::test]
async fn real_pdf_native_text_and_content_rendering() {
    let (_dir, c) = fixture().await;
    let job = c
        .submit(
            "org-a",
            &pdf(),
            "source.pdf",
            Mode::Native,
            Model::Small,
            None,
        )
        .await
        .unwrap();
    c.work_once("cpu").await.unwrap();
    let value = result(&c, &job.id).await;
    assert_eq!(value["page_count"], 1);
    assert!(value["markdown"].as_str().unwrap().contains("Hello"));
    let page = c
        .artifacts
        .get(&job.id, "page-0.png")
        .await
        .unwrap()
        .unwrap();
    let image = image::load_from_memory(&page).unwrap().into_rgb8();
    assert_eq!(image.dimensions(), (144, 144));
    assert!(image.pixels().any(|p| p.0 == [0, 0, 0]));
}
#[tokio::test]
async fn real_helper_deadline_and_diagnostics_do_not_leak_source() {
    let (_dir, c) = fixture().await;
    let mut settings = (*c.settings).clone();
    settings.native_timeout = Duration::ZERO;
    let error = helper::call(
        &settings,
        helper::Request::Convert {
            data: STANDARD.encode("private-source"),
            filename: "source.txt".into(),
            content_type: None,
        },
    )
    .await
    .unwrap_err();
    assert_eq!(error, Failure("conversion_deadline_exceeded"));
    let job=c.submit("org-a",b"<!DOCTYPE doclang [<!ENTITY x SYSTEM 'file:///etc/passwd'>]><doclang><text>&x;</text></doclang>","secret.dclg",Mode::Native,Model::Small,None).await.unwrap();
    c.work_once("cpu").await.unwrap();
    let failed = c.queue.get("org-a", &job.id).await.unwrap().unwrap();
    assert_eq!(failed.error.as_deref(), Some("native_conversion_failed"));
    assert!(failed.result_key.is_none());
}
#[tokio::test]
async fn assembly_preserves_namespaces_resolution_and_unique_threads() {
    let (_dir, c) = fixture().await;
    let xml = "<d:doclang xmlns:d='https://www.doclang.ai/ns/v0' xmlns:x='urn:foreign'><d:head><d:default_resolution width='1000' height='2000'/></d:head><d:text><d:location value='100'/><d:location value='200'/><d:location value='500'/><d:location value='1000'/>Visible<d:xref thread_id='7'/><d:custom><x:meta>kept</x:meta><x:thread thread_id='7'/></d:custom></d:text><d:thread thread_id='7'/></d:doclang>";
    let result = helper::call(
        &c.settings,
        helper::Request::Assemble {
            pages: vec![xml.into(), xml.into()],
        },
    )
    .await
    .unwrap();
    let out = result["doclang"].as_str().unwrap();
    assert!(out.contains("urn:foreign"));
    assert!(out.contains("<x:thread thread_id=\"7\""));
    assert!(out.contains("resolution=\"2000\""));
    assert!(out.contains("thread_id=\"1000001\""));
    assert!(out.contains("thread_id=\"1\""));
    assert!(out.contains("page_break"));
    let parsed = markkit::doclang::parse(out, &helper::limits()).unwrap();
    assert!(!parsed.is_empty());
}

// No GPU qualification is implied: this server tests the provider wire contract.
#[tokio::test]
async fn visual_job_uses_pinned_model_and_resumes_cached_pages() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let (_dir, mut c) = fixture().await;
    let count = Arc::new(AtomicUsize::new(0));
    let seen = count.clone();
    let app=axum::Router::new().route("/v1/chat/completions",axum::routing::post(move |axum::Json(body):axum::Json<Value>|{let seen=seen.clone();async move{
        seen.fetch_add(1,Ordering::SeqCst);assert_eq!(body["skip_special_tokens"],false);assert_eq!(body["mm_processor_kwargs"]["fine_route"],true);
        axum::Json(json!({"choices":[{"finish_reason":"stop","message":{"content":"<doclang><text>Vision result</text></doclang>"}}]}))
    }}));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let settings = Arc::make_mut(&mut c.settings);
    settings.vlm_url = Some(format!("http://{addr}/v1"));
    settings.small_revision = Some(PIN_500M.into());
    settings.served_revision = Some(PIN_500M.into());
    let job = c
        .submit(
            "org-a",
            &png(),
            "scan.png",
            Mode::Visual,
            Model::Small,
            None,
        )
        .await
        .unwrap();
    c.work_once("cpu").await.unwrap();
    // Simulate a completed page surviving a worker restart before final publish.
    c.artifacts
        .put(
            &job.id,
            "page-0.dclg",
            b"<doclang><text>Cached result</text></doclang>".to_vec(),
        )
        .await
        .unwrap();
    c.work_once("gpu").await.unwrap();
    let value = result(&c, &job.id).await;
    assert!(
        value["markdown"]
            .as_str()
            .unwrap()
            .contains("Cached result")
    );
    assert_eq!(count.load(Ordering::SeqCst), 0);
    let next = c
        .submit(
            "org-a",
            &png(),
            "second.png",
            Mode::Visual,
            Model::Small,
            None,
        )
        .await
        .unwrap();
    c.work_once("cpu").await.unwrap();
    c.work_once("gpu").await.unwrap();
    assert!(
        result(&c, &next.id).await["markdown"]
            .as_str()
            .unwrap()
            .contains("Vision result")
    );
    assert_eq!(count.load(Ordering::SeqCst), 1);
    task.abort();
}

fn two_page_tiff() -> Vec<u8> {
    // Authored classic TIFF, two uncompressed grayscale pages, 2x2 pixels each.
    let mut bytes = b"II\x2a\0\x08\0\0\0".to_vec();
    for page in 0..2 {
        let at = bytes.len();
        let pixels = at + 2 + 9 * 12 + 4;
        bytes.extend_from_slice(&9u16.to_le_bytes());
        for (tag, kind, value) in [
            (256u16, 4u16, 2u32),
            (257, 4, 2),
            (258, 3, 8),
            (259, 3, 1),
            (262, 3, 1),
            (273, 4, pixels as u32),
            (277, 3, 1),
            (278, 4, 2),
            (279, 4, 4),
        ] {
            bytes.extend_from_slice(&tag.to_le_bytes());
            bytes.extend_from_slice(&kind.to_le_bytes());
            bytes.extend_from_slice(&1u32.to_le_bytes());
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        bytes.extend_from_slice(&(if page == 0 { pixels as u32 + 4 } else { 0 }).to_le_bytes());
        bytes.extend_from_slice(&[if page == 0 { 0 } else { 255 }; 4]);
    }
    bytes
}
#[tokio::test]
async fn multipage_tiff_preserves_all_frames_and_rejects_cycles() {
    let (_dir, c) = fixture().await;
    let bytes = two_page_tiff();
    let job = c
        .submit(
            "org-a",
            &bytes,
            "pages.tiff",
            Mode::Visual,
            Model::Small,
            None,
        )
        .await
        .unwrap();
    c.work_once("cpu").await.unwrap();
    assert_eq!(
        c.queue
            .get("org-a", &job.id)
            .await
            .unwrap()
            .unwrap()
            .page_count,
        2
    );
    for (index, color) in [(0, 0), (1, 255)] {
        let png = c
            .artifacts
            .get(&job.id, &format!("page-{index}.png"))
            .await
            .unwrap()
            .unwrap();
        let image = image::load_from_memory(&png).unwrap().into_rgb8();
        assert_eq!(image.dimensions(), (2, 2));
        assert!(image.pixels().all(|p| p.0 == [color; 3]));
    }
    let mut cyclic = bytes;
    cyclic[118..122].copy_from_slice(&8u32.to_le_bytes());
    let job = c
        .submit(
            "org-a",
            &cyclic,
            "cycle.tiff",
            Mode::Visual,
            Model::Small,
            None,
        )
        .await
        .unwrap();
    c.work_once("cpu").await.unwrap();
    let failed = c.queue.get("org-a", &job.id).await.unwrap().unwrap();
    assert_eq!(failed.error.as_deref(), Some("native_conversion_failed"));
    assert!(failed.result_key.is_none());
}
#[tokio::test]
async fn pdf_raster_checks_input_pages_pixels_streams_and_deadlines_before_sink() {
    use markkit::{Limits, PdfRasterOptions, rasterize_pdf};
    let bytes = pdf();
    let mut called = false;
    for limits in [
        Limits::default().max_input_size(1),
        Limits::default().max_pdf_pages(0),
        Limits::default().max_pdf_stream_size(2),
        Limits::default().timeout(Duration::ZERO),
    ] {
        assert!(
            rasterize_pdf(&bytes, &limits, PdfRasterOptions::default(), |_| {
                called = true;
                Ok(())
            })
            .is_err()
        );
    }
    assert!(
        rasterize_pdf(
            &bytes,
            &Limits::default(),
            PdfRasterOptions {
                scale: 2.,
                max_pixels: 100
            },
            |_| {
                called = true;
                Ok(())
            }
        )
        .is_err()
    );
    assert!(
        rasterize_pdf(
            &bytes,
            &Limits::default(),
            PdfRasterOptions {
                scale: f32::NAN,
                max_pixels: 100
            },
            |_| {
                called = true;
                Ok(())
            }
        )
        .is_err()
    );
    assert!(!called);
}
#[tokio::test]
async fn model_truncation_redirect_and_revision_mismatch_are_explicit_failures() {
    let (_dir, c) = fixture().await;
    let mut settings = (*c.settings).clone();
    settings.small_revision = Some(PIN_500M.into());
    settings.served_revision = Some(PIN_500M.into());
    let app=axum::Router::new().route("/truncate/chat/completions",axum::routing::post(||async{axum::Json(json!({"choices":[{"finish_reason":"length","message":{"content":"<doclang/>"}}]}))}))
        .route("/redirect/chat/completions",axum::routing::post(||async{axum::response::Redirect::temporary("http://127.0.0.1:1/private")}));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let mut c = c;
    c.settings = Arc::new(settings.clone());
    let job = c
        .submit(
            "org-a",
            &png(),
            "scan.png",
            Mode::Visual,
            Model::Small,
            None,
        )
        .await
        .unwrap();
    let config = job.producer().unwrap();
    for (path, error) in [
        ("truncate", "model_output_incomplete"),
        ("redirect", "model_request_rejected"),
    ] {
        settings.vlm_url = Some(format!("http://{address}/{path}"));
        assert_eq!(
            markkit_converter::inference::infer(&settings, &config, &png()).await,
            Err(Failure(error))
        );
    }
    settings.served_revision = Some("wrong".into());
    assert_eq!(
        markkit_converter::inference::infer(&settings, &config, &png()).await,
        Err(Failure("serving_revision_mismatch"))
    );
    task.abort();
}
#[tokio::test]
#[ignore = "requires TEST_CONVERTER_DATABASE_URL; explicitly run in CI and local PostgreSQL qualification"]
async fn postgres_durable_queue_contract() {
    let url = std::env::var("TEST_CONVERTER_DATABASE_URL").expect("PostgreSQL URL required");
    let queue = Queue::connect(&url).await.unwrap();
    let tenant = format!("rust-test-{}", uuid::Uuid::new_v4());
    let id = hex::encode(sha2::Sha256::digest(tenant.as_bytes()));
    let job = queue.insert(&id, &tenant, "{}").await.unwrap();
    assert_eq!(job.status, "pending");
    // Claim contention in the same isolated test database. Both connections use
    // PostgreSQL's SKIP LOCKED rather than SQLite's serial writer behavior.
    let (a, b) = tokio::join!(queue.claim("cpu"), queue.claim("cpu"));
    let claims = [a.unwrap(), b.unwrap()];
    assert_eq!(claims.iter().flatten().count(), 1);
    let live = claims.into_iter().flatten().next().unwrap();
    assert_eq!(live.id, id);
    queue.heartbeat(&live).await.unwrap();
    queue.checkpoint(&live, 1, 2).await.unwrap();
    queue.route_gpu(&live, 2).await.unwrap();
    assert_eq!(
        queue.complete(&live, "stale.json", 2).await,
        Err(Failure("job_lease_lost"))
    );
    let gpu = queue.claim("gpu").await.unwrap().unwrap();
    queue.cancel(&tenant, &id).await.unwrap();
    assert_eq!(
        queue.complete(&gpu, "result.json", 2).await,
        Err(Failure("job_lease_lost"))
    );
    let other = Queue::connect(&url).await.unwrap();
    assert_eq!(
        other.get(&tenant, &id).await.unwrap().unwrap().status,
        "cancelled"
    );
    assert!(other.get("different-tenant", &id).await.unwrap().is_none());
    let pool = sqlx::AnyPool::connect(&url).await.unwrap();
    sqlx::query("DELETE FROM document_conversion_jobs WHERE tenant=$1")
        .bind(tenant)
        .execute(&pool)
        .await
        .unwrap();
}

#[test]
fn serving_stack_pins_and_preprocessing_profile_match_the_lock() {
    let stack: Value =
        serde_json::from_str(include_str!("../../../services/converter/stack.lock.json")).unwrap();
    assert_eq!(stack["profile"], markkit_converter::config::PROFILE);
    assert_eq!(stack["models"]["500m"]["revision"], Model::Small.revision());
    assert_eq!(stack["models"]["2b"]["revision"], Model::Large.revision());
}
#[cfg(unix)]
#[tokio::test]
async fn hard_deadline_kills_and_reaps_a_blocked_native_process() {
    use std::os::unix::fs::PermissionsExt;
    let (dir, c) = fixture().await;
    let script = dir.path().join("blocked-helper");
    let pid = dir.path().join("helper-pid");
    std::fs::write(
        &script,
        format!("#!/bin/sh\necho $$ > '{}'\nexec sleep 30\n", pid.display()),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut settings = (*c.settings).clone();
    settings.native_binary = script;
    settings.native_timeout = Duration::from_millis(200);
    let error = helper::call(
        &settings,
        helper::Request::Convert {
            data: STANDARD.encode("private"),
            filename: "document.txt".into(),
            content_type: None,
        },
    )
    .await
    .unwrap_err();
    assert_eq!(error, Failure("conversion_deadline_exceeded"));
    let child = std::fs::read_to_string(pid).unwrap();
    assert!(!std::path::Path::new(&format!("/proc/{}", child.trim())).exists());
}
