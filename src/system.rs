//! Host commands and the layout of application-owned system files.
pub(crate) mod accounts;
pub(crate) mod files;
pub(crate) mod platform;
pub mod services;
pub(crate) mod systemd;

use std::collections::{BTreeMap, BTreeSet};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail, ensure};

use crate::manifest::{Manifest, render};
use files::{BINARY, digest};
use systemd::SYSTEMD;

pub use systemd::UnitState;

pub(crate) fn command(executable: &str) -> Command {
    let mut process = Command::new(executable);
    process.env_clear().env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .env("LANG", "C.UTF-8").current_dir("/").stdin(Stdio::null());
    process
}

pub(crate) fn variables(app: &str) -> BTreeMap<String, String> {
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
