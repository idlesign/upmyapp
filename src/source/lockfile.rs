//! Convert a frozen uv project into hashed requirements for the approved index.
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use pep440_rs::Version;

use super::normalize_distribution;
use crate::system::command;

/// Do not allow a lock to inject options, URLs or local paths into the installer.
fn is_registry_pin(line: &str) -> bool {
    let Some((name, requirement)) = line.split_once("==") else { return false };
    let (version, marker) = requirement.split_once(" ; ").unwrap_or((requirement, ""));
    normalize_distribution(name).is_ok() && version.parse::<Version>().is_ok()
        && marker.bytes().all(|byte| byte.is_ascii_alphanumeric() || b" _-.+'\"<>=!()".contains(&byte))
}

pub(super) fn export<'a>(
    uv: &Path, directory: &Path, data: &[u8], distribution: &str, overrides: impl Iterator<Item = &'a String>,
) -> Result<String> {
    fs::write(directory.join("uv.lock"), data)?;
    let mut process = command(uv.to_str().context("Invalid uv path")?);
    process.current_dir(directory).env("HOME", directory)
        .args(["--no-config", "--offline", "--no-cache", "export", "--frozen", "--no-dev",
            "--no-emit-project", "--package", distribution, "--no-header", "--no-annotate",
            "--format", "requirements.txt"]);
    for package in overrides {
        process.args(["--no-emit-package", package]);
    }
    let output = process.output()?;
    ensure!(output.status.success(), "Cannot export uv.lock for {distribution}");
    let requirements = String::from_utf8(output.stdout)?;
    let mut needs_hash = false;
    for line in requirements.lines() {
        let content = line.strip_suffix(" \\");
        let value = content.unwrap_or(line);
        if needs_hash {
            ensure!(value.strip_prefix("    --hash=sha256:").is_some_and(|hash|
                hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit())),
                "Expected SHA-256 hashes in uv.lock");
        } else {
            ensure!(content.is_some() && is_registry_pin(value),
                "Expected pinned registry dependencies with hashes in uv.lock");
        }
        needs_hash = content.is_some();
    }
    ensure!(!needs_hash, "Missing hash in uv.lock");
    Ok(requirements)
}
