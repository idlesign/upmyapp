use std::collections::BTreeMap;
use std::fs::{self, File, Permissions};
use std::io::Read;
use std::net::IpAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use anyhow::{Result, ensure};
use nix::unistd::{Gid, chown};
use tempfile::tempdir_in;

use crate::files::{ROOT, create_directory};
use crate::manifest::{Generator, Hosts, is_valid_host, render};
use crate::restore::Backup;
use crate::source::Wheel;
use crate::system::command;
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

fn openssl(directory: &Path, arguments: &[&str]) -> Result<()> {
    let result = command("/usr/bin/openssl").current_dir(directory).args(arguments).output()?;
    ensure!(result.status.success(), "Certificate generation failed");
    Ok(())
}

fn ensure_ca() -> Result<()> {
    let root = Path::new(ROOT);
    let pki = root.join("pki");
    if pki.try_exists()? {
        ensure!(pki.join("ca.key").is_file() && pki.join("ca.crt").is_file(), "Incomplete UMA CA");
        return Ok(());
    }

    let staging = tempdir_in(root)?;
    openssl(staging.path(), &[
        "req", "-new", "-x509", "-noenc", "-newkey", "ec",
        "-pkeyopt", "ec_paramgen_curve:prime256v1", "-sha256", "-days", "3650",
        "-subj", "/CN=UMA local CA", "-keyout", "ca.key", "-out", "ca.crt",
        "-addext", "basicConstraints=critical,CA:TRUE,pathlen:0",
        "-addext", "keyUsage=critical,keyCertSign,cRLSign",
    ])?;
    if let Err(error) = fs::rename(staging.path(), &pki) {
        if !pki.join("ca.crt").is_file() || !pki.join("ca.key").is_file() {
            return Err(error.into());
        }
    }
    Ok(())
}

fn issue_certificate(directory: &Path, app: &str, hosts: &Hosts) -> Result<()> {
    ensure_ca()?;
    let names = match hosts {
        Hosts::Explicit(names) => names.clone(),
        Hosts::Auto(_) => {
            let addresses = command("/usr/bin/hostname").arg("-I").output()?;
            ensure!(addresses.status.success(), "Address discovery failed");
            let mut names = vec!["localhost".to_owned(), "127.0.0.1".to_owned(), "::1".to_owned()];
            names.extend(std::str::from_utf8(&addresses.stdout)?.split_whitespace().map(str::to_owned));
            names
        }
    };
    ensure!(names.iter().all(|host| is_valid_host(host)), "Invalid hostname");
    let san = names.iter().map(|name| {
        if name.parse::<IpAddr>().is_ok() { format!("IP:{name}") } else { format!("DNS:{name}") }
    }).collect::<Vec<_>>().join(",");
    openssl(directory, &[
        "req", "-new", "-x509", "-noenc", "-newkey", "ec",
        "-pkeyopt", "ec_paramgen_curve:prime256v1", "-sha256", "-days", "365",
        "-CA", "/opt/uma/pki/ca.crt", "-CAkey", "/opt/uma/pki/ca.key",
        "-subj", &format!("/CN={app}"), "-keyout", "key.pem", "-out", "cert.pem",
        "-addext", "basicConstraints=critical,CA:FALSE", "-addext", "extendedKeyUsage=serverAuth",
        "-addext", &format!("subjectAltName={san}"),
    ])
}

fn grant_read(path: &Path, group: Gid, mode: u32) -> Result<()> {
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
pub(crate) fn prepare_env(wheel: &Wheel, app: &Path, group: Gid, backup: &Backup) -> Result<String> {
    let directory = app.join("generated");
    create_directory(&directory, 0o750)?;
    grant_read(&directory, group, 0o750)?;
    let mut values = variables(&wheel.manifest.name);
    for (name, resource) in &wheel.manifest.generate {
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
            Generator::Certificate { hosts } => {
                if !path.try_exists()? {
                    let staging = tempdir_in(&directory)?;
                    issue_certificate(staging.path(), &wheel.manifest.name, hosts)?;
                    fs::rename(staging.path(), &path)?;
                }
                grant_read(&path, group, 0o750)?;
                for suffix in ["cert", "key"] {
                    let file = path.join(format!("{suffix}.pem"));
                    grant_read(&file, group, 0o640)?;
                    values.insert(format!("{name}.{suffix}"), file.display().to_string());
                }
            }
        }
    }
    let template = std::str::from_utf8(wheel.resources.get("env.template").map_or(&[][..], Vec::as_slice))?;
    render(template, &values)
}

pub(crate) fn write_env(path: &Path, template: &str, group: Gid) -> Result<()> {
    write_atomic(path, template.as_bytes(), 0o600)?;
    grant_read(path, group, 0o640)
}
