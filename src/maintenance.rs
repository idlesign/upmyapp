use std::fs;
use std::os::unix::process::CommandExt;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use semver::Version;

use crate::deploy::Approval;
use crate::source::download;
use crate::system::command;
use crate::system::files::{APPS, BINARY, ROOT, digest, lock, secure_directory, write_atomic_checked};
use crate::system::platform::{ARCH, is_native_executable};
use crate::system::services::remove_shared_units;

/// Refuse system changes when launched from a development build or a replaced path.
pub fn verify_installation() -> Result<()> {
    secure_directory(Path::new("/usr/local/bin"))?;
    secure_directory(Path::new(ROOT))?;
    ensure!(fs::read_to_string("/opt/uma/.owner")? == "upmyapp\n"
        && fs::read_link(BINARY)? == Path::new("/opt/uma/uma")
        && fs::symlink_metadata("/opt/uma/uma")?.is_file()
        && fs::canonicalize("/proc/self/exe")? == Path::new("/opt/uma/uma"),
        "Use the installed UMA executable");
    Ok(())
}

fn read_version(binary: &Path) -> Result<Version> {
    // Run the candidate as the unprivileged Linux nobody user, not as the installer.
    let output = command(binary.to_str().context("Invalid UMA path")?)
        .uid(65534).gid(65534).arg("--version").output().context("Cannot run the new UMA executable")?;
    ensure!(output.status.success(), "Cannot check the new UMA version");
    let version = std::str::from_utf8(&output.stdout)?.trim_end().strip_prefix("uma ")
        .context("Invalid UMA version output")?;
    Version::parse(version).context("Invalid UMA version")
}

/// Replace the installed executable exclusively and return its verified version.
pub fn update() -> Result<Version> {
    let _guard = lock(".maintenance", false)?;
    let url = format!("https://github.com/idlesign/upmyapp/releases/latest/download/uma-linux-{ARCH}");
    let checksum = String::from_utf8(download(&format!("{url}.sha256"), 512)?)?;
    let executable = download(&url, 64 << 20)?;
    ensure!(checksum.split_whitespace().next() == Some(&digest(&executable)),
        "Invalid UMA release checksum");
    ensure!(is_native_executable(&executable), "Expected a Linux {ARCH} executable");
    write_atomic_checked(Path::new("/opt/uma/uma"), &executable, 0o755, read_version)
}

/// Remove the shared tools only after the last application has been removed.
pub fn remove(approval: &mut dyn Approval) -> Result<()> {
    let _guard = lock(".maintenance", false)?;
    ensure!(!Path::new(APPS).try_exists()? || fs::read_dir(APPS)?.next().is_none(),
        "Remove all registered applications first");
    approval.confirm("Delete UMA, its Python interpreters, uv and the local certificate authority?")?;
    remove_shared_units()?;
    fs::remove_dir_all(ROOT)?;
    fs::remove_file(BINARY)?;
    Ok(())
}
