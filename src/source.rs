//! Explicit installation targets and the single approved source for future updates.
mod github;
mod local;
mod lockfile;
pub mod pypi;
mod uv;
mod wheel;

use std::path::PathBuf;
use std::str::FromStr;

use anyhow::{Result, ensure};
use pep440_rs::Version;
use serde::{Deserialize, Serialize};

use crate::manifest::validate_name;
use crate::system::command;

pub use github::GitHub;
pub use local::validate;
pub use pypi::Index;
pub(crate) use uv::install_uv;
pub use wheel::Wheel;

#[derive(Debug, PartialEq)]
pub enum Target {
    Registered(String),
    PyPi { package: String, version: Option<Version>, index: Index },
    Local(PathBuf),
    GitHub(GitHub),
}

impl FromStr for Target {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        if value.starts_with("gh:") {
            return Ok(Self::GitHub(GitHub::parse(value)?));
        }
        if let Some(requirement) = value.strip_prefix("pypi:") {
            return pypi::parse(requirement);
        }
        if value.ends_with(".whl") && !value.contains("://") {
            return Ok(Self::Local(PathBuf::from(value)));
        }
        validate_name(value)?;
        Ok(Self::Registered(value.to_owned()))
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Sources {
    pub pypi: Index,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "source", rename_all = "lowercase")]
pub enum Source {
    #[default]
    Local,
    PyPi { index: Index },
}

impl Source {
    /// An administrator override wins over the developer's proposed update source.
    pub fn resolve(&self, local: Option<&Sources>, manifest: Option<&Sources>) -> Self {
        match local.or(manifest) {
            Some(sources) => Self::PyPi { index: sources.pypi.clone() },
            None => self.clone(),
        }
    }

    pub fn index(&self) -> Option<&Index> {
        match self {
            Self::Local => None,
            Self::PyPi { index } => Some(index),
        }
    }

    pub(crate) fn label(&self) -> &str {
        self.index().map_or("local wheel", Index::url)
    }
}

pub(crate) fn normalize_distribution(value: &str) -> Result<String> {
    ensure!(value.len() <= 200 && value.starts_with(|letter: char| letter.is_ascii_alphanumeric())
        && value.ends_with(|letter: char| letter.is_ascii_alphanumeric())
        && value.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte)),
        "Invalid distribution name");
    Ok(value.split(['-', '_', '.']).filter(|part| !part.is_empty())
        .collect::<Vec<_>>().join("-").to_ascii_lowercase())
}

/// Only callers with fixed HTTPS endpoints may initiate downloads.
pub(crate) fn download(url: &str, max_bytes: usize) -> Result<Vec<u8>> {
    let response = command("/usr/bin/curl")
        .args(["-q", "-fsSL", "--proto", "=https", "--proto-redir", "=https",
            "--connect-timeout", "10", "--max-time", "180", "--max-filesize"])
        .arg(max_bytes.to_string()).arg("--").arg(url).output()?;
    ensure!(response.status.success() && response.stdout.len() <= max_bytes,
        "HTTPS download failed (curl {})", response.status.code().unwrap_or(-1));
    Ok(response.stdout)
}
