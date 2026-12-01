//! Queue worker and publication boundary. The input digest and producer profile
//! are rechecked before any parsing. Only a live lease can publish a result.
use crate::{
    Failure, MAX_INPUT, Result,
    artifacts::Artifacts,
    config::{JobConfig, Mode, Model, PROFILE, Settings},
    database::{Job, Queue},
};
use crate::{MAX_OUTPUT, MAX_PAGES, helper, inference};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::Arc;

#[derive(Clone)]
pub struct Converter {
    pub queue: Queue,
    pub artifacts: Artifacts,
    pub settings: Arc<Settings>,
}
impl Converter {
    pub async fn submit(
        &self,
        tenant: &str,
        data: &[u8],
        filename: &str,
        mode: Mode,
        model: Model,
        content_type: Option<String>,
    ) -> Result<Job> {
        if tenant.is_empty()
            || tenant.len() > 128
            || data.len() > MAX_INPUT
            || filename.is_empty()
            || filename.len() > 255
            || filename.bytes().any(|b| b == 0 || b == b'/' || b == b'\\')
            || content_type.as_ref().is_some_and(|s| s.len() > 128)
        {
            return Err(Failure("invalid_conversion_request"));
        }
        let config = JobConfig {
            content_type,
            native_revision: self.settings.native_revision.clone(),
            filename: filename.into(),
            mode,
            model,
            profile: PROFILE.into(),
            source_digest: hex::encode(Sha256::digest(data)),
            model_revision: self.settings.model_revision(model),
        };
        let encoded = serde_json::to_string(&config).map_err(|_| Failure("invalid_job_profile"))?;
        let id = hex::encode(Sha256::digest(format!("{tenant}\0{encoded}").as_bytes()));
        self.artifacts.put(&id, "input", data.to_vec()).await?;
        self.queue.insert(&id, tenant, &encoded).await
    }
    pub async fn work_once(&self, pool: &str) -> Result<bool> {
        let Some(job) = self.queue.claim(pool).await? else {
            return Ok(false);
        };
        let processing = self.process(&job);
        tokio::pin!(processing);
        let mut heartbeat = tokio::time::interval(std::time::Duration::from_secs(30));
        heartbeat.tick().await;
        let result = loop {
            tokio::select! {
                result=&mut processing=>break result,
                _=heartbeat.tick()=>if let Err(error)=self.queue.heartbeat(&job).await{break Err(error);}
            }
        };
        if let Err(error) = result
            && error.0 != "job_lease_lost"
        {
            match self.queue.fail(&job, error).await {
                Ok(()) | Err(Failure("job_lease_lost")) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(true)
    }
    async fn process(&self, job: &Job) -> Result<()> {
        let config = job.producer()?;
        if config.profile != PROFILE || config.native_revision != self.settings.native_revision {
            return Err(Failure("producer_revision_mismatch"));
        }
        let data = self
            .artifacts
            .get(&job.id, "input")
            .await?
            .ok_or(Failure("input_unavailable"))?;
        if data.len() > MAX_INPUT || hex::encode(Sha256::digest(&data)) != config.source_digest {
            return Err(Failure("input_digest_mismatch"));
        }
        if job.pool == "cpu" {
            if config.mode != Mode::Visual {
                let native = helper::call(
                    &self.settings,
                    helper::Request::Convert {
                        data: STANDARD.encode(&data),
                        filename: config.filename.clone(),
                        content_type: config.content_type.clone(),
                    },
                )
                .await;
                match native {
                    Ok(mut value) => {
                        let complete = value["layout"]["pages"].as_array().is_none_or(|pages| {
                            pages.iter().all(|page| {
                                page["spans"].as_array().is_some_and(|spans| {
                                    spans.iter().any(|s| {
                                        s["text"].as_str().is_some_and(|t| !t.trim().is_empty())
                                    })
                                })
                            })
                        });
                        if config.mode == Mode::Native
                            || (complete
                                && value["markdown"]
                                    .as_str()
                                    .is_some_and(|t| !t.trim().is_empty()))
                        {
                            let count = if value["format"] == "pdf" {
                                self.prepare_pages(job, &config, &data).await?
                            } else {
                                0
                            };
                            value["page_count"] = json!(count);
                            return self.complete(job, &config, value, count).await;
                        }
                    }
                    Err(error) if config.mode == Mode::Native => return Err(error),
                    Err(_) => {}
                }
            }
            let count = self.prepare_pages(job, &config, &data).await?;
            return self.queue.route_gpu(job, count).await;
        }
        if config.model_revision.as_deref() != Some(config.model.revision())
            || self.settings.model_revision(config.model) != config.model_revision
        {
            return Err(Failure("model_revision_required"));
        }
        if self.settings.served_revision != config.model_revision {
            return Err(Failure("serving_revision_mismatch"));
        }
        if job.page_count <= 0 || job.page_count > MAX_PAGES as i64 {
            return Err(Failure("page_limit_exceeded"));
        }
        let mut pages = Vec::new();
        let mut size = 0usize;
        for index in 0..job.page_count {
            let key = format!("page-{index}.dclg");
            let raw = match self.artifacts.get(&job.id, &key).await? {
                Some(raw) => raw,
                None => {
                    let png = self
                        .artifacts
                        .get(&job.id, &format!("page-{index}.png"))
                        .await?
                        .ok_or(Failure("page_unavailable"))?;
                    let raw = inference::infer(&self.settings, &config, &png).await?;
                    helper::call(
                        &self.settings,
                        helper::Request::Convert {
                            data: STANDARD.encode(&raw),
                            filename: "prediction.dclg".into(),
                            content_type: None,
                        },
                    )
                    .await?;
                    self.artifacts.put(&job.id, &key, raw).await?;
                    self.artifacts
                        .get(&job.id, &key)
                        .await?
                        .ok_or(Failure("page_unavailable"))?
                }
            };
            size = size.saturating_add(raw.len());
            if size > MAX_INPUT {
                return Err(Failure("assembled_document_exceeds_limit"));
            }
            pages.push(String::from_utf8(raw).map_err(|_| Failure("invalid_doclang"))?);
            self.queue
                .checkpoint(job, index + 1, job.page_count)
                .await?;
        }
        let mut result = helper::call(&self.settings, helper::Request::Assemble { pages }).await?;
        result["producer"] = json!({"model":format!("ibm-granite/granite-docling-v2-{}",config.model.name()),"revision":config.model_revision,"fine_route":config.model==Model::Small});
        self.complete(job, &config, result, job.page_count).await
    }
    async fn prepare_pages(&self, job: &Job, config: &JobConfig, data: &[u8]) -> Result<i64> {
        let directory = tempfile::tempdir().map_err(|_| Failure("page_storage_unavailable"))?;
        let manifest = helper::call(
            &self.settings,
            helper::Request::Render {
                data: STANDARD.encode(data),
                filename: config.filename.clone(),
                content_type: config.content_type.clone(),
                directory: directory.path().into(),
            },
        )
        .await?;
        let pages = manifest["pages"]
            .as_array()
            .ok_or(Failure("invalid_page_manifest"))?;
        if pages.is_empty() || pages.len() > MAX_PAGES {
            return Err(Failure("page_limit_exceeded"));
        }
        let mut total = 0usize;
        for index in 0..pages.len() {
            let key = format!("page-{index}.png");
            let path = directory.path().join(&key);
            let length = tokio::fs::metadata(&path)
                .await
                .map_err(|_| Failure("page_unavailable"))?
                .len();
            if length > MAX_OUTPUT as u64 {
                return Err(Failure("artifact_exceeds_limit"));
            }
            total = total.saturating_add(length as usize);
            if total > 256 * 1024 * 1024 {
                return Err(Failure("page_artifacts_exceed_limit"));
            }
            let bytes = tokio::fs::read(path)
                .await
                .map_err(|_| Failure("page_unavailable"))?;
            self.artifacts.put(&job.id, &key, bytes).await?;
            self.queue.checkpoint(job, 0, pages.len() as i64).await?;
        }
        Ok(pages.len() as i64)
    }
    async fn complete(
        &self,
        job: &Job,
        config: &JobConfig,
        mut result: Value,
        pages: i64,
    ) -> Result<()> {
        result["representation_id"] = json!(job.id);
        result["source_digest"] = json!(config.source_digest);
        result["profile"] = json!(config.profile);
        result["conversion"] = json!(config);
        result["page_count"] = json!(pages);
        let key = format!(
            "result-{}.json",
            job.lease.as_deref().ok_or(Failure("job_lease_lost"))?
        );
        let bytes = serde_json::to_vec(&result).map_err(|_| Failure("invalid_native_output"))?;
        self.artifacts.put(&job.id, &key, bytes).await?;
        self.queue.complete(job, &key, pages).await
    }
}
