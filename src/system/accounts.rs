//! Manage the dedicated Unix account for each application.
use std::path::Path;

use anyhow::{Context, Result, ensure};
use nix::unistd::{Gid, Group, Uid, User};

use super::command;

pub(crate) fn is_account_available(name: &str) -> Result<bool> {
    Ok(User::from_name(name)?.is_none() && Group::from_name(name)?.is_none())
}

pub(crate) fn account(name: &str) -> Result<(Uid, Gid)> {
    let user = User::from_name(name)?.context("Missing service account")?;
    let group = Group::from_name(name)?.context("Missing service group")?;
    ensure!(!user.uid.is_root() && user.gid == group.gid && group.gid.as_raw() > 0, "Invalid service account");
    Ok((user.uid, user.gid))
}

pub(crate) fn create_account(app: &Path, name: &str) -> Result<(Uid, Gid)> {
    ensure!(is_account_available(name)?, "Service account or group already exists");
    let status = command("/usr/sbin/useradd")
        .args(["--system", "--user-group", "--no-create-home", "--shell", "/usr/sbin/nologin", "--home-dir"])
        .arg(app.join("state")).arg(name).output()?;
    ensure!(status.status.success(), "Cannot create service account");
    account(name)
}

pub(crate) fn remove_account(name: &str, expected: u32) -> Result<()> {
    ensure!(account(name)?.0.as_raw() == expected, "Refusing to delete a replaced account");
    let status = command("/usr/sbin/userdel").arg(name).output()?;
    ensure!(status.status.success(), "Cannot remove service account");
    Ok(())
}
