//! Apply local settings to the installed release, without downloading or running package hooks.
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, ensure};

use super::{Approval, Change, Deployment, Progress};
use super::resources::{check_file, prepare_env, write_env};
use super::restore::Backup;
use crate::manifest::{Local, Manifest};
use crate::network::{Network, Overrides, mdns};
use crate::network::tls::Certificates;
use crate::state::{Origin, Stage};
use crate::system::accounts::account;
use crate::system::files::{APPS, is_config_only, remove_file, write_atomic};
use crate::system::systemd::{start_units, stop_units};

pub(super) struct Configuration {
    pub network: Option<Network>,
    local: Option<String>,
}

impl Configuration {
    pub(super) fn persist(&self, directory: &Path) -> Result<bool> {
        if let Some(contents) = &self.local {
            let path = directory.join("local.yml");
            if !path.try_exists()? || fs::read(&path)? != contents.as_bytes() {
                write_atomic(&path, contents.as_bytes(), 0o600)?;
                return Ok(true);
            }
        }
        Ok(false)
    }
}

impl Deployment {
    pub(super) fn plan_configuration(
        &self, manifest: &Manifest, units: &[String], mut local: Local, overrides: Overrides, approval: &mut dyn Approval,
    ) -> Result<Configuration> {
        let persist = !overrides.is_empty();
        let update = local.update;
        overrides.apply(&mut local);
        let network = Network::resolve(manifest, &local)?;
        if network.as_ref().is_some_and(|settings| settings.mdns) {
            mdns::check_mdns(&self.name, units)?;
        }
        let mut changes = String::new();
        if let Some(settings) = &network && self.state.network != network {
            changes.push_str(&format!(include_str!("templates/network.txt"),
                bind = settings.bind, port = settings.port, hosts = settings.hosts.join(", "),
                https = settings.https, mdns = settings.mdns));
        }
        if self.state.network != network && network.as_ref().is_some_and(|settings| !settings.bind.is_loopback()) {
            changes.push_str("This application will be reachable over the network.\n");
        }
        if local.update != update {
            changes.push_str(&format!("In-app updates: {}\n", local.update));
        }
        if !changes.is_empty() {
            let question = format!("Apply settings to {}?\n{changes}", self.name);
            if local.update != update || network.as_ref().is_some_and(|settings| !settings.bind.is_loopback()) {
                approval.confirm_settings(&question)?;
            } else if self.state.version.is_some() || persist {
                approval.confirm(&question)?;
            }
        }
        Ok(Configuration {
            network,
            local: if persist { Some(serde_yaml_ng::to_string(&local)?) } else { None },
        })
    }

    fn save_configuration(&mut self, config: Configuration, restarted: bool) -> Result<Change> {
        let saved = config.persist(&self.directory)?;
        let mut committed = self.state.clone();
        committed.network = config.network;
        committed.checkpoint = None;
        committed.recovery_required = false;
        committed.finish(None)?;
        committed.save(&self.directory)?;
        self.state = committed;
        self.clean_backup()?;
        Ok(if saved || restarted { Change::Configured } else { Change::Unchanged })
    }

    pub(super) fn configure_installed(&mut self, request: Option<(Overrides, &mut dyn Approval)>) -> Result<Change> {
        ensure!(self.state.version.is_some(), "Incomplete installation");
        let (uid, gid) = account(&self.name)?;
        ensure!(self.state.account_uid == Some(uid.as_raw()), "Service account changed");
        let manifest = Manifest::parse(&fs::read(self.directory.join("uma.yml"))?)?;
        ensure!(manifest.name == self.name, "Manifest application name changed");
        let renew_only = request.is_none();
        let (config, mut observer) = if let Some((overrides, approval)) = request {
            let config = self.plan_configuration(&manifest, &self.state.units, Local::load(&self.directory)?, overrides, approval)?;
            (config, Some(approval))
        } else {
            // A timer must not apply unapproved changes in local.yml.
            (Configuration { network: self.state.network.clone(), local: None }, None)
        };
        let network = config.network.as_ref();
        let certs = Certificates::prepare(&self.app, gid, &manifest, network)?;
        if renew_only && !certs.changed() {
            return Ok(Change::Unchanged);
        }
        mdns::prepare_mdns(network)?;
        let env = self.app.join("generated/.env");
        let current = fs::read_to_string(&env)?;
        let rendered = if renew_only {
            current.clone()
        } else {
            let template = fs::read(self.directory.join("env.template"))
                .context("Missing installed env.template; update the application first")?;
            prepare_env(&manifest, &template, &self.app, gid, &Backup::default(), network)?
        };
        if !certs.changed() && current == rendered && config.network == self.state.network {
            mdns::check_publication(&self.name, network)?;
            return self.save_configuration(config, false);
        }
        for (path, expected) in &self.state.resources {
            check_file(Path::new(path), Some(expected))?;
        }
        self.checkpoint(None)?;
        let checkpoint = self.state.checkpoint.as_ref().context("Missing checkpoint")?;
        let active = checkpoint.active_services();
        let previous = checkpoint.units.clone();
        self.state.enter(&self.directory, Stage::SvcStop)?;
        if let Some(approval) = &mut observer {
            approval.progress(Progress::Stage(Stage::SvcStop));
        }
        write_atomic(&self.app.join(".blocked"), b"", 0o600)?;
        stop_units(&active)?;
        certs.install(&self.app)?;
        write_env(&env, &rendered, gid)?;
        mdns::set_mdns(&self.name, network)?;
        self.state.operation()?.stage = Stage::SvcStart;
        self.state.save(&self.directory)?;
        if let Some(approval) = observer {
            approval.progress(Progress::Stage(Stage::SvcStart));
        }
        remove_file(&self.app.join(".blocked"))?;
        start_units(&active, &previous)?;
        mdns::check_publication(&self.name, network)?;
        self.save_configuration(config, true)
    }
}

/// Apply settings to an installed package, even when it has no update source.
pub fn configure(name: &str, overrides: Overrides, approval: &mut dyn Approval) -> Result<()> {
    let mut deployment = Deployment::open(name)?;
    ensure!(deployment.state.version.is_some(), "Incomplete installation");
    deployment.state.begin(Origin::Cli, "configure", None)?;
    let result = deployment.configure_installed(Some((overrides, approval)));
    deployment.finalize(result)?;
    Ok(())
}

/// Renew certificates independently, so one unavailable application cannot block others.
pub fn renew() -> Result<()> {
    let mut failed = Vec::new();
    for entry in fs::read_dir(APPS)? {
        let item = entry?;
        if is_config_only(&item.path())? {
            continue;
        }
        let name = item.file_name().into_string().map_err(|_| anyhow::anyhow!("Invalid registry entry"))?;
        let result = (|| -> Result<()> {
            let mut deployment = Deployment::lock_application(&name, false)?;
            if deployment.state.version.is_none() {
                return Ok(());
            }
            deployment.state.begin(Origin::Cli, "configure", None)?;
            let result = deployment.configure_installed(None);
            deployment.finalize(result)?;
            Ok(())
        })();
        if let Err(error) = result {
            failed.push(format!("{name}: {error}"));
        }
    }
    ensure!(failed.is_empty(), "Certificate renewal failed: {}", failed.join("; "));
    Ok(())
}
