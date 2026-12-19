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
                let content = format!(include_str!("system/templates/component.service"),
                    app = app, component = name, service_type = service_type,
                    executable = executable, parameters = parameters);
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
        let socket = format!(include_str!("system/templates/api.socket"), app = app);
        let service = format!(include_str!("system/templates/api@.service"), app = app, binary = BINARY);
        layout.files.insert(format!("{SYSTEMD}/uma-{app}.socket"), socket.into_bytes());
        layout.files.insert(format!("{SYSTEMD}/uma-{app}@.service"), service.into_bytes());
        Ok(layout)
    }

    fn add_unit(&mut self, app: &str, name: String, mut content: String) -> Result<()> {
        ensure!(!self.units.contains(&name), "Duplicate unit");
        ensure!(!content.contains('\0') && !content.trim_end().ends_with('\\'), "Invalid unit contents");
        content.push('\n');
        content.push_str(&format!(include_str!("system/templates/condition.conf"), app = app));
        if name.ends_with(".service") {
            content.push_str(&format!(include_str!("system/templates/environment.conf"), app = app));
        }
        self.files.insert(format!("{SYSTEMD}/{name}"), content.into_bytes());
        self.units.push(name);
        Ok(())
    }

    pub fn hashes(&self) -> BTreeMap<String, String> {
        self.files.iter().map(|(path, content)| (path.clone(), digest(content))).collect()
    }
}
