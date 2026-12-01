//! Source and outputs are write-once objects. A worker can publish only its own
//! lease-specific result pointer; stale writes cannot replace published bytes.
use crate::{Failure, MAX_OUTPUT, Result};
use bytes::Bytes;
use futures_util::StreamExt;
use object_store::{
    ObjectStore, ObjectStoreExt, PutMode, PutOptions, aws::AmazonS3Builder, local::LocalFileSystem,
    path::Path,
};
use std::{path::Path as FsPath, sync::Arc};

#[derive(Clone)]
pub struct Artifacts {
    store: Arc<dyn ObjectStore>,
}
impl Artifacts {
    pub fn local(root: impl AsRef<FsPath>) -> Result<Self> {
        std::fs::create_dir_all(root.as_ref())
            .map_err(|_| Failure("artifact_storage_unavailable"))?;
        Ok(Self {
            store: Arc::new(
                LocalFileSystem::new_with_prefix(root)
                    .map_err(|_| Failure("artifact_storage_unavailable"))?,
            ),
        })
    }
    pub fn s3(bucket: &str, endpoint: Option<&str>) -> Result<Self> {
        let mut builder = AmazonS3Builder::from_env().with_bucket_name(bucket);
        if let Some(endpoint) = endpoint {
            builder = builder
                .with_endpoint(endpoint)
                .with_allow_http(endpoint.starts_with("http://"));
        }
        Ok(Self {
            store: Arc::new(
                builder
                    .build()
                    .map_err(|_| Failure("invalid_artifact_configuration"))?,
            ),
        })
    }
    fn key(id: &str, name: &str) -> Result<Path> {
        if id.len() != 64
            || !id.bytes().all(|c| c.is_ascii_hexdigit())
            || name.is_empty()
            || name.len() > 128
            || !name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
            || name.contains("..")
        {
            return Err(Failure("invalid_artifact_key"));
        }
        Ok(Path::from(format!("document-conversions/{id}/{name}")))
    }
    pub async fn put(&self, id: &str, name: &str, bytes: Vec<u8>) -> Result<()> {
        if bytes.len() > MAX_OUTPUT {
            return Err(Failure("artifact_exceeds_limit"));
        }
        let key = Self::key(id, name)?;
        match self
            .store
            .put_opts(
                &key,
                Bytes::from(bytes).into(),
                PutOptions {
                    mode: PutMode::Create,
                    ..Default::default()
                },
            )
            .await
        {
            Ok(_) | Err(object_store::Error::AlreadyExists { .. }) => Ok(()),
            Err(_) => Err(Failure("artifact_storage_unavailable")),
        }
    }
    pub async fn get(&self, id: &str, name: &str) -> Result<Option<Vec<u8>>> {
        let key = Self::key(id, name)?;
        let result = match self.store.get(&key).await {
            Ok(r) => r,
            Err(object_store::Error::NotFound { .. }) => return Ok(None),
            Err(_) => return Err(Failure("artifact_storage_unavailable")),
        };
        if result.meta.size > MAX_OUTPUT as u64 {
            return Err(Failure("artifact_exceeds_limit"));
        }
        let mut stream = result.into_stream();
        let mut bytes = Vec::new();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|_| Failure("artifact_storage_unavailable"))?;
            if bytes.len().saturating_add(chunk.len()) > MAX_OUTPUT {
                return Err(Failure("artifact_exceeds_limit"));
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(Some(bytes))
    }
}
