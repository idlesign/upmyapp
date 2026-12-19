//! Manage dedicated Unix accounts for applications and the shared mDNS publisher.
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use nix::unistd::{Gid, Group, Uid, User};

use super::command;
use super::files::{ROOT, protected_file, write_atomic};

const PUBLISHER: &str = "uma-mdns";

pub(crate) fn is_account_available(name: &str) -> Result<bool> {
    Ok(User::from_name(name)?.is_none() && Group::from_name(name)?.is_none())
}

pub(crate) fn account(name: &str) -> Result<(Uid, Gid)> {
    let user = User::from_name(name)?.context("Missing service account")?;
    let group = Group::from_name(name)?.context("Missing service group")?;
    ensure!(!user.uid.is_root() && user.gid == group.gid && group.gid.as_raw() > 0, "Invalid service account");
    Ok((user.uid, user.gid))
}

pub(crate) fn create_account(home: &Path, name: &str) -> Result<(Uid, Gid)> {
    ensure!(is_account_available(name)?, "Service account or group already exists");
    let status = command("/usr/sbin/useradd")
        .args(["--system", "--user-group", "--no-create-home", "--shell", "/usr/sbin/nologin", "--home-dir"])
        .arg(home).arg(name).output()?;
    ensure!(status.status.success(), "Cannot create service account");
    account(name)
}

pub(crate) fn remove_account(name: &str, expected: u32) -> Result<()> {
    ensure!(account(name)?.0.as_raw() == expected, "Refusing to delete a replaced account");
    let status = command("/usr/sbin/userdel").arg(name).output()?;
    ensure!(status.status.success(), "Cannot remove service account");
    Ok(())
}

fn publisher_uid() -> Result<Option<u32>> {
    let path = Path::new(ROOT).join("mdns.uid");
    if !protected_file(&path, 0o022)? {
        return Ok(None);
    }
    Ok(Some(fs::read_to_string(path)?.trim().parse()?))
}

/// Called under the shared resource lock. Never adopt an unrelated account.
pub(crate) fn ensure_publisher() -> Result<()> {
    if let Some(uid) = publisher_uid()? {
        ensure!(account(PUBLISHER)?.0.as_raw() == uid, "mDNS publisher account changed");
        return Ok(());
    }
    let (uid, _) = create_account(Path::new("/nonexistent"), PUBLISHER)
        .context("Cannot create the uma-mdns publisher account")?;
    if let Err(error) = write_atomic(&Path::new(ROOT).join("mdns.uid"), uid.to_string().as_bytes(), 0o600) {
        remove_account(PUBLISHER, uid.as_raw())?;
        return Err(error);
    }
    Ok(())
}

pub(crate) fn remove_publisher() -> Result<()> {
    if let Some(uid) = publisher_uid()? {
        remove_account(PUBLISHER, uid)?;
    }
    Ok(())
}
