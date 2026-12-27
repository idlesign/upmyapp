//! Coordinate application operations, approvals and exclusive access.
pub mod configure;
mod install;
mod remove;
mod resources;
mod restore;
mod rollback;

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};

use crate::manifest::{Local, validate_name};
use crate::network::mdns;
use crate::reason::Reason;
use crate::state::{Stage, State};
use crate::system::accounts::{account, remove_account};
use crate::system::files::{APPS, digest, is_config_only, lock, remove_file, secure_directory};
use crate::system::systemd::{start_units, stop_units};
use resources::check_file;

pub use install::{Change, Progress, UpResult, up};
pub use remove::down;
pub use restore::Restore;

/// Interactive installs report system changes; API requests always refuse them.
pub trait Approval {
    /// Report ongoing work separately from prompts and diagnostics.
    fn progress(&mut self, _event: Progress<'_>) {}

    fn confirm(&mut self, description: &str) -> Result<()>;

    /// Noninteractive callers cannot approve network or policy changes.
    fn confirm_settings(&mut self, description: &str) -> Result<()> {
        self.confirm(description)
    }
}

pub(crate) struct Deployment {
    name: String,
    directory: PathBuf,
    app: PathBuf,
    pub(crate) state: State,
    _maintenance: File,
    _exclusive: File,
    resource_locks: BTreeMap<String, File>,
}

impl Deployment {
    fn lock_application(name: &str, allow_new: bool) -> Result<Self> {
        validate_name(name)?;
        let maintenance = lock(".maintenance", true)?;
        let exclusive = lock(name, false)?;
        let directory = Path::new(APPS).join(name);
        let app = Path::new("/opt").join(name);
        if directory.try_exists()? {
            secure_directory(&directory)?;
        }
        let state = if directory.join("state.json").try_exists()? {
            secure_directory(&app)?;
            State::load(&directory)?
        } else {
            ensure!(allow_new && !app.try_exists()?, "Not registered or installation path already occupied");
            if directory.try_exists()? {
                ensure!(is_config_only(&directory)?, "Incomplete installation requires inspection");
                Local::load(&directory)?;
            }
            State::default()
        };
        let mut deployment = Self {
            name: name.into(), app, directory, state, _exclusive: exclusive, _maintenance: maintenance,
            resource_locks: BTreeMap::new(),
        };
        let mut paths: Vec<_> = deployment.state.resources.keys().cloned().collect();
        if let Some(checkpoint) = &deployment.state.checkpoint {
            paths.extend(checkpoint.incoming.keys().cloned());
        }
        deployment.reserve(paths)?;
        Ok(deployment)
    }

    fn acquire(name: &str, allow_new: bool) -> Result<Self> {
        let mut deployment = Self::lock_application(name, allow_new)?;
        if deployment.state.operations.first().is_some_and(|operation| operation.status == "running") {
            deployment.fail(Reason::OperationInterrupted, "Interrupted operation")?;
        }
        Ok(deployment)
    }

    fn reserve(&mut self, paths: impl IntoIterator<Item = String>) -> Result<()> {
        for path in paths {
            let key = format!(".file-{}", digest(path.as_bytes()));
            if !self.resource_locks.contains_key(&key) {
                self.resource_locks.insert(key.clone(), lock(&key, false)?);
            }
        }
        Ok(())
    }

    pub(crate) fn open(name: &str) -> Result<Self> {
        Self::acquire(name, false)
    }

    fn socket(&self) -> String {
        format!("uma-{}.socket", self.name)
    }

    fn release(&self, id: &str) -> PathBuf {
        self.app.join("releases").join(id)
    }

    fn enter(&mut self, stage: Stage, approval: &mut dyn Approval) -> Result<()> {
        self.state.enter(&self.directory, stage)?;
        approval.progress(Progress::Stage(stage));
        Ok(())
    }

    fn finalize<T>(&mut self, result: Result<T>) -> Result<T> {
        if let Err(error) = &result {
            self.fail(Reason::from_error(error), &error.to_string())?;
            if self.state.version.is_none() && !self.state.recovery_required {
                if let Some(uid) = self.state.account_uid {
                    remove_account(&self.name, uid)?;
                }
                fs::remove_dir_all(&self.app)?;
                if self.directory.join("local.yml").try_exists()? {
                    remove_file(&self.directory.join("state.json"))?;
                    remove_file(&self.directory.join("uma.yml"))?;
                    remove_file(&self.directory.join("env.template"))?;
                } else {
                    fs::remove_dir_all(&self.directory)?;
                }
            }
        }
        result
    }
}

/// Runtime changes never enable or disable units at boot.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ServiceAction {
    Stop,
    Start,
    Restart,
}

/// Control application units without changing the installation or reconciling an interrupted update.
pub fn manage_services(name: &str, action: ServiceAction) -> Result<()> {
    let deployment = Deployment::lock_application(name, false)?;
    let state = &deployment.state;
    ensure!(state.version.is_some() && !state.units.is_empty(), "Incomplete installation");
    if action == ServiceAction::Stop {
        return stop_units(&state.units);
    }

    ensure!(!state.recovery_required, "Manual recovery required");
    ensure!(state.checkpoint.is_none() && !deployment.app.join(".blocked").try_exists()?
        && !state.operations.first().is_some_and(|operation| operation.status == "running"),
        "Interrupted operation; run uma up to reconcile");
    ensure!(state.account_uid == Some(account(name)?.0.as_raw()), "Service account changed");
    for unit in &state.units {
        let path = format!("/etc/systemd/system/{unit}");
        let expected = state.resources.get(&path).context("Unregistered systemd unit")?;
        check_file(Path::new(&path), Some(expected))?;
    }
    mdns::prepare_mdns(state.network.as_ref())?;
    if action == ServiceAction::Restart {
        stop_units(&state.units)?;
    }
    start_units(&state.units, &BTreeMap::new())?;
    mdns::check_publication(name, state.network.as_ref())
}
