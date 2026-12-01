//! Immutable producer configuration participates in job identity. A Rust
//! renderer is a new producer profile, so old cached predictions cannot be
//! silently reused with changed preprocessing.
use crate::{Failure, Result};
use serde::{Deserialize, Serialize};
use std::{path::PathBuf, time::Duration};

pub const PROFILE: &str = "markkit-ir-3/granite-v2/rust-1";
pub const PIN_500M: &str = "b2c4996c32b9f2279bd4fd04f74804324792e016";
pub const PIN_2B: &str = "a1b4c952511c391036c850cf755bded552734f4d";

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    #[default]
    Native,
    Visual,
    Auto,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub enum Model {
    #[default]
    #[serde(rename = "500m")]
    Small,
    #[serde(rename = "2b")]
    Large,
}
impl Model {
    pub fn name(self) -> &'static str {
        match self {
            Self::Small => "500m",
            Self::Large => "2b",
        }
    }
    pub fn revision(self) -> &'static str {
        match self {
            Self::Small => PIN_500M,
            Self::Large => PIN_2B,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct JobConfig {
    pub content_type: Option<String>,
    pub native_revision: String,
    pub filename: String,
    pub mode: Mode,
    pub model: Model,
    pub profile: String,
    pub source_digest: String,
    pub model_revision: Option<String>,
}

// No Debug implementation: deployment settings contain credentials.
#[derive(Clone)]
pub struct Settings {
    pub native_revision: String,
    pub native_binary: PathBuf,
    pub native_timeout: Duration,
    pub vlm_url: Option<String>,
    pub vlm_token: Option<String>,
    pub served_revision: Option<String>,
    pub small_revision: Option<String>,
    pub large_revision: Option<String>,
}

impl Settings {
    pub fn from_env() -> Result<Self> {
        let value = |name| std::env::var(name).ok().filter(|s| !s.is_empty());
        let s = Self {
            native_revision: value("MARKKIT_REVISION").unwrap_or_else(|| "development".into()),
            native_binary: std::env::current_exe()
                .map_err(|_| Failure("native_executable_unavailable"))?,
            native_timeout: Duration::from_secs(100),
            vlm_url: value("CONVERTER_VLM_URL"),
            vlm_token: value("CONVERTER_VLM_TOKEN"),
            served_revision: value("CONVERTER_SERVED_REVISION"),
            small_revision: value("GRANITE_500M_REVISION"),
            large_revision: value("GRANITE_2B_REVISION"),
        };
        if s.native_revision.len() > 256 {
            return Err(Failure("invalid_native_revision"));
        }
        if s.small_revision.as_deref().is_some_and(|r| r != PIN_500M)
            || s.large_revision.as_deref().is_some_and(|r| r != PIN_2B)
        {
            return Err(Failure("unqualified_model_revision"));
        }
        if let Some(endpoint) = &s.vlm_url {
            validate_endpoint(endpoint)?;
        }
        Ok(s)
    }

    pub fn model_revision(&self, model: Model) -> Option<String> {
        match model {
            Model::Small => self.small_revision.clone(),
            Model::Large => self.large_revision.clone(),
        }
    }
}

pub fn validate_endpoint(endpoint: &str) -> Result<()> {
    let url = url::Url::parse(endpoint).map_err(|_| Failure("invalid_model_endpoint"))?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(Failure("invalid_model_endpoint"));
    }
    Ok(())
}
