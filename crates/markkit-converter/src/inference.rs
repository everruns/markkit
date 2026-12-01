//! Only deployment-owned endpoints are accepted; redirects and truncated model
//! output fail closed. Provider response bodies never become job diagnostics.
use crate::{
    Failure, MAX_OUTPUT, Result,
    config::{JobConfig, Model, Settings, validate_endpoint},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::json;

pub async fn infer(settings: &Settings, config: &JobConfig, image: &[u8]) -> Result<Vec<u8>> {
    let revision = config
        .model_revision
        .as_deref()
        .ok_or(Failure("model_revision_required"))?;
    if settings.served_revision.as_deref() != Some(revision) {
        return Err(Failure("serving_revision_mismatch"));
    }
    let endpoint = settings
        .vlm_url
        .as_deref()
        .ok_or(Failure("model_endpoint_required"))?;
    validate_endpoint(endpoint)?;
    let mut body = json!({"model":format!("ibm-granite/granite-docling-v2-{}",config.model.name()),
        "messages":[{"role":"user","content":[{"type":"image_url","image_url":{"url":format!("data:image/png;base64,{}",STANDARD.encode(image))}},{"type":"text","text":"<doclang>"}]}],
        "temperature":0,"max_tokens":16384,"skip_special_tokens":false});
    if config.model == Model::Small {
        body["mm_processor_kwargs"] = json!({"fine_route":true});
    }
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(120))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| Failure("model_transport_unavailable"))?;
    let mut request = client
        .post(format!(
            "{}/chat/completions",
            endpoint.trim_end_matches('/')
        ))
        .json(&body);
    if let Some(token) = &settings.vlm_token {
        request = request.bearer_auth(token);
    }
    let mut response = request
        .send()
        .await
        .map_err(|_| Failure("model_transport_failed"))?;
    if !response.status().is_success() {
        return Err(Failure("model_request_rejected"));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| Failure("model_transport_failed"))?
    {
        if bytes.len().saturating_add(chunk.len()) > MAX_OUTPUT {
            return Err(Failure("model_response_exceeds_limit"));
        }
        bytes.extend_from_slice(&chunk);
    }
    let result: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|_| Failure("invalid_model_response"))?;
    let choice = &result["choices"][0];
    if choice["finish_reason"].as_str() != Some("stop") {
        return Err(Failure("model_output_incomplete"));
    }
    let content = choice["message"]["content"]
        .as_str()
        .ok_or(Failure("invalid_model_response"))?;
    if content.len() > crate::MAX_INPUT {
        return Err(Failure("model_response_exceeds_limit"));
    }
    Ok(content.as_bytes().to_vec())
}
