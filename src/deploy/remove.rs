//! Remove an application and the resources it owns.
use std::fs;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::Path;

use anyhow::{Result, ensure};

use super::{Approval, Deployment};
use super::resources::check_file;
use crate::manifest::Manifest;
use crate::network::mdns;
use crate::reason::{Reason, WithReason};
use crate::state::{Origin, Stage};
use crate::system::accounts::{account, remove_account};
use crate::system::files::{remove_file, write_atomic};
use crate::system::systemd::{control, run_hook, stop_units};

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
            mdns::set_mdns(name, None)?;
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
