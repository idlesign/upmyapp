use std::collections::BTreeMap;
use std::fs::{self, File};
use std::os::unix::fs::{FileTypeExt, MetadataExt, symlink};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use nix::unistd::{Gid, Group, Uid, User};
use uuid::Uuid;

use crate::files::{APPS, create_directory, digest, lock, remove_file, secure_directory, switch_release};
use crate::manifest::{Local, Manifest, validate_name};
use crate::network::Overrides;
use crate::{services, tls};
use crate::reason::{Reason, WithReason};
use crate::resources::{prepare_env, write_env};
use crate::restore::Backup;
use crate::source::{Source, Target, Wheel, pypi};
use crate::state::{Checkpoint, Origin, Stage, State, write_atomic};
use crate::system::{Layout, command, control, enable_units, inspect, run_hook, start_units, stop_units};
use crate::uv::install_uv;

pub use crate::restore::Restore;

/// Interactive installs report system changes; API requests always refuse them.
pub trait Approval {
    fn confirm(&mut self, description: &str) -> Result<()>;

    /// Noninteractive callers cannot approve network or policy changes.
    fn confirm_settings(&mut self, description: &str) -> Result<()> {
        self.confirm(description)
    }
}

pub(crate) struct Deployment {
    pub(crate) name: String,
    pub(crate) directory: PathBuf,
    pub(crate) app: PathBuf,
    pub(crate) state: State,
    _maintenance: File,
    _exclusive: File,
    resource_locks: BTreeMap<String, File>,
}

pub(crate) fn check_file(path: &Path, expected: Option<&String>) -> Result<()> {
    let parent = path.parent().context("Missing parent")?;
    if parent.try_exists()? {
        secure_directory(parent)?;
    }
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            ensure!(metadata.is_file() && expected.is_some(), "Refusing to overwrite {}", path.display());
            ensure!(Some(&digest(&fs::read(path)?)) == expected, "Modified file: {}", path.display());
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && expected.is_none() => (),
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

pub(crate) fn account(name: &str) -> Result<(Uid, Gid)> {
    let user = User::from_name(name)?.context("Missing service account")?;
    let group = Group::from_name(name)?.context("Missing service group")?;
    ensure!(!user.uid.is_root() && user.gid == group.gid && group.gid.as_raw() > 0, "Invalid service account");
    Ok((user.uid, user.gid))
}

fn create_account(app: &Path, name: &str) -> Result<(Uid, Gid)> {
    ensure!(User::from_name(name)?.is_none() && Group::from_name(name)?.is_none(),
        "Service account or group already exists");
    let status = command("/usr/sbin/useradd")
        .args(["--system", "--user-group", "--no-create-home", "--shell", "/usr/sbin/nologin", "--home-dir"])
        .arg(app.join("state")).arg(name).output()?;
    ensure!(status.status.success(), "Cannot create service account");
    account(name)
}

impl Deployment {
    pub(crate) fn lock_application(name: &str, allow_new: bool) -> Result<Self> {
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
                ensure!(crate::files::is_config_only(&directory)?, "Incomplete installation requires inspection");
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

    fn release(&self, version: &pep440_rs::Version) -> PathBuf {
        self.app.join("releases").join(version.to_string())
    }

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
    pub(crate) fn check_update(&mut self) -> Result<()> {
        let index = self.state.source.index().context("Missing update source")?;
        let installed = self.state.version.as_ref().context("Incomplete installation")?;
        match pypi::latest(index, &self.state.distribution) {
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
    pub(crate) fn update(&mut self, overrides: Overrides, approval: &mut dyn Approval) -> Result<()> {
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
                package: self.state.distribution.clone(), version: None, index: index.clone(),
            };
            self.apply(Wheel::load(&target)?, &proposed, Backup::default(), overrides, approval)
        })();
        self.finalize(result)
    }

    pub(crate) fn finalize(&mut self, result: Result<()>) -> Result<()> {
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

    fn preflight(&self, wheel: &Wheel, layout: &Layout, summary: &str, approval: &mut dyn Approval) -> Result<()> {
        for (path, expected) in &self.state.resources {
            check_file(Path::new(path), Some(expected))?;
        }
        for path in layout.files.keys().filter(|path| !self.state.resources.contains_key(*path)) {
            check_file(Path::new(path), None)?;
            if let Some(unit) = path.strip_prefix("/etc/systemd/system/") {
                let probe = unit.replace("@.service", "@probe.service");
                let output = command("/usr/bin/systemctl")
                    .args(["show", "-p", "LoadState", "--value", &probe]).output()?;
                ensure!(output.stdout == b"not-found\n", "Unit name unavailable: {unit}");
            }
        }

        let old_generators = if self.state.version.is_some() {
            Manifest::parse_installed(&fs::read(self.directory.join("uma.yml"))?)?.generate
        } else {
            BTreeMap::new()
        };
        if layout.hashes() != self.state.resources ||
            serde_json::to_value(old_generators)? != serde_json::to_value(&wheel.manifest.generate)? {
            let mut description = format!("{summary}\nManaged system resources:\n");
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
        let source = wheel.origin.resolve(local.sources.as_ref(), wheel.manifest.sources.as_ref());
        if !self.state.needs_installation(&wheel.distribution, &source, &wheel.version)? {
            if !overrides.is_empty() || (self.directory.join("env.template").try_exists()? && self.state.network.is_some()) {
                return self.configure_installed(Some((overrides, approval)));
            }
            self.state.finish(None)?;
            return self.state.save(&self.directory);
        }
        self.state.save(&self.directory)?;
        let selected_by = if local.sources.is_some() {
            "local.yml"
        } else if wheel.manifest.sources.is_some() {
            "uma.yml"
        } else {
            "installation"
        };
        let summary = format!("Install {} {} as {}?\nPackage from: {}\nUpdate source: {} ({selected_by})",
            wheel.distribution, wheel.version, self.name, wheel.origin.label(), source.label());
        if previous.is_some() && (approved != &source || approved != &wheel.origin
            || self.state.distribution != wheel.distribution) {
            approval.confirm(&format!("{summary}\nPreviously approved: {} ({}). Approve source change?",
                approved.label(), self.state.distribution))?;
        }
        let layout = Layout::build(&wheel.manifest, &wheel.resources).with_reason(Reason::PackageInvalidManifest)?;
        let config = self.plan_configuration(&wheel.manifest, &layout.units, local, overrides, approval)?;
        let network = config.network.as_ref();
        self.reserve(layout.files.keys().cloned())?;
        self.preflight(&wheel, &layout, &summary, approval)?;
        self.state.enter(&self.directory, Stage::EnvPrepare)?;
        let index = source.index().cloned().unwrap_or_default();
        install_uv(&index).with_reason(Reason::PackageInstallFailed)?;
        let release = self.release(&wheel.version);
        create_directory(&self.app.join("releases"), 0o755)?;
        ensure!(!release.try_exists()?, "Release directory is already occupied");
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
            let (uid, gid) = create_account(&self.app, &self.name)?;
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
        services::set_mdns(&self.name, network)?;
        switch_release(&self.app, &wheel.version.to_string())?;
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

        services::check_publication(&self.name, network)?;
        config.persist(&self.directory)?;
        let mut committed = self.state.clone();
        committed.network = config.network;
        committed.units = layout.units.clone();
        committed.resources = layout.hashes();
        committed.record_release(wheel.version);
        committed.distribution = wheel.distribution;
        committed.source = source;
        committed.checkpoint = None;
        committed.recovery_required = false;
        committed.finish(None)?;
        committed.save(&self.directory)?;
        self.state = committed;
        self.clean_backup()?;
        if let Some(version) = previous {
            fs::remove_dir_all(self.release(&version))?;
        }
        Ok(())
    }

    pub(crate) fn checkpoint(&mut self, layout: Option<&Layout>) -> Result<()> {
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
            if crate::files::protected_file(&path, 0o022)? {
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

    fn install_files(&self, layout: &Layout) -> Result<()> {
        let _guard = lock(".resources", false)?;
        for unit in &self.state.units {
            if !layout.units.contains(unit) {
                control(&["disable", unit])?;
            }
        }
        for (path, hash) in &self.state.resources {
            if !layout.files.contains_key(path) {
                check_file(Path::new(path), Some(hash))?;
                fs::remove_file(path)?;
            }
        }
        for (path, content) in &layout.files {
            let destination = Path::new(path);
            create_directory(destination.parent().context("Missing parent")?, 0o755)?;
            check_file(destination, self.state.resources.get(path))?;
            if self.state.resources.get(path) != Some(&digest(content)) {
                write_atomic(destination, content, 0o644)?;
            }
        }
        control(&["daemon-reload"])
    }

    pub(crate) fn clean_backup(&self) -> Result<()> {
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
        services::set_mdns(&self.name, self.state.network.as_ref())?;
        if checkpoint.configuration_only {
            let (_, gid) = account(&self.name)?;
            write_env(&self.app.join("generated/.env"), &fs::read_to_string(backup.join("env"))?, gid)?;
            remove_file(&self.app.join(".blocked"))?;
            start_units(&checkpoint.active_services(), &checkpoint.units)?;
            return services::check_publication(&self.name, self.state.network.as_ref());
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
        if let Some(version) = &self.state.version {
            let (_, gid) = account(&self.name)?;
            write_env(&self.app.join("generated/.env"), &fs::read_to_string(backup.join("env"))?, gid)?;
            write_atomic(&self.directory.join("uma.yml"), &fs::read(backup.join("manifest"))?, 0o600)?;
            switch_release(&self.app, &version.to_string())?;
        }
        control(&["daemon-reload"])?;
        enable_units(&self.state.units, &checkpoint.units)?;
        remove_file(&self.app.join(".blocked"))?;
        start_units(&self.state.units, &checkpoint.units)?;
        services::check_publication(&self.name, self.state.network.as_ref())
    }

    fn fail(&mut self, reason: Reason, message: &str) -> Result<()> {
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
                let incoming: Vec<_> = checkpoint.incoming.keys().filter_map(|path| {
                    path.strip_prefix("/etc/systemd/system/").filter(|unit| !unit.starts_with("uma-")).map(str::to_owned)
                }).collect();
                for unit in incoming {
                    if Path::new("/etc/systemd/system").join(&unit).exists()
                        && let Err(error) = control(&["stop", &unit]) {
                        diagnostic.push_str(&format!("; {error}"));
                    }
                }
            } else {
                self.state.checkpoint = None;
            }
        }
        self.state.finish(Some((reason, &diagnostic)))?;
        self.state.save(&self.directory)?;
        if !self.state.recovery_required {
            self.clean_backup()?;
            remove_file(&self.app.join("generated/.candidate"))?;
            if let Some(target) = self.state.operations.first()
                .filter(|operation| !matches!(operation.stage, Stage::EnvPrepare | Stage::PkgValidate | Stage::PkgDownload))
                .and_then(|operation| operation.result.version_new.as_ref()) {
                if self.state.version.as_ref().is_none_or(|version| target > version)
                    && self.release(target).try_exists()? {
                    fs::remove_dir_all(self.release(target))?;
                }
            }
        }
        Ok(())
    }
}

fn remove_account(name: &str, expected: u32) -> Result<()> {
    ensure!(account(name)?.0.as_raw() == expected, "Refusing to delete a replaced account");
    let status = command("/usr/sbin/userdel").arg(name).output()?;
    ensure!(status.status.success(), "Cannot remove service account");
    Ok(())
}

fn remove_api_socket(name: &str) -> Result<()> {
    let path = Path::new("/run/uma").join(format!("{name}.sock"));
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let (_, group) = account(name)?;
    ensure!(metadata.file_type().is_socket() && metadata.uid() == 0 && metadata.gid() == group.as_raw(),
        "Refusing to remove unexpected file: {}", path.display());
    remove_file(&path)
}

/// Install an explicit wheel or update an existing application from its registered source.
pub fn up(target: Target, restore: Restore<'_>, overrides: Overrides, approval: &mut dyn Approval) -> Result<()> {
    let wheel = match &target {
        Target::Registered(name) => {
            ensure!(!restore.requested(), "Restore options require a new installation");
            let mut deployment = Deployment::open(name)?;
            deployment.begin_update(Origin::Cli)?;
            return deployment.update(overrides, approval);
        }
        Target::PyPi { .. } | Target::Local(_) => Wheel::load(&target)?,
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
        ensure!(User::from_name(&deployment.name)?.is_none() && Group::from_name(&deployment.name)?.is_none(),
            "Account name already in use");
        create_directory(Path::new(APPS), 0o700)?;
        create_directory(&deployment.directory, 0o700)?;
        create_directory(&deployment.app, 0o755)?;
    }
    deployment.state.begin(Origin::Cli, if new { "install" } else { "update" }, Some(wheel.version.clone()))?;
    deployment.state.save(&deployment.directory)?;
    let approved = deployment.state.source.clone();
    let result = deployment.apply(wheel, &approved, backup, overrides, approval);
    deployment.finalize(result)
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
    if action == ServiceAction::Restart {
        stop_units(&state.units)?;
    }
    start_units(&state.units, &BTreeMap::new())?;
    services::check_publication(name, state.network.as_ref())
}

/// Stop the app and remove its owned resources and data after confirmation.
pub fn down(name: &str, approval: &mut dyn Approval) -> Result<()> {
    let mut deployment = Deployment::open(name)?;
    let app = &deployment.app;
    let state = &mut deployment.state;
    let directory = &deployment.directory;
    ensure!(!state.recovery_required, "Manual recovery required before removal");
    for (path, hash) in &state.resources {
        check_file(Path::new(path), Some(hash))?;
    }
    approval.confirm(&format!("Stop {:?}, delete /opt/{name} including ALL application data, \
        registered resources and the service account?", state.units))?;
    let release = state.version.as_ref().map(|version| app.join("releases").join(version.to_string()));
    let socket = format!("uma-{name}.socket");
    state.begin(Origin::Cli, "remove", None)?;
    state.enter(directory, Stage::PkgRemove)?;
    let result: Result<()> = (|| {
        if let Some(release) = release {
            let manifest = Manifest::parse_installed(&fs::read(directory.join("uma.yml"))?)?;
            services::set_mdns(name, None)?;
            control(&["disable", "--now", &socket])?;
            remove_api_socket(name)?;
            write_atomic(&app.join(".blocked"), b"", 0o600)?;
            stop_units(&state.units).with_reason(Reason::OperationServiceFailed)?;
            if let Some(action) = &manifest.uninstall {
                run_hook(name, &release, &app.join("generated/.env"), "uninstall", action)?;
            }
            for unit in &state.units {
                control(&["disable", unit])?;
            }
            for (path, hash) in &state.resources {
                check_file(Path::new(path), Some(hash))?;
                fs::remove_file(path)?;
            }
            control(&["daemon-reload"])?;
        }
        if let Some(uid) = state.account_uid {
            remove_account(name, uid)?;
        }
        fs::remove_dir_all(app)?;
        Ok(())
    })();
    if let Err(error) = result {
        state.finish(Some((Reason::from_error(&error), &error.to_string())))?;
        state.save(directory)?;
        return Err(error);
    }
    fs::remove_dir_all(directory)?;
    Ok(())
}
