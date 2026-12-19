//! Network policy shared by installation and offline configuration.
pub(crate) mod mdns;
pub(crate) mod tls;

use std::net::{IpAddr, Ipv4Addr};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_yaml_ng::{Mapping, Value};

use crate::manifest::{Hosts, Local, Manifest};
use crate::system::command;

/// Publisher defaults must never opt the administrator into network access.
#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Defaults {
    pub bind: IpAddr,
    pub port: u16,
    pub https: Https,
}

impl Default for Defaults {
    fn default() -> Self {
        Self { bind: IpAddr::V4(Ipv4Addr::LOCALHOST), port: 8000, https: Https::Auto }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub enum Https {
    #[serde(rename = "auto")]
    Auto,
    #[serde(untagged)]
    Enabled(bool),
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    #[serde(skip_serializing_if = "Option::is_none")]
    bind: Option<IpAddr>,
    #[serde(skip_serializing_if = "Option::is_none")]
    port: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hosts: Option<Hosts>,
    #[serde(skip_serializing_if = "Option::is_none")]
    https: Option<Https>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mdns: Option<bool>,
}

/// Only these administrator settings can be supplied on the command line.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Overrides {
    update: Option<bool>,
    network: Option<Settings>,
}

impl Overrides {
    /// Parse dotted leaf assignments without exposing the full Local schema.
    pub fn parse(arguments: &[&str]) -> Result<Self> {
        let mut document = Mapping::new();
        for argument in arguments {
            let (key, raw) = argument.split_once('=').context("Expected --set key=value")?;
            ensure!(key.len() <= 128 && key.split('.').all(|part| !part.is_empty() && part.bytes().all(|byte|
                byte.is_ascii_lowercase() || byte == b'_')), "Invalid setting name");
            let value: Value = serde_yaml_ng::from_str(raw).map_err(|_| anyhow::anyhow!("Invalid value for {key}"))?;
            ensure!(!matches!(value, Value::Null | Value::Mapping(_) | Value::Tagged(_)), "Expected a value for {key}");
            ensure!(key.contains('.') || !value.is_sequence(), "Invalid setting: {key}");
            let mut fields = &mut document;
            let mut leaf = key;
            while let Some((group, rest)) = leaf.split_once('.') {
                fields = fields.entry(Value::String(group.to_owned())).or_insert_with(|| Value::Mapping(Mapping::new()))
                    .as_mapping_mut().context("Conflicting settings")?;
                leaf = rest;
            }
            ensure!(fields.insert(Value::String(leaf.to_owned()), value).is_none(), "Duplicate setting: {key}");
        }
        let settings: Self = serde_yaml_ng::from_value(Value::Mapping(document)).map_err(|_| {
            let keys = arguments.iter().filter_map(|arg| arg.split_once('=').map(|(key, _)| key)).collect::<Vec<_>>();
            anyhow::anyhow!("Unknown, forbidden or invalid setting for UMA {}: {}", crate::VERSION, keys.join(", "))
        })?;
        if let Some(network) = &settings.network {
            ensure!(network.port != Some(0), "Invalid network port");
        }
        Ok(settings)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.update.is_none() && self.network.is_none()
    }

    pub(crate) fn apply(self, local: &mut Local) {
        if let Some(update) = self.update {
            local.update = update;
        }
        if let Some(settings) = self.network {
            let network = local.network.get_or_insert_default();
            network.bind = settings.bind.or(network.bind);
            network.port = settings.port.or(network.port);
            network.hosts = settings.hosts.or(network.hosts.take());
            network.https = settings.https.or(network.https);
            network.mdns = settings.mdns.or(network.mdns);
        }
    }
}

/// Approved, concrete addresses, never unresolved entries from local.yml.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Network {
    pub bind: IpAddr,
    pub port: u16,
    pub hosts: Vec<String>,
    pub https: bool,
    pub mdns: bool,
}

pub(crate) fn local_addresses() -> Result<Vec<IpAddr>> {
    let output = command("/usr/bin/hostname").arg("-I").output()?;
    ensure!(output.status.success(), "Address discovery failed");
    std::str::from_utf8(&output.stdout)?.split_whitespace().map(|value| Ok(value.parse()?)).collect()
}

pub(crate) fn app_host(name: &str) -> String {
    format!("{name}.local")
}

pub(crate) fn allowed_host(name: &str, host: &str) -> bool {
    host == "localhost" || (host == app_host(name) && !name.contains('_') && !name.ends_with('-'))
        || host.parse::<IpAddr>().is_ok_and(|ip| !ip.is_unspecified() && !ip.is_multicast() && ip.to_canonical() == ip)
}

impl Network {
    /// Resolve the administrator's choices against the package defaults.
    pub fn resolve(manifest: &Manifest, local: &Local) -> Result<Option<Self>> {
        let Some(defaults) = &manifest.network else {
            ensure!(local.network.is_none(), "This application does not declare network settings");
            return Ok(None);
        };
        let empty = Settings::default();
        let settings = local.network.as_ref().unwrap_or(&empty);
        let bind = settings.bind.unwrap_or(defaults.bind);
        let port = settings.port.unwrap_or(defaults.port);
        ensure!(port != 0, "Invalid network port");
        ensure!(allowed_host(&manifest.name, &bind.to_string())
            && (bind.is_loopback() || local_addresses()?.contains(&bind)), "Bind must be a local interface address");
        let https = match settings.https.unwrap_or(defaults.https) {
            Https::Auto => !bind.is_loopback(),
            Https::Enabled(value) => value,
        };
        ensure!(https || bind.is_loopback(), "Network access requires HTTPS");
        let mdns = settings.mdns.unwrap_or(false);
        let mut hosts = match &settings.hosts {
            Some(Hosts::Explicit(values)) => values.clone(),
            Some(Hosts::Auto(value)) if value != "auto" => bail!("Expected network.hosts=auto or a list of hosts"),
            _ if bind.is_loopback() => vec!["localhost".to_owned(), bind.to_string()],
            _ if mdns => vec![app_host(&manifest.name)],
            _ => vec![bind.to_string()],
        };
        ensure!(!hosts.is_empty() && hosts.iter().all(|host| {
            allowed_host(&manifest.name, host) && (host == &bind.to_string()
                || (bind.is_loopback() && host == "localhost") || host == &app_host(&manifest.name))
        }), "Use the bind IP, localhost on loopback or the application's .local name");
        hosts.sort();
        hosts.dedup();
        if mdns {
            ensure!(!bind.is_loopback() && hosts.contains(&app_host(&manifest.name)),
                "mDNS requires a network address and the application's .local name");
        }
        Ok(Some(Self { bind, port, hosts, https, mdns }))
    }
}
