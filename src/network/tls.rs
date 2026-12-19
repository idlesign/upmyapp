//! Stage TLS changes separately from the active service and keep the old keys until commit.
use std::collections::BTreeMap;
use std::fs;
use std::net::IpAddr;
use std::path::Path;

use anyhow::{Result, ensure};
use nix::unistd::Gid;
use tempfile::{TempDir, tempdir_in};

use super::{Network, allowed_host, local_addresses};
use crate::manifest::{Generator, Hosts, Manifest};
use crate::system::command;
use crate::system::files::{ROOT, create_directory, grant_read, lock, secure_directory};
use crate::system::services::enable_renewal;

pub(crate) const NETWORK_TLS: &str = ".network";

fn openssl(directory: &Path, arguments: &[&str]) -> Result<()> {
    let result = command("/usr/bin/openssl").current_dir(directory).args(arguments).output()?;
    ensure!(result.status.success(), "Certificate generation failed");
    Ok(())
}

fn ensure_ca() -> Result<()> {
    let _guard = lock(".ca", false)?;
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

fn issue_certificate(directory: &Path, app: &str, names: &[String]) -> Result<()> {
    ensure_ca()?;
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

#[derive(Default)]
pub(crate) struct Certificates {
    changes: BTreeMap<String, Option<TempDir>>,
}

impl Certificates {
    pub(crate) fn prepare(app: &Path, group: Gid, manifest: &Manifest, network: Option<&Network>) -> Result<Self> {
        let directory = app.join("generated");
        let mut requested = BTreeMap::new();
        for (name, resource) in &manifest.generate {
            let Generator::Certificate { hosts } = resource else { continue };
            let names = match hosts {
                Hosts::Explicit(names) => names.clone(),
                Hosts::Auto(_) => {
                    let mut names = vec!["localhost".to_owned(), "127.0.0.1".to_owned(), "::1".to_owned()];
                    names.extend(local_addresses()?.iter().map(ToString::to_string));
                    names
                }
            };
            requested.insert(name.clone(), names);
        }
        let mut plan = Self::default();
        if !requested.is_empty() || network.is_some_and(|settings| settings.https) {
            enable_renewal()?;
        }
        if let Some(network) = network.filter(|settings| settings.https) {
            requested.insert(NETWORK_TLS.to_owned(), network.hosts.clone());
        } else if directory.join(NETWORK_TLS).try_exists()? {
            plan.changes.insert(NETWORK_TLS.to_owned(), None);
        }
        for (name, mut names) in requested {
            ensure!(names.iter().all(|host| allowed_host(&manifest.name, host)), "Invalid certificate hosts");
            names.sort();
            names.dedup();
            let hosts = names.join(",");
            let path = directory.join(&name);
            if path.try_exists()? {
                secure_directory(&path)?;
                if path.join("hosts").try_exists()? && fs::read_to_string(path.join("hosts"))? == hosts
                    && path.join("key.pem").is_file() && command("/usr/bin/openssl").current_dir(&path)
                        .args(["x509", "-in", "cert.pem", "-noout", "-checkend", "2592000"]).output()?.status.success() {
                    continue;
                }
            }
            let ips: Vec<_> = names.iter().filter_map(|host| host.parse::<IpAddr>().ok())
                .filter(|ip| !ip.is_loopback()).collect();
            if !ips.is_empty() {
                let addresses = local_addresses()?;
                ensure!(ips.iter().all(|ip| addresses.contains(ip)), "Only local addresses can be certified");
            }
            let staging = tempdir_in(&directory)?;
            issue_certificate(staging.path(), &manifest.name, &names)?;
            fs::write(staging.path().join("hosts"), hosts)?;
            for file in ["cert.pem", "key.pem"] {
                grant_read(&staging.path().join(file), group, 0o640)?;
            }
            grant_read(staging.path(), group, 0o750)?;
            plan.changes.insert(name, Some(staging));
        }
        Ok(plan)
    }

    pub(crate) fn changed(&self) -> bool {
        !self.changes.is_empty()
    }

    pub(crate) fn install(self, app: &Path) -> Result<()> {
        let directory = app.join("generated");
        let backup = directory.join(".tls-backup");
        for (name, staged) in self.changes {
            create_directory(&backup, 0o700)?;
            let path = directory.join(&name);
            let saved = backup.join(&name);
            if path.try_exists()? {
                fs::rename(&path, saved)?;
            } else {
                fs::write(saved, b"")?;
            }
            if let Some(staged) = staged {
                fs::rename(staged.path(), path)?;
            }
        }
        Ok(())
    }
}

pub(crate) fn rollback(app: &Path) -> Result<()> {
    let directory = app.join("generated");
    let backup = directory.join(".tls-backup");
    if backup.try_exists()? {
        for entry in fs::read_dir(backup)? {
            let entry = entry?;
            let path = directory.join(entry.file_name());
            if path.try_exists()? {
                fs::remove_dir_all(&path)?;
            }
            if entry.file_type()?.is_dir() {
                fs::rename(entry.path(), path)?;
            }
        }
    }
    Ok(())
}
