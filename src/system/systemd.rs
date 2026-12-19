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
    if !output.status.success() {
        let mut message = format!("systemctl {} failed", arguments.join(" "));
        if let ["start" | "stop" | "restart", unit] = arguments
            && let Ok(status) = unit_status(unit, false)
            && let Some(detail) = status.msg {
            message.push_str(&format!(": {detail}"));
        }
        return Err(Reason::OperationServiceFailed.error(message));
    }
    Ok(())
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct UnitState {
    pub active: bool,
    pub enabled: bool,
}

#[derive(Serialize)]
pub(crate) struct UnitStatus {
    state: String,
    enabled: bool,
    error: Option<String>,
    msg: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    logs: Option<Vec<String>>,
}

fn exit_message(step: &str, code: &str, status: u32) -> Option<String> {
    match code {
        "1" | "exited" if status != 0 => Some(format!("{step} exited with status {status}")),
        "2" | "3" | "killed" | "dumped" => Some(format!("{step} terminated by signal {status}")),
        _ => None,
    }
}

fn failure_message(fields: &BTreeMap<&str, &str>, result: &str) -> String {
    // A failed post-start command can cause systemd to terminate a healthy main process.
    // Only read the exit fields, never expose command lines or their arguments.
    if let Some(post) = fields.get("ExecStartPost")
        && let Some((_, exit)) = post.rsplit_once(" ; code=")
        && let Some((code, status)) = exit.split_once(" ; status=")
        && let Ok(status) = status.split(['/', ' ']).next().unwrap_or_default().parse()
        && let Some(message) = exit_message("ExecStartPost", code, status) {
        return message;
    }
    if let Some(code) = fields.get("ExecMainCode")
        && let Some(status) = fields.get("ExecMainStatus").and_then(|value| value.parse().ok())
        && let Some(message) = exit_message("Main process", code, status) {
        return message;
    }
    format!("systemd reported {result}")
}

/// Never fall back to another invocation or the whole journal if the ID is unavailable.
fn journal_messages(name: &str, invocation: &str) -> Vec<String> {
    if invocation.len() != 32 || !invocation.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Vec::new();
    }
    let output = command("/usr/bin/journalctl")
        .args(["--no-pager", "--quiet", "-n", "5", "-o", "json", "--output-fields=MESSAGE"])
        .arg(format!("_SYSTEMD_UNIT={name}"))
        .arg(format!("_SYSTEMD_INVOCATION_ID={invocation}")).output();
    let Some(output) = output.ok().filter(|output| output.status.success()) else {
        return Vec::new();
    };
    output.stdout.split(|byte| *byte == b'\n').filter_map(|line| {
        let record: serde_json::Value = serde_json::from_slice(line).ok()?;
        let message = record.get("MESSAGE")?.as_str()?;
        let lower = message.to_ascii_lowercase();
        if ["password", "passwd", "secret", "token", "authorization", "cookie", "private key", "key=", "://"]
            .iter().any(|marker| lower.contains(marker)) {
            return None;
        }
        Some(message.chars().filter(|letter| !letter.is_control()).take(256).collect())
    }).collect()
}

/// Diagnostics also report transient states that are unsafe to checkpoint.
pub(crate) fn unit_status(name: &str, include_logs: bool) -> Result<UnitStatus> {
    let result = command("/usr/bin/systemctl")
        .args(["show", "-p", "ActiveState,UnitFileState,LoadState,Result,ExecMainCode,ExecMainStatus,ExecStartPost,InvocationID",
            "--", name]).output()?;
    ensure!(result.status.success(), "Cannot inspect {name}");
    let description = std::str::from_utf8(&result.stdout)?;
    let fields: BTreeMap<_, _> = description.lines().filter_map(|line| line.split_once('=')).collect();
    ensure!(fields.get("LoadState") == Some(&"loaded"), "Unit {name} is unavailable");
    let state = fields.get("ActiveState").context("Missing unit state")?;
    let enabled = matches!(fields.get("UnitFileState"), Some(&"enabled" | &"enabled-runtime"));
    let failed = *state == "failed";
    let error = fields.get("Result").filter(|value| failed && !matches!(**value, "" | "success"));
    let msg = error.map(|result| failure_message(&fields, result));
    let logs = (failed && include_logs).then(|| {
        journal_messages(name, fields.get("InvocationID").copied().unwrap_or_default())
    });
    Ok(UnitStatus { state: state.to_string(), enabled, error: error.map(|value| value.to_string()), msg, logs })
}

pub(crate) fn inspect(name: &str) -> Result<UnitState> {
    let UnitStatus { state, enabled, .. } = unit_status(name, false)?;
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
