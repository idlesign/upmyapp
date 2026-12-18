use std::collections::{BTreeMap, BTreeSet};
use std::io::IsTerminal;
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use crate::files::{BINARY, digest};
use crate::manifest::{Action, Manifest, render};
use crate::Reason;
use crate::resources::variables;

const SYSTEMD: &str = "/etc/systemd/system";

pub(crate) fn command(executable: &str) -> Command {
    let mut process = Command::new(executable);
    process.env_clear().env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .env("LANG", "C.UTF-8").current_dir("/").stdin(Stdio::null());
    process
}

#[derive(Default)]
pub struct Layout {
    pub files: BTreeMap<String, Vec<u8>>,
    pub units: Vec<String>,
}

fn quote(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\"")
        .replace('%', "%%").replace('$', "$$"))
}

fn is_safe_path(path: &str) -> bool {
    path.split('/').all(|segment| segment.starts_with(|letter: char| letter.is_ascii_alphanumeric())
        && segment.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte)))
}

impl Layout {
    /// Resolve only supported resource categories and fixed destinations.
    pub fn build(manifest: &Manifest, resources: &BTreeMap<String, Vec<u8>>) -> Result<Self> {
        let app = &manifest.name;
        let mut layout = Self::default();
        let mut values = variables(app);
        let mut used = BTreeSet::new();
        for (name, component) in &manifest.components {
            values.insert("component".into(), name.clone());
            if let Some(action) = &component.cmd {
                let arguments = action.expand(name, "cmd")?;
                let executable = &arguments[0];
                let parameters = arguments[1..].iter().map(|value| quote(value)).collect::<Vec<_>>().join(" ");
                let base = if name == app { name.clone() } else { format!("{app}-{name}") };
                let service_type = if component.exec { "exec" } else { "notify" };
                let content = format!("[Unit]\nDescription=UMA: {app} ({name})\nAfter=network.target\n\
                    [Service]\nType={service_type}\nUser={app}\nGroup={app}\nWorkingDirectory=/opt/{app}\n\
                    ExecStart=/opt/{app}/bin/{executable} {parameters}\nRestart=on-failure\nRestartSec=5\n\
                    NoNewPrivileges=yes\nPrivateTmp=yes\nProtectHome=yes\nProtectSystem=strict\n\
                    ReadWritePaths=/opt/{app}/state\nUMask=0077\n[Install]\nWantedBy=multi-user.target\n");
                layout.add_unit(app, format!("{base}.service"), content)?;
            } else {
                let base = component.service.as_ref().unwrap_or(name);
                for suffix in ["service", "timer", "path", "socket"] {
                    let unit = format!("{base}.{suffix}");
                    let key = format!("services/{unit}");
                    if let Some(template) = resources.get(&key) {
                        used.insert(key);
                        layout.add_unit(app, unit, render(std::str::from_utf8(template)?, &values)?)?;
                    } else {
                        ensure!(suffix != "service", "Missing {key}");
                    }
                }
            }
        }

        for (path, content) in resources {
            if used.contains(path) || matches!(path.as_str(), "env.template" | "uma.yml") {
                continue;
            }
            ensure!(is_safe_path(path), "Unsafe system resource path");
            let (category, relative) = path.split_once('/').context("Unknown UMA resource")?;
            let directory = match category {
                "autostart" if !relative.contains('/') && relative.ends_with(".desktop") => "/etc/xdg/autostart",
                "logrotate" if !relative.contains('/') => "/etc/logrotate.d",
                "icons" => "/usr/share/icons",
                _ => bail!("Unsupported or unclaimed system resource: {path}"),
            };
            layout.files.insert(format!("{directory}/{relative}"), content.clone());
        }
        layout.files.insert(format!("{SYSTEMD}/uma-{app}.socket"), format!(
            "[Socket]\nListenStream=/run/uma/{app}.sock\nSocketUser=root\nSocketGroup={app}\n\
            SocketMode=0660\nAccept=yes\nMaxConnections=16\n[Install]\nWantedBy=sockets.target\n").into_bytes());
        layout.files.insert(format!("{SYSTEMD}/uma-{app}@.service"), format!(
            "[Service]\nExecStart={BINARY} _serve {app}\nStandardInput=socket\n\
            StandardOutput=journal\nStandardError=journal\nPrivateTmp=yes\nProtectHome=yes\n").into_bytes());
        Ok(layout)
    }

    fn add_unit(&mut self, app: &str, name: String, mut content: String) -> Result<()> {
        ensure!(!self.units.contains(&name), "Duplicate unit");
        ensure!(!content.contains('\0') && !content.trim_end().ends_with('\\'), "Invalid unit contents");
        content.push_str(&format!("\n[Unit]\nConditionPathExists=!/opt/{app}/.blocked\n"));
        if name.ends_with(".service") {
            content.push_str(&format!("[Service]\nEnvironmentFile=-/opt/{app}/generated/.env\n\
                EnvironmentFile=-/opt/{app}/.env.local\nEnvironment=UMA_SOCKET=/run/uma/{app}.sock\n"));
        }
        self.files.insert(format!("{SYSTEMD}/{name}"), content.into_bytes());
        self.units.push(name);
        Ok(())
    }

    pub fn hashes(&self) -> BTreeMap<String, String> {
        self.files.iter().map(|(path, content)| (path.clone(), digest(content))).collect()
    }
}

pub(crate) fn control(arguments: &[&str]) -> Result<()> {
    let output = command("/usr/bin/systemctl").args(arguments).output()?;
    ensure!(output.status.success(), Reason::OperationServiceFailed.error(format!("systemctl {} failed", arguments.join(" "))));
    Ok(())
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct UnitState {
    pub active: bool,
    pub enabled: bool,
}

/// Diagnostics also report transient states that are unsafe to checkpoint.
pub(crate) fn unit_status(name: &str) -> Result<(String, bool)> {
    let result = command("/usr/bin/systemctl")
        .args(["show", "-p", "ActiveState,UnitFileState,LoadState", name]).output()?;
    ensure!(result.status.success(), "Cannot inspect {name}");
    let description = std::str::from_utf8(&result.stdout)?;
    let fields: BTreeMap<_, _> = description.lines().filter_map(|line| line.split_once('=')).collect();
    ensure!(fields.get("LoadState") == Some(&"loaded"), "Unit {name} is unavailable");
    let state = fields.get("ActiveState").context("Missing unit state")?;
    let enabled = matches!(fields.get("UnitFileState"), Some(&"enabled" | &"enabled-runtime"));
    Ok((state.to_string(), enabled))
}

pub(crate) fn inspect(name: &str) -> Result<UnitState> {
    let (state, enabled) = unit_status(name)?;
    ensure!(matches!(state.as_str(), "active" | "inactive" | "failed"), "Unit {name} is changing state");
    Ok(UnitState { active: state == "active", enabled })
}

pub(crate) fn stop_units(units: &[String]) -> Result<()> {
    let mut ordered = units.to_vec();
    ordered.sort_by_key(|name| name.ends_with(".service"));
    for name in ordered {
        control(&["stop", &name])?;
        ensure!(!inspect(&name)?.active, "Unit {name} did not stop");
        if name.ends_with(".service") {
            let result = command("/usr/bin/systemctl").args(["show", "-p", "Result", "--value", &name]).output()?;
            ensure!(result.status.success() && result.stdout == b"success\n", "Unclean shutdown of {name}");
        }
    }
    Ok(())
}

pub(crate) fn enable_units(units: &[String], previous: &BTreeMap<String, UnitState>) -> Result<()> {
    for name in units {
        if previous.get(name).is_none_or(|state| state.enabled) {
            control(&["enable", name])?;
        }
    }
    Ok(())
}

pub(crate) fn start_units(units: &[String], previous: &BTreeMap<String, UnitState>) -> Result<()> {
    for name in units {
        let is_activated = name.strip_suffix(".service").is_some_and(|base| {
            ["path", "socket", "timer"].iter().any(|suffix| units.contains(&format!("{base}.{suffix}")))
        });
        if previous.get(name).map_or(!is_activated, |state| state.active) {
            control(&["start", name])?;
            ensure!(inspect(name)?.active, "Unit {name} did not start");
        }
    }
    Ok(())
}

/// Use systemd's EnvironmentFile parser for both the services and the hooks.
pub(crate) fn run_hook(
    app: &str, release: &Path, env: &Path, name: &str, action: &Action,
) -> Result<()> {
    let arguments = action.expand(app, name)?;
    let mut process = command("/usr/bin/systemd-run");
    process.args(["--wait", "--collect", "--quiet", "--expand-environment=no", "--service-type=exec"])
        .arg(format!("--uid={app}")).arg(format!("--gid={app}"))
        .arg(format!("--working-directory=/opt/{app}"))
        .arg(format!("--property=EnvironmentFile={}", env.display()))
        .arg(format!("--property=EnvironmentFile=-/opt/{app}/.env.local"))
        .args(["-p", "NoNewPrivileges=yes", "-p", "ProtectSystem=strict", "-p", "PrivateTmp=yes",
            "-p", "ProtectHome=yes", "-p", "UMask=0077"])
        .arg(format!("--property=ReadWritePaths=/opt/{app}/state"));
    if name == "bootstrap" && std::io::stdin().is_terminal() {
        process.arg("--pty").stdin(Stdio::inherit());
    } else {
        process.args(["-p", "StandardOutput=null", "-p", "StandardError=null"])
            .stdout(Stdio::null()).stderr(Stdio::null());
    }
    let status = process.arg("--").arg(release.join("bin").join(&arguments[0]))
        .args(&arguments[1..]).status()?;
    ensure!(status.success(), Reason::OperationHookFailed.error(format!("Action {name} failed ({status})")));
    Ok(())
}
