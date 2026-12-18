use std::collections::BTreeMap;
use std::fs::{self, File, Permissions};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use chrono::{SecondsFormat, Utc};
use pep440_rs::Version;
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use uuid::Uuid;

use crate::manifest::{Local, Manifest};
use crate::reason::{Reason, WithReason};
use crate::source::Source;

const HISTORY_PER_ACTION: usize = 10;

fn format_utc_now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true)
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Origin {
    Api,
    Cli,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Download,
    Validate,
    Unchanged,
    Prepare,
    InstallWheel,
    Check,
    Stop,
    Bootstrap,
    Before,
    Switch,
    After,
    Start,
    Remove,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CheckResult {
    pub available: bool,
    pub version: Version,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Operation {
    pub id: Uuid,
    pub dt: String,
    pub origin: Origin,
    pub action: String,
    pub status: String,
    pub stage: Stage,
    pub target: Option<Version>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<CheckResult>,
    pub error: Option<Reason>,
    pub msg: Option<String>,
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
pub struct State {
    pub distribution: String,
    pub version: Option<Version>,
    pub updated_at: Option<String>,
    #[serde(flatten)]
    pub source: Source,
    pub units: Vec<String>,
    pub resources: BTreeMap<String, String>,
    pub operations: Vec<Operation>,
    pub recovery_required: bool,
    pub account_uid: Option<u32>,
    pub checkpoint: Option<Checkpoint>,
}

impl State {
    /// Record the active release after startup. The first install is not an update.
    pub(crate) fn record_release(&mut self, version: Version) {
        if self.version.replace(version).is_some() {
            self.updated_at = Some(format_utc_now());
        }
    }

    /// A changed override is a proposal, not authority to redirect an API request.
    pub(crate) fn proposed_source(&self, directory: &Path, local: &Local) -> Result<Source> {
        let manifest = Manifest::parse(&fs::read(directory.join("uma.yml"))?)
            .with_reason(Reason::PackageInvalidManifest)?;
        Ok(self.source.resolve(local.sources.as_ref(), manifest.sources.as_ref()))
    }

    /// Only a newer version may replace a registered release, irrespective of origin.
    pub fn needs_installation(&self, distribution: &str, source: &Source, target: &Version) -> Result<bool> {
        let Some(installed) = &self.version else {
            return Ok(true);
        };
        ensure!(target >= installed, Reason::UpdateDowngradeRefused.error("Downgrade refused"));
        if target == installed {
            ensure!(self.distribution == distribution && &self.source == source,
                "Changing source requires a newer release");
            return Ok(false);
        }
        Ok(true)
    }

    pub fn load(directory: &Path) -> Result<Self> {
        let data = fs::read(directory.join("state.json")).context("Missing installation state")?;
        Ok(serde_json::from_slice(&data)?)
    }

    pub fn save(&self, directory: &Path) -> Result<()> {
        write_atomic(&directory.join("state.json"), &serde_json::to_vec_pretty(self)?, 0o600)
    }

    /// Keep one timeline, with an independent history limit for each action.
    pub fn begin(&mut self, origin: Origin, action: &str, target: Option<Version>) -> Result<Uuid> {
        ensure!(!self.recovery_required, Reason::OperationRecoveryRequired.error("Manual recovery required"));
        ensure!(!self.operations.first().is_some_and(|item| item.status == "running"),
            Reason::OperationInProgress.error("Operation already running"));
        let id = Uuid::new_v4();
        self.operations.insert(0, Operation {
            id,
            dt: format_utc_now(),
            origin,
            action: action.to_owned(),
            status: "running".into(),
            stage: Stage::Prepare,
            target,
            result: None,
            error: None,
            msg: None,
        });
        let mut count = 0;
        self.operations.retain(|entry| {
            if entry.action != action {
                return true;
            }
            count += 1;
            count <= HISTORY_PER_ACTION
        });
        Ok(id)
    }

    /// Record the boundary before invoking code which may modify shared application data.
    /// Once crossed it remains in force even if the next stage is just a file switch.
    pub fn enter(&mut self, directory: &Path, stage: Stage) -> Result<()> {
        self.operation()?.stage = stage;
        self.recovery_required |= matches!(stage,
            Stage::Bootstrap | Stage::Before | Stage::After | Stage::Start | Stage::Remove);
        self.save(directory)
    }

    pub fn operation(&mut self) -> Result<&mut Operation> {
        self.operations.first_mut().filter(|item| item.status == "running").context("No operation in progress")
    }

    /// Record the error code together with the diagnostic, or neither on success.
    pub fn finish(&mut self, failure: Option<(Reason, &str)>) -> Result<()> {
        let operation = self.operation()?;
        operation.status = if failure.is_some() { "failed" } else { "completed" }.into();
        (operation.error, operation.msg) = failure.map(|(code, msg)| (code, msg.to_owned())).unzip();
        Ok(())
    }
}

/// Persist the file before publishing its name and then persist the directory.
pub fn write_atomic(path: &Path, data: &[u8], mode: u32) -> Result<()> {
    let directory = path.parent().context("Invalid file path")?;
    let mut temporary = NamedTempFile::new_in(directory)?;
    temporary.write_all(data)?;
    temporary.as_file().set_permissions(Permissions::from_mode(mode))?;
    temporary.as_file().sync_all()?;
    temporary.persist(path)?;
    File::open(directory)?.sync_all()?;
    Ok(())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Checkpoint {
    pub units: BTreeMap<String, crate::system::UnitState>,
    pub incoming: BTreeMap<String, String>,
}
