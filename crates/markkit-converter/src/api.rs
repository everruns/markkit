//! Authentication runs before body buffering. Only tenant-scoped ready jobs can
//! expose results or page artifacts; failure responses contain stable codes.
use crate::{
    Failure, MAX_INPUT, Result,
    config::{Mode, Model},
    database::Job,
    worker::Converter,
};
use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, Path, Request, State},
    http::StatusCode,
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::sync::Arc;
use subtle::ConstantTimeEq;

#[derive(Clone)]
struct Api {
    converter: Converter,
    token: [u8; 32],
    slots: Arc<tokio::sync::Semaphore>,
}
#[derive(Clone)]
struct Tenant(String);
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Submit {
    content_base64: String,
    file_name: String,
    #[serde(default)]
    mode: Mode,
    #[serde(default)]
    model: Model,
    content_type: Option<String>,
}
impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        let status = match self.0 {
            "not_found" | "page_unavailable" => StatusCode::NOT_FOUND,
            "invalid_conversion_request" => StatusCode::BAD_REQUEST,
            "input_exceeds_limit" => StatusCode::PAYLOAD_TOO_LARGE,
            _ => StatusCode::SERVICE_UNAVAILABLE,
        };
        (status, Json(json!({"error":self.0}))).into_response()
    }
}
pub fn router(converter: Converter, token: &str) -> Result<Router> {
    if token.is_empty() {
        return Err(Failure("api_token_required"));
    }
    let state = Api {
        converter,
        token: Sha256::digest(token).into(),
        slots: Arc::new(tokio::sync::Semaphore::new(4)),
    };
    let protected = Router::new()
        .route("/v1/conversions", post(submit))
        .route("/v1/conversions/{id}", get(status).delete(cancel))
        .route("/v1/conversions/{id}/pages/{page}", get(page))
        .layer(DefaultBodyLimit::max(12 * 1024 * 1024))
        .route_layer(middleware::from_fn_with_state(state.clone(), authenticate));
    Ok(Router::new()
        .route("/health", get(health))
        .merge(protected)
        .with_state(state))
}
async fn authenticate(State(state): State<Api>, mut request: Request, next: Next) -> Response {
    let token = request
        .headers()
        .get("authorization")
        .and_then(|h| h.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "));
    let tenant = request
        .headers()
        .get("x-everruns-org")
        .and_then(|h| h.to_str().ok())
        .filter(|s| !s.is_empty() && s.len() <= 128 && s.bytes().all(|c| c.is_ascii_graphic()));
    let authorized = token.is_some_and(|s| bool::from(state.token.ct_eq(&Sha256::digest(s))));
    if !authorized || tenant.is_none() {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error":"unauthorized"})),
        )
            .into_response();
    }
    let Ok(_permit) = state.slots.try_acquire() else {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({"error":"conversion_busy"})),
        )
            .into_response();
    };
    let tenant = tenant.unwrap().to_owned();
    request.extensions_mut().insert(Tenant(tenant));
    match tokio::time::timeout(std::time::Duration::from_secs(30), next.run(request)).await {
        Ok(response) => response,
        Err(_) => (
            StatusCode::REQUEST_TIMEOUT,
            Json(json!({"error":"request_timeout"})),
        )
            .into_response(),
    }
}
async fn health(State(state): State<Api>) -> Result<Json<serde_json::Value>> {
    state.converter.queue.ping().await?;
    Ok(Json(json!({"status":"ok"})))
}
async fn submit(
    State(state): State<Api>,
    Extension(tenant): Extension<Tenant>,
    Json(body): Json<Submit>,
) -> Result<Response> {
    if body.content_base64.len() > MAX_INPUT.div_ceil(3) * 4 {
        return Err(Failure("input_exceeds_limit"));
    }
    let data = STANDARD
        .decode(&body.content_base64)
        .map_err(|_| Failure("invalid_conversion_request"))?;
    let job = state
        .converter
        .submit(
            &tenant.0,
            &data,
            &body.file_name,
            body.mode,
            body.model,
            body.content_type,
        )
        .await?;
    output(&state.converter, job).await
}
async fn lookup(state: &Api, tenant: &Tenant, id: &str) -> Result<Job> {
    state
        .converter
        .queue
        .get(&tenant.0, id)
        .await?
        .ok_or(Failure("not_found"))
}
async fn status(
    State(state): State<Api>,
    Extension(tenant): Extension<Tenant>,
    Path(id): Path<String>,
) -> Result<Response> {
    output(&state.converter, lookup(&state, &tenant, &id).await?).await
}
async fn cancel(
    State(state): State<Api>,
    Extension(tenant): Extension<Tenant>,
    Path(id): Path<String>,
) -> Result<Response> {
    lookup(&state, &tenant, &id).await?;
    state.converter.queue.cancel(&tenant.0, &id).await?;
    output(&state.converter, lookup(&state, &tenant, &id).await?).await
}
async fn output(converter: &Converter, job: Job) -> Result<Response> {
    let mut value = json!({"id":job.id,"status":job.status,"error":job.error,"progress":job.progress,"page_count":job.page_count});
    if job.status == "ready" {
        let bytes = converter
            .artifacts
            .get(
                &job.id,
                job.result_key
                    .as_deref()
                    .ok_or(Failure("result_unavailable"))?,
            )
            .await?
            .ok_or(Failure("result_unavailable"))?;
        value["result"] =
            serde_json::from_slice(&bytes).map_err(|_| Failure("invalid_native_output"))?;
    }
    Ok((
        if job.status == "ready" {
            StatusCode::OK
        } else {
            StatusCode::ACCEPTED
        },
        Json(value),
    )
        .into_response())
}
async fn page(
    State(state): State<Api>,
    Extension(tenant): Extension<Tenant>,
    Path((id, page)): Path<(String, i64)>,
) -> Result<Response> {
    let job = lookup(&state, &tenant, &id).await?;
    if job.status != "ready" || page < 0 || page >= job.page_count {
        return Err(Failure("page_unavailable"));
    }
    let bytes = state
        .converter
        .artifacts
        .get(&job.id, &format!("page-{page}.png"))
        .await?
        .ok_or(Failure("page_unavailable"))?;
    Ok((
        [
            ("content-type", "image/png"),
            ("cache-control", "private, no-store"),
        ],
        bytes,
    )
        .into_response())
}
