//! Check the approved source and install or update an application.
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use pep440_rs::Version;
use uuid::Uuid;

use super::{Approval, Deployment, Restore};
use super::resources::{check_file, prepare_env, write_env};
use super::restore::Backup;
use crate::manifest::{Local, Manifest};
use crate::network::{Overrides, mdns, tls};
use crate::reason::{Reason, WithReason};
use crate::source::{Source, Target, Wheel, install_uv, pypi};
use crate::state::{Origin, Stage, release_id};
use crate::system::Layout;
use crate::system::accounts::{account, create_account, is_account_available};
use crate::system::files::{APPS, create_directory, is_config_only, remove_file, switch_release, write_atomic};
use crate::system::systemd::{check_unit_available, control, enable_units, run_hook, start_units, stop_units};

impl Deployment {
    pub(crate) fn begin_update(&mut self, origin: Origin) -> Result<Uuid> {
        let id = self.state.begin(origin, "update", None)?;
        self.state.save(&self.directory)?;
        Ok(id)
    }

    pub(crate) fn begin_check(&mut self) -> Result<Uuid> {
        ensure!(self.state.version.is_some(), "Incomplete installation");
        let id = self.state.begin(Origin::Api, "update_check", None)?;
        self.state.save(&self.directory)?;
        Ok(id)
    }

    /// Only query the approved source. A check must never prepare or switch releases.
    pub(crate) fn check_update(&mut self, requested: Option<&Version>) -> Result<()> {
        let index = self.state.source.index().context("Missing update source")?;
        let installed = self.state.version.as_ref().context("Incomplete installation")?;
        match pypi::resolve_version(index, &self.state.distribution, requested) {
            Ok(version) => {
                if version > *installed {
                    self.state.operation()?.result.version_new = Some(version);
                }
                self.state.finish(None)?;
                self.state.save(&self.directory)
            }
            Err(error) => {
                self.fail(Reason::from_error(&error), &error.to_string())?;
                Err(error)
            }
        }
    }

    /// The caller can acknowledge a durable request before downloading or stopping anything.
    pub(crate) fn update(&mut self, version: Option<Version>, overrides: Overrides, approval: &mut dyn Approval) -> Result<()> {
        let result = (|| {
            let local = Local::load(&self.directory)?;
            let proposed = self.state.proposed_source(&self.directory, &local)?;
            let index = proposed.index()
                .ok_or_else(|| Reason::SourceNotConfigured.error("Local installation requires a wheel"))?;
            if proposed != self.state.source {
                approval.confirm(&format!("Change update source for {} from {} to {}?",
                    self.name, self.state.source.label(), proposed.label()))?;
            }
            let target = Target::PyPi {
                package: self.state.distribution.clone(), version, index: index.clone(),
            };
            self.apply(Wheel::load(&target)?, &proposed, Backup::default(), overrides, approval)
        })();
        self.finalize(result)
    }

    fn preflight(&self, wheel: &Wheel, layout: &Layout, summary: &str, approval: &mut dyn Approval) -> Result<()> {
        for (path, expected) in &self.state.resources {
            check_file(Path::new(path), Some(expected))?;
        }
        for path in layout.files.keys().filter(|path| !self.state.resources.contains_key(*path)) {
            check_file(Path::new(path), None)?;
            if let Some(unit) = path.strip_prefix("/etc/systemd/system/") {
                check_unit_available(unit)?;
            }
        }

        let old_generators = if self.state.version.is_some() {
            Manifest::parse_installed(&fs::read(self.directory.join("uma.yml"))?)?.generate
        } else {
            BTreeMap::new()
        };
        if layout.hashes() != self.state.resources ||
            serde_json::to_value(old_generators)? != serde_json::to_value(&wheel.manifest.generate)? {
            let mut description = format!("{summary}Managed system resources:\n");
            for (path, content) in &layout.files {
                description.push_str(&format!("{path}\n"));
                if !path.starts_with("/usr/share/icons/") {
                    let text = std::str::from_utf8(content)?;
                    ensure!(!text.chars().any(|letter| letter.is_control() && !"\n\t".contains(letter)),
                        "Unsupported control characters");
                    description.push_str(text);
                    description.push('\n');
                }
            }
            for (name, resource) in &wheel.manifest.generate {
                description.push_str(&format!("Generate {name}: {resource:?}\n"));
            }
            description.push_str("Custom system files can execute privileged code. Approve?");
            approval.confirm(&description)?;
        }
        Ok(())
    }

    fn apply(&mut self, wheel: Wheel, approved: &Source, backup: Backup, overrides: Overrides, approval: &mut dyn Approval) -> Result<()> {
        ensure!(wheel.manifest.name == self.name, Reason::PackageInvalidManifest.error("Manifest application name changed"));
        let previous = self.state.version.clone();
        let operation = self.state.operation()?;
        operation.stage = Stage::PkgValidate;
        if previous.as_ref().is_none_or(|installed| wheel.version > *installed) {
            operation.result.version_new = Some(wheel.version.clone());
        }
        let local = Local::load(&self.directory)?;
        let github = !wheel.revisions.is_empty();
        let fallback = if github { approved } else { &wheel.origin };
        let source = fallback.resolve(local.sources.as_ref(), wheel.manifest.sources.as_ref());
        let newer = self.state.needs_installation(&wheel.distribution, &source, &wheel.version)?;
        let changed_build = wheel.revisions != self.state.revisions && (github || wheel.origin.index().is_some());
        if !newer && !changed_build {
            if !overrides.is_empty() || (self.directory.join("env.template").try_exists()? && self.state.network.is_some()) {
                return self.configure_installed(Some((overrides, approval)));
            }
            self.state.finish(None)?;
            return self.state.save(&self.directory);
        }
        if previous.is_some() {
            self.state.save(&self.directory)?;
        }
        let selected_by = if local.sources.is_some() {
            "local.yml"
        } else if wheel.manifest.sources.is_some() {
            "uma.yml"
        } else {
            "installation"
        };
        let origin = if github {
            wheel.revisions.iter().map(|(repo, sha)| format!("gh:{repo}@{sha}")).collect::<Vec<_>>().join(", ")
        } else {
            wheel.origin.label().to_owned()
        };
        let summary = format!(include_str!("templates/install.txt"),
            distribution = wheel.distribution, version = wheel.version, app = self.name,
            origin = origin, source = source.label(), selected_by = selected_by);
        if previous.is_some() && (approved != &source || github || approved != &wheel.origin
            || self.state.distribution != wheel.distribution) {
            approval.confirm(&format!("{summary}Previously approved: {} ({}). Approve source change?",
                approved.label(), self.state.distribution))?;
        }
        let layout = Layout::build(&wheel.manifest, &wheel.resources).with_reason(Reason::PackageInvalidManifest)?;
        let config = self.plan_configuration(&wheel.manifest, &layout.units, local, overrides, approval)?;
        let network = config.network.as_ref();
        self.reserve(layout.files.keys().cloned())?;
        self.preflight(&wheel, &layout, &summary, approval)?;
        mdns::prepare_mdns(network)?;
        if previous.is_none() {
            // Paths may have been occupied while the administrator was reviewing the prompts.
            ensure!(!self.app.try_exists()?, "Installation path already occupied");
            ensure!(!self.directory.try_exists()? || is_config_only(&self.directory)?,
                "Incomplete installation requires inspection");
            create_directory(Path::new(APPS), 0o700)?;
            create_directory(&self.directory, 0o700)?;
            create_directory(&self.app, 0o755)?;
        }
        self.state.enter(&self.directory, Stage::EnvPrepare)?;
        let index = source.index().cloned().unwrap_or_default();
        install_uv(&index).with_reason(Reason::PackageInstallFailed)?;
        let old_release = self.state.installed_release();
        let id = release_id(&wheel.version, &wheel.revisions);
        let release = self.release(&id);
        create_directory(&self.app.join("releases"), 0o755)?;
        ensure!(!release.try_exists()?, "Release directory is already occupied");
        self.state.pending_release = Some(id.clone());
        self.state.enter(&self.directory, Stage::PkgInstall)?;
        wheel.prepare(Path::new("/opt/uma/bin/uv"), Path::new("/opt/uma/python"), &release, &index)
            .with_reason(Reason::PackageInstallFailed)?;
        for (name, component) in &wheel.manifest.components {
            if let Some(action) = &component.cmd {
                let program = action.expand(name, "cmd")?;
                ensure!(release.join("bin").join(&program[0]).is_file(),
                    Reason::PackageInvalidManifest.error("Missing service command"));
            }
        }
        if previous.is_none() {
            let (uid, gid) = create_account(&self.app.join("state"), &self.name)?;
            self.state.account_uid = Some(uid.as_raw());
            self.state.save(&self.directory)?;
            backup.initialize(&self.app, uid, gid)?;
            symlink("current/bin", self.app.join("bin"))?;
        }
        let (uid, gid) = account(&self.name)?;
        ensure!(self.state.account_uid == Some(uid.as_raw()), "Service account changed");
        let env = self.app.join("generated/.candidate");
        let template = wheel.resources.get("env.template").map_or(&[][..], Vec::as_slice);
        write_env(&env, &prepare_env(&wheel.manifest, template, &self.app, gid, &backup, network)?, gid)?;
        let certs = tls::Certificates::prepare(&self.app, gid, &wheel.manifest, network)?;
        let hooks = &wheel.manifest.update;
        if previous.is_some() {
            self.state.enter(&self.directory, Stage::HookCheck)?;
            if let Some(check) = &hooks.check {
                run_hook(&self.name, &release, &env, "check", check)?;
            }
        }
        self.checkpoint(Some(&layout))?;
        self.state.enter(&self.directory, Stage::SvcStop)?;
        write_atomic(&self.app.join(".blocked"), b"", 0o600)?;
        stop_units(&self.state.units).with_reason(Reason::OperationServiceFailed)?;
        if previous.is_some() {
            if let Some(before) = &hooks.before {
                self.state.enter(&self.directory, Stage::HookBefore)?;
                run_hook(&self.name, &release, &env, "before", before)?;
            }
        }
        certs.install(&self.app)?;
        if previous.is_none() && let Some(bootstrap) = &wheel.manifest.bootstrap {
            self.state.enter(&self.directory, Stage::HookBootstrap)?;
            run_hook(&self.name, &release, &env, "bootstrap", bootstrap)?;
        }

        self.state.enter(&self.directory, Stage::VerSwap)?;
        self.install_files(&layout)?;
        fs::rename(&env, self.app.join("generated/.env"))?;
        write_atomic(&self.directory.join("env.template"), template, 0o600)?;
        mdns::set_mdns(&self.name, network)?;
        switch_release(&self.app, &id)?;
        write_atomic(&self.directory.join("uma.yml"),
            wheel.resources.get("uma.yml").context("Missing uma.yml")?, 0o600)?;
        if previous.is_some() {
            if let Some(after) = &hooks.after {
                self.state.enter(&self.directory, Stage::HookAfter)?;
                run_hook(&self.name, &release, &self.app.join("generated/.env"), "after", after)?;
            }
        }
        let units = self.state.checkpoint.as_ref().context("Missing checkpoint")?.units.clone();
        enable_units(&layout.units, &units).with_reason(Reason::OperationServiceFailed)?;
        control(&["enable", "--now", &self.socket()]).with_reason(Reason::OperationServiceFailed)?;
        self.state.enter(&self.directory, Stage::SvcStart)?;
        remove_file(&self.app.join(".blocked"))?;
        start_units(&layout.units, &units).with_reason(Reason::OperationServiceFailed)?;

        mdns::check_publication(&self.name, network)?;
        config.persist(&self.directory)?;
        let mut committed = self.state.clone();
        committed.network = config.network;
        committed.units = layout.units.clone();
        committed.resources = layout.hashes();
        committed.record_release(wheel.version);
        committed.revisions = wheel.revisions;
        committed.pending_release = None;
        committed.distribution = wheel.distribution;
        committed.source = source;
        committed.checkpoint = None;
        committed.recovery_required = false;
        committed.finish(None)?;
        committed.save(&self.directory)?;
        self.state = committed;
        self.clean_backup()?;
        if let Some(old) = old_release {
            fs::remove_dir_all(self.release(&old))?;
        }
        Ok(())
    }
}

/// Install an explicit wheel or update an existing application from its registered source.
pub fn up(target: Target, restore: Restore<'_>, overrides: Overrides, approval: &mut dyn Approval) -> Result<()> {
    let wheel = match &target {
        Target::Registered(name) => {
            ensure!(!restore.requested(), "Restore options require a new installation");
            let mut deployment = Deployment::open(name)?;
            deployment.begin_update(Origin::Cli)?;
            return deployment.update(None, overrides, approval);
        }
        Target::PyPi { .. } | Target::Local(_) | Target::GitHub(_) => Wheel::load(&target)?,
    };
    let mut deployment = if restore.requested() {
        let deployment = Deployment::lock_application(&wheel.manifest.name, true)?;
        ensure!(deployment.state.version.is_none(), "Restore options require a new installation");
        deployment
    } else {
        Deployment::acquire(&wheel.manifest.name, true)?
    };
    let new = deployment.state.version.is_none();
    let backup = restore.open(&deployment.app)?;
    if new {
        ensure!(deployment.state.operations.is_empty(), "Incomplete installation requires inspection");
        ensure!(is_account_available(&deployment.name)?, "Account name already in use");
    }
    deployment.state.begin(Origin::Cli, if new { "install" } else { "update" }, Some(wheel.version.clone()))?;
    if !new {
        deployment.state.save(&deployment.directory)?;
    }
    let approved = deployment.state.source.clone();
    let result = deployment.apply(wheel, &approved, backup, overrides, approval);
    // Nothing belongs to this installation until all approvals have been granted.
    if new && deployment.state.operation().is_ok_and(|operation| operation.stage == Stage::PkgValidate) {
        return result;
    }
    deployment.finalize(result)
}
