//! Inspect and control systemd units and run application hooks.
use std::collections::BTreeMap;
use std::io::IsTerminal;
use std::path::Path;
use std::process::Stdio;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use super::command;
use crate::Reason;
use crate::manifest::Action;

pub(crate) const SYSTEMD: &str = "/etc/systemd/system";

pub(crate) fn check_unit_available(name: &str) -> Result<()> {
    // systemd needs an instance name to check a template unit.
    let probe = name.replace("@.service", "@probe.service");
    let output = command("/usr/bin/systemctl").args(["show", "-p", "LoadState", "--value", &probe]).output()?;
    ensure!(output.stdout == b"not-found\n", "Unit name unavailable: {name}");
    Ok(())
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
