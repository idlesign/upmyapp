use std::fs::{self, File, OpenOptions, Permissions};
use std::io::Write;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Component, Path};

use anyhow::{Context, Result, ensure};
use nix::unistd::{Gid, Uid, chown};
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;

pub(crate) fn digest(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

pub(crate) fn protected_file(path: &Path, forbidden: u32) -> Result<bool> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    ensure!(metadata.is_file() && metadata.uid() == 0 && metadata.mode() & forbidden == 0,
        "Unsafe owner or permissions: {}", path.display());
    Ok(true)
}

pub const ROOT: &str = "/opt/uma";
pub const APPS: &str = "/opt/uma/apps";
pub const BINARY: &str = "/usr/local/bin/uma";

/// A preconfigured application is not a registered installation yet.
pub(crate) fn is_config_only(directory: &Path) -> Result<bool> {
    secure_directory(directory)?;
    let mut entries = fs::read_dir(directory)?;
    Ok(entries.next().transpose()?.is_some_and(|entry| entry.file_name() == "local.yml")
        && entries.next().transpose()?.is_none())
}

/// Reject symlinked or replaceable ancestors of files managed as root.
pub fn secure_directory(path: &Path) -> Result<()> {
    ensure!(path.is_absolute(), "Expected absolute path");
    let mut current = std::path::PathBuf::new();
    for part in path.components() {
        ensure!(matches!(part, Component::RootDir | Component::Normal(_)), "Unsafe directory path");
        current.push(part);
        let stat = fs::symlink_metadata(&current)?;
        ensure!(stat.is_dir() && stat.uid() == Uid::effective().as_raw() && stat.mode() & 0o022 == 0,
            "Unprotected directory: {}", current.display());
    }
    Ok(())
}

pub fn create_directory(path: &Path, mode: u32) -> Result<()> {
    if !path.try_exists()? {
        let parent = path.parent().context("Invalid directory")?;
        if !parent.try_exists()? {
            create_directory(parent, 0o755)?;
        }
        secure_directory(parent)?;
        match fs::create_dir(path) {
            Ok(()) => fs::set_permissions(path, Permissions::from_mode(mode))?,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => (),
            Err(error) => return Err(error.into()),
        }
    }
    secure_directory(path)
}

pub fn lock(name: &str, shared: bool) -> Result<File> {
    let locks = Path::new("/run/uma/locks");
    create_directory(locks, 0o700)?;
    let handle = OpenOptions::new().create(true).truncate(false).write(true).open(locks.join(name))?;
    if shared {
        handle.try_lock_shared().context("UMA maintenance in progress")?;
    } else if name == ".resources" {
        // Different apps may reach the short system file switch concurrently.
        handle.lock()?;
    } else {
        handle.try_lock().context("Another operation is in progress")?;
    }
    Ok(handle)
}

pub fn remove_file(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

pub fn switch_release(app: &Path, release: &str) -> Result<()> {
    let temporary = app.join(".current-new");
    remove_file(&temporary)?;
    symlink(format!("releases/{release}"), &temporary)?;
    fs::rename(temporary, app.join("current"))?;
    File::open(app)?.sync_all()?;
    Ok(())
}

pub(crate) fn grant_read(path: &Path, group: Gid, mode: u32) -> Result<()> {
    chown(path, None, Some(group))?;
    fs::set_permissions(path, Permissions::from_mode(mode))?;
    Ok(())
}

/// Persist the file before publishing its name and then persist the directory.
pub fn write_atomic(path: &Path, data: &[u8], mode: u32) -> Result<()> {
    write_atomic_checked(path, data, mode, |_| Ok(()))
}

/// Check the staged file before replacing the current one.
pub(crate) fn write_atomic_checked<T>(
    path: &Path, data: &[u8], mode: u32, check: impl FnOnce(&Path) -> Result<T>,
) -> Result<T> {
    let directory = path.parent().context("Invalid file path")?;
    let mut temporary = NamedTempFile::new_in(directory)?;
    temporary.write_all(data)?;
    temporary.as_file().set_permissions(Permissions::from_mode(mode))?;
    temporary.as_file().sync_all()?;
    // Close the writable descriptor so the check can execute a staged binary.
    let temporary = temporary.into_temp_path();
    let result = check(&temporary)?;
    temporary.persist(path)?;
    File::open(directory)?.sync_all()?;
    Ok(result)
}
