use std::collections::BTreeMap;
use std::fs::{self, File, Permissions};
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use anyhow::{Result, ensure};
use nix::unistd::{Gid, chown};

use crate::files::create_directory;
use crate::manifest::{Generator, Manifest, render};
use crate::network::Network;
use crate::restore::Backup;
use crate::tls::NETWORK_TLS;
use crate::state::write_atomic;

pub fn variables(app: &str) -> BTreeMap<String, String> {
    let base = format!("/opt/{app}");
    BTreeMap::from([
        ("app".into(), app.into()),
        ("user".into(), app.into()),
        ("group".into(), app.into()),
        ("bin_dir".into(), format!("{base}/bin")),
        ("generated_dir".into(), format!("{base}/generated")),
        ("state_dir".into(), format!("{base}/state")),
        ("run_dir".into(), format!("/run/{app}")),
        ("app_dir".into(), base),
    ])
}

pub(crate) fn grant_read(path: &Path, group: Gid, mode: u32) -> Result<()> {
    chown(path, None, Some(group))?;
    fs::set_permissions(path, Permissions::from_mode(mode))?;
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
pub(crate) fn prepare_env(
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

pub(crate) fn write_env(path: &Path, template: &str, group: Gid) -> Result<()> {
    write_atomic(path, template.as_bytes(), 0o600)?;
    grant_read(path, group, 0o640)
}
