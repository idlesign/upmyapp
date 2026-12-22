use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use semver::Version;
use serde::{Deserialize, Serialize};
use serde_yaml_ng::Value;

use crate::network::{Defaults, Settings, allowed_host};
use crate::reason::{Reason, WithReason};
use crate::source::Sources;
use crate::system::files::protected_file;

pub(crate) const SECRET_LENGTH: std::ops::RangeInclusive<usize> = 32..=4096;

#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Local {
    pub update: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sources: Option<Sources>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub network: Option<Settings>,
}

impl Default for Local {
    fn default() -> Self {
        Self { update: true, sources: None, network: None }
    }
}

impl Local {
    /// Use the same administrator settings for CLI installs and socket requests.
    pub(crate) fn load(directory: &Path) -> Result<Self> {
        let path = directory.join("local.yml");
        if !protected_file(&path, 0o022).with_reason(Reason::UpdateInvalidPolicy)? {
            return Ok(Self::default());
        }
        serde_yaml_ng::from_slice(&fs::read(path)?).map_err(|_| Reason::UpdateInvalidPolicy.error("Invalid local.yml"))
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uma_required: Option<String>,
    pub sources: Option<Sources>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub network: Option<Defaults>,
    pub components: BTreeMap<String, Component>,
    pub bootstrap: Option<Action>,
    pub uninstall: Option<Action>,
    #[serde(default)]
    pub update: Update,
    #[serde(default)]
    pub generate: BTreeMap<String, Generator>,
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Update {
    pub check: Option<Action>,
    pub before: Option<Action>,
    pub after: Option<Action>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Component {
    pub cmd: Option<Action>,
    #[serde(default)]
    pub exec: bool,
    pub service: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(untagged)]
pub enum Action {
    Named(bool),
    Argument(String),
    Full(Vec<String>),
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
pub enum Generator {
    Secret { length: Option<usize> },
    Certificate { hosts: Hosts },
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(untagged)]
pub enum Hosts {
    Explicit(Vec<String>),
    Auto(String),
}

/// Limit names shared between account, filesystem and systemd namespaces.
pub fn validate_name(name: &str) -> Result<()> {
    ensure!(
        (1..=31).contains(&name.len())
            && name.starts_with(|letter: char| letter.is_ascii_lowercase())
            && name.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"-_".contains(&byte))
            && !matches!(name, "root" | "uma")
            && !name.starts_with("uma-"),
        "Invalid or reserved name"
    );
    Ok(())
}

impl Action {
    /// Expand a command without invoking a shell or splitting arguments.
    pub fn expand(&self, owner: &str, action: &str) -> Result<Vec<String>> {
        let arguments = match self {
            Self::Named(true) if matches!(action, "before" | "after") => {
                vec![owner.to_owned(), format!("update-{action}")]
            }
            Self::Named(true) if action != "cmd" => vec![owner.to_owned(), action.to_owned()],
            Self::Named(_) => bail!("Expected true for a lifecycle action"),
            Self::Argument(argument) => vec![owner.to_owned(), argument.clone()],
            Self::Full(arguments) => arguments.clone(),
        };
        ensure!(arguments.first().is_some_and(|program| {
            program.starts_with(|letter: char| letter.is_ascii_alphanumeric())
                && program.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
        }), "Invalid executable name");
        ensure!(arguments.iter().all(|value| !value.chars().any(char::is_control)), "Invalid command argument");
        Ok(arguments)
    }
}

impl Manifest {
    /// Validate the complete manifest before changing system state.
    pub fn parse(data: &[u8]) -> Result<Self> {
        let manifest = Self::parse_installed(data)?;
        for generator in manifest.generate.values() {
            if let Generator::Certificate { hosts: Hosts::Explicit(names) } = generator {
                ensure!(names.iter().all(|host| allowed_host(&manifest.name, host)), "Invalid certificate hosts");
            }
        }
        Ok(manifest)
    }

    // Reading a previous manifest for removal or upgrade does not authorize certificate issuance.
    pub(crate) fn parse_installed(data: &[u8]) -> Result<Self> {
        let document: Value = serde_yaml_ng::from_slice(data)
            .map_err(|_| anyhow::anyhow!("Invalid uma.yml"))?;
        ensure!(document.is_mapping(), "Expected a mapping in uma.yml");
        // Check the minimum before rejecting fields introduced by a newer UMA.
        if let Some(value) = document.get("uma_required") {
            let required = value.as_str().and_then(|text| Version::parse(text).ok())
                .context("Invalid uma_required: expected a version such as 0.1.0")?;
            let installed = Version::parse(env!("CARGO_PKG_VERSION"))?;
            if installed.cmp_precedence(&required).is_lt() {
                let name = document.get("name").and_then(Value::as_str)
                    .filter(|name| validate_name(name).is_ok()).unwrap_or("This package");
                return Err(Reason::UmaVersionMismatch.error(format!(
                    "{name} requires UMA {required} or later. Installed: {installed}. Run `uma self-update` and try again."
                )));
            }
        }
        let manifest: Self = serde_yaml_ng::from_value(document)
            .map_err(|_| anyhow::anyhow!("Invalid uma.yml"))?;
        validate_name(&manifest.name)?;
        ensure!(!manifest.components.is_empty(), "Missing application components");
        for (name, component) in &manifest.components {
            validate_name(name)?;
            ensure!(!component.exec || component.cmd.is_some(), "exec: true requires cmd");
            if let Some(command) = &component.cmd {
                ensure!(component.service.is_none(), "Choose either cmd or service");
                command.expand(name, "cmd")?;
            } else if let Some(service) = &component.service {
                validate_name(service)?;
            }
        }
        for (name, command) in [
            ("bootstrap", &manifest.bootstrap), ("uninstall", &manifest.uninstall),
            ("check", &manifest.update.check), ("before", &manifest.update.before),
            ("after", &manifest.update.after),
        ] {
            if let Some(command) = command {
                command.expand(&manifest.name, name)?;
            }
        }
        if let Some(network) = &manifest.network {
            ensure!(!manifest.generate.contains_key("network"), "Reserved resource name: network");
            ensure!(network.bind.is_loopback() && network.port != 0, "Invalid network defaults: use loopback and a nonzero port");
        }
        for (name, generator) in &manifest.generate {
            validate_name(name)?;
            ensure!(!matches!(name.as_str(), "app" | "component" | "user" | "group") && !name.ends_with("_dir"),
                "Reserved resource name");
            match generator {
                Generator::Secret { length } => {
                    ensure!(SECRET_LENGTH.contains(&length.unwrap_or(64)), "Invalid secret length");
                }
                Generator::Certificate { hosts: Hosts::Auto(value) } => ensure!(value == "auto", "Invalid hosts"),
                Generator::Certificate { hosts: Hosts::Explicit(values) } => {
                    ensure!(!values.is_empty() && values.iter().all(|host| is_valid_host(host)), "Invalid certificate hosts");
                }
            }
        }
        Ok(manifest)
    }
}

pub fn is_valid_host(host: &str) -> bool {
    host.parse::<std::net::IpAddr>().is_ok() || (host.len() <= 253 && host.split('.').all(|label| {
        (1..=63).contains(&label.len()) && !label.starts_with('-') && !label.ends_with('-')
            && label.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    }))
}

/// Render only known placeholders, without interpreting the replacement text.
pub fn render(mut input: &str, values: &BTreeMap<String, String>) -> Result<String> {
    let mut rendered = String::new();
    while let Some((literal, suffix)) = input.split_once("{{") {
        rendered.push_str(literal);
        let Some((key, rest)) = suffix.split_once("}}") else {
            bail!("Unclosed template variable");
        };
        let Some(value) = values.get(key.trim()) else {
            bail!("Unknown template variable");
        };
        rendered.push_str(value);
        input = rest;
    }
    rendered.push_str(input);
    Ok(rendered)
}
