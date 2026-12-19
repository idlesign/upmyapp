//! Prepare the application environment and install managed system files.
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use nix::unistd::Gid;

use super::Deployment;
use super::restore::Backup;
use crate::manifest::{Generator, Manifest, render};
use crate::network::Network;
use crate::network::tls::NETWORK_TLS;
use crate::system::{Layout, variables};
use crate::system::files::{create_directory, digest, grant_read, lock, secure_directory, write_atomic};
use crate::system::systemd::control;

pub(super) fn check_file(path: &Path, expected: Option<&String>) -> Result<()> {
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

fn create_secret(length: usize) -> Result<Vec<u8>> {
    let mut random = vec![0; length];
    File::open("/dev/urandom")?.read_exact(&mut random)?;
    let alphabet = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-_";
    for byte in &mut random {
        *byte = alphabet[usize::from(*byte & 63)];
    }
    Ok(random)
}

/// Prepare protected resources once. Never expose secret values to unit templates.
pub(super) fn prepare_env(
    manifest: &Manifest, template: &[u8], app: &Path, group: Gid, backup: &Backup, network: Option<&Network>,
) -> Result<String> {
    let directory = app.join("generated");
    create_directory(&directory, 0o750)?;
    grant_read(&directory, group, 0o750)?;
    let mut values = variables(&manifest.name);
    for (name, resource) in &manifest.generate {
        let path = directory.join(name);
        match resource {
            Generator::Secret { length } => {
                if !path.try_exists()? {
                    let secret = match backup.read_secret(name)? {
                        Some(secret) => secret,
                        None => create_secret(length.unwrap_or(64))?,
                    };
                    write_atomic(&path, &secret, 0o600)?;
                }
                ensure!(path.is_file(), "Expected an existing secret");
                grant_read(&path, group, 0o640)?;
                values.insert(name.clone(), fs::read_to_string(&path)?);
                values.insert(format!("{name}.path"), path.display().to_string());
            }
            Generator::Certificate { .. } => {
                for suffix in ["cert", "key"] {
                    let file = path.join(format!("{suffix}.pem"));
                    values.insert(format!("{name}.{suffix}"), file.display().to_string());
                }
            }
        }
    }
    if let Some(network) = network {
        values.insert("network.bind".into(), network.bind.to_string());
        values.insert("network.port".into(), network.port.to_string());
        values.insert("network.hosts".into(), network.hosts.join(","));
        values.insert("network.https".into(), network.https.to_string());
        for suffix in ["cert", "key"] {
            let path = directory.join(NETWORK_TLS).join(format!("{suffix}.pem"));
            values.insert(format!("network.{suffix}"), if network.https { path.display().to_string() } else { String::new() });
        }
    }
    let template = std::str::from_utf8(template)?;
    render(template, &values)
}

pub(super) fn write_env(path: &Path, template: &str, group: Gid) -> Result<()> {
    write_atomic(path, template.as_bytes(), 0o600)?;
    grant_read(path, group, 0o640)
}

impl Deployment {
    pub(super) fn install_files(&self, layout: &Layout) -> Result<()> {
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
}
