//! Checkpoint the current release and recover from failed or interrupted operations.
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use anyhow::{Result, ensure};

use super::Deployment;
use super::resources::{check_file, write_env};
use crate::network::{mdns, tls};
use crate::reason::Reason;
use crate::state::{Checkpoint, Stage};
use crate::system::Layout;
use crate::system::accounts::account;
use crate::system::files::{create_directory, digest, lock, protected_file, remove_file, switch_release, write_atomic};
use crate::system::systemd::{control, enable_units, inspect, start_units};

impl Deployment {
    pub(super) fn checkpoint(&mut self, layout: Option<&Layout>) -> Result<()> {
        self.clean_backup()?;
        let mut units = BTreeMap::new();
        for name in &self.state.units {
            units.insert(name.clone(), inspect(name)?);
        }
        let backup = self.directory.join("backup");
        create_directory(&backup, 0o700)?;
        if layout.is_some() {
            for path in self.state.resources.keys() {
                write_atomic(&backup.join(digest(path.as_bytes())), &fs::read(path)?, 0o600)?;
            }
        }
        for name in ["local.yml", "env.template"] {
            let path = self.directory.join(name);
            if protected_file(&path, 0o022)? {
                write_atomic(&backup.join(name), &fs::read(path)?, 0o600)?;
            }
        }
        if self.state.version.is_some() {
            write_atomic(&backup.join("env"), &fs::read(self.app.join("generated/.env"))?, 0o600)?;
            write_atomic(&backup.join("manifest"), &fs::read(self.directory.join("uma.yml"))?, 0o600)?;
        }
        self.state.checkpoint = Some(Checkpoint {
            configuration_only: layout.is_none(),
            units,
            incoming: layout.map_or_else(|| self.state.resources.clone(), Layout::hashes),
        });
        self.state.save(&self.directory)
    }

    pub(super) fn clean_backup(&self) -> Result<()> {
        for backup in [self.directory.join("backup"), self.app.join("generated/.tls-backup")] {
            if backup.try_exists()? {
                fs::remove_dir_all(backup)?;
            }
        }
        Ok(())
    }

    fn restore(&self, checkpoint: &Checkpoint) -> Result<()> {
        let backup = self.directory.join("backup");
        if self.state.version.is_some() {
            write_atomic(&self.app.join(".blocked"), b"", 0o600)?;
            let units = if checkpoint.configuration_only { checkpoint.active_services() } else { self.state.units.clone() };
            for unit in units {
                control(&["stop", &unit])?;
            }
        }
        tls::rollback(&self.app)?;
        for name in ["local.yml", "env.template"] {
            let source = backup.join(name);
            if source.try_exists()? {
                write_atomic(&self.directory.join(name), &fs::read(source)?, 0o600)?;
            } else {
                remove_file(&self.directory.join(name))?;
            }
        }
        mdns::prepare_mdns(self.state.network.as_ref())?;
        mdns::set_mdns(&self.name, self.state.network.as_ref())?;
        if checkpoint.configuration_only {
            let (_, gid) = account(&self.name)?;
            write_env(&self.app.join("generated/.env"), &fs::read_to_string(backup.join("env"))?, gid)?;
            remove_file(&self.app.join(".blocked"))?;
            start_units(&checkpoint.active_services(), &checkpoint.units)?;
            return mdns::check_publication(&self.name, self.state.network.as_ref());
        }
        let _guard = lock(".resources", false)?;
        for (path, hash) in &checkpoint.incoming {
            if !self.state.resources.contains_key(path) && Path::new(path).try_exists()? {
                check_file(Path::new(path), Some(hash))?;
                if let Some(unit) = path.strip_prefix("/etc/systemd/system/") {
                    if !unit.contains('@') {
                        control(&["disable", "--now", unit])?;
                    }
                }
                fs::remove_file(path)?;
            }
        }
        for (path, hash) in &self.state.resources {
            let data = fs::read(backup.join(digest(path.as_bytes())))?;
            ensure!(digest(&data) == *hash, "Invalid backup");
            write_atomic(Path::new(path), &data, 0o644)?;
        }
        if let Some(id) = self.state.installed_release() {
            let (_, gid) = account(&self.name)?;
            write_env(&self.app.join("generated/.env"), &fs::read_to_string(backup.join("env"))?, gid)?;
            write_atomic(&self.directory.join("uma.yml"), &fs::read(backup.join("manifest"))?, 0o600)?;
            switch_release(&self.app, &id)?;
        }
        control(&["daemon-reload"])?;
        enable_units(&self.state.units, &checkpoint.units)?;
        remove_file(&self.app.join(".blocked"))?;
        start_units(&self.state.units, &checkpoint.units)?;
        mdns::check_publication(&self.name, self.state.network.as_ref())
    }

    pub(super) fn fail(&mut self, reason: Reason, message: &str) -> Result<()> {
        if self.state.operations.first().is_none_or(|operation| operation.status != "running") {
            return Ok(());
        }
        if self.state.operation()?.action == "update_check" {
            self.state.finish(Some((reason, message)))?;
            return self.state.save(&self.directory);
        }
        let mut diagnostic = message.to_owned();
        if let Some(checkpoint) = &self.state.checkpoint {
            if !self.state.recovery_required {
                if let Err(error) = self.restore(checkpoint) {
                    self.state.recovery_required = true;
                    diagnostic.push_str(&format!("; rollback failed: {error}"));
                }
            }
            if self.state.recovery_required {
                write_atomic(&self.app.join(".blocked"), b"", 0o600)?;
                for unit in checkpoint.incoming_units() {
                    if Path::new("/etc/systemd/system").join(unit).exists()
                        && let Err(error) = control(&["stop", unit]) {
                        diagnostic.push_str(&format!("; {error}"));
                    }
                }
            } else {
                self.state.checkpoint = None;
            }
        }
        let pending = if self.state.recovery_required { None } else { self.state.pending_release.take() };
        self.state.finish(Some((reason, &diagnostic)))?;
        self.state.save(&self.directory)?;
        if !self.state.recovery_required {
            self.clean_backup()?;
            remove_file(&self.app.join("generated/.candidate"))?;
            // Before pending_release existed, every candidate had a strictly newer version.
            let candidate = pending.or_else(|| self.state.operations.first()
                .filter(|operation| !matches!(operation.stage, Stage::EnvPrepare | Stage::PkgValidate | Stage::PkgDownload))
                .and_then(|operation| operation.result.version_new.as_ref())
                .filter(|target| self.state.version.as_ref().is_none_or(|version| *target > version))
                .map(ToString::to_string));
            if let Some(id) = candidate {
                ensure!(id.starts_with(|letter: char| letter.is_ascii_alphanumeric())
                    && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"-_.!+".contains(&byte))
                    && self.state.installed_release().as_ref() != Some(&id), "Invalid pending release");
                let path = self.release(&id);
                if path.try_exists()? {
                    fs::remove_dir_all(path)?;
                }
            }
        }
        Ok(())
    }
}
