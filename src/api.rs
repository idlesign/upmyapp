use std::collections::BTreeSet;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use nix::sys::socket::{getsockopt, sockopt::PeerCredentials};
use pep440_rs::Version;
use serde::{Deserialize, Deserializer, de::MapAccess, de::Visitor};
use serde_json::{Value, json};

use crate::deploy::{Approval, Deployment};
use crate::manifest::{Local, validate_name};
use crate::reason::{Reason, WithReason};
use crate::state::{Origin, State};
use crate::system::accounts::account;
use crate::system::files::{APPS, is_config_only, lock, secure_directory};
use crate::system::systemd::unit_status;

#[derive(Debug, PartialEq)]
pub enum Request {
    Diag,
    Update { check_only: bool, version: Option<Version> },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    action: String,
    #[serde(default, deserialize_with = "read_object")]
    params: Parameters,
}

// Struct deserialization also accepts positional arrays. Protocol messages must be objects.
fn read_object<'de, D, T>(input: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct Object<T>(std::marker::PhantomData<T>);
    impl<'de, T: Deserialize<'de>> Visitor<'de> for Object<T> {
        type Value = T;

        fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
            formatter.write_str("a JSON object")
        }

        fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<T, M::Error> {
            T::deserialize(serde::de::value::MapAccessDeserializer::new(map))
        }
    }
    input.deserialize_map(Object(std::marker::PhantomData))
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Parameters {
    #[serde(default, deserialize_with = "read_present")]
    check_only: Option<bool>,
    #[serde(default, deserialize_with = "read_present")]
    version: Option<Version>,
}

// Missing fields have defaults, but an explicit null must be rejected.
fn read_present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(input: D) -> Result<Option<T>, D::Error> {
    T::deserialize(input).map(Some)
}

impl Request {
    /// A misspelled or null flag must not turn a check into an installation.
    pub fn parse(line: &[u8]) -> Result<Self> {
        let mut parser = serde_json::Deserializer::from_slice(line);
        let request: Envelope = read_object(&mut parser).context("Invalid request")?;
        parser.end().context("Unexpected data after request")?;
        let Parameters { check_only, version } = request.params;
        match request.action.as_str() {
            "diag" if check_only.is_none() && version.is_none() => Ok(Self::Diag),
            "update" => Ok(Self::Update { check_only: check_only.unwrap_or(false), version }),
            _ => bail!("Unknown operation or unexpected parameters"),
        }
    }
}

fn describe(name: &str, include_logs: bool) -> Result<Value> {
    validate_name(name)?;
    let directory = Path::new(APPS).join(name);
    secure_directory(&directory)?;
    let mut state = State::load(&directory)?;
    // A power loss leaves a running record but releases the kernel lock. Diagnostics
    // should expose the interruption without starting or stopping anything.
    if state.operations.first().is_some_and(|item| item.status == "running")
        && let Ok(_guard) = lock(name, false) {
        state = State::load(&directory)?;
        if state.operations.first().is_some_and(|item| item.status == "running") {
            state.finish(Some((Reason::OperationInterrupted, "Interrupted operation; run uma up to reconcile")))?;
        }
    }
    let running = state.operations.first().is_some_and(|item| item.status == "running");
    let mut names: BTreeSet<_> = state.units.iter().cloned().collect();
    if let Some(checkpoint) = &state.checkpoint {
        names.extend(checkpoint.incoming_units().map(str::to_owned));
    }
    if directory.join("mdns.env").is_file() {
        names.insert(format!("uma-mdns@{name}.service"));
    }
    let mut units = serde_json::Map::new();
    for unit in names {
        let description = match unit_status(&unit, include_logs) {
            Ok(status) => json!(status),
            Err(_) => json!({"state": "unavailable", "enabled": null, "error": null, "msg": null}),
        };
        units.insert(unit, description);
    }
    let mut restrictions = Vec::new();
    match Local::load(&directory) {
        Err(_) => restrictions.push(Reason::UpdateInvalidPolicy),
        Ok(local) => {
            if !local.update {
                restrictions.push(Reason::UpdateDisabled);
            }
            if state.version.is_some() && !running {
                match state.proposed_source(&directory, &local) {
                    Ok(source) if source != state.source => restrictions.push(Reason::UpdateApprovalRequired),
                    Err(_) => restrictions.push(Reason::UpdateInvalidPolicy),
                    _ => (),
                }
            }
        }
    }
    let index = state.source.index();
    if index.is_none() {
        restrictions.push(Reason::SourceNotConfigured);
    }
    if running {
        restrictions.push(Reason::OperationInProgress);
    } else if state.recovery_required {
        restrictions.push(Reason::OperationRecoveryRequired);
    }
    let mut description = json!({
        "name": name, "version_installed": state.version, "updated_at": state.updated_at,
        "distribution": state.distribution,
        "source_type": if index.is_some() { "pypi" } else { "local" }, "source_url": index,
        "units": units, "operations": state.operations,
        "restrictions": {"update": restrictions}
    });
    if !state.revisions.is_empty() {
        description["revisions"] = json!(state.revisions);
    }
    Ok(description)
}

/// Administrative diagnostics. An API peer never has access to the full inventory.
pub fn diagnose(name: Option<&str>) -> Result<Value> {
    if let Some(name) = name {
        return describe(name, true);
    }
    let mut applications = serde_json::Map::new();
    if Path::new(APPS).try_exists()? {
        secure_directory(Path::new(APPS))?;
        for entry in fs::read_dir(APPS)? {
            let item = entry?;
            if is_config_only(&item.path()).unwrap_or(false) {
                continue;
            }
            let name = item.file_name().into_string().map_err(|_| anyhow::anyhow!("Invalid registry entry"))?;
            let description = describe(&name, true).unwrap_or_else(|error| {
                json!({"error":Reason::from_error(&error), "msg":"Invalid installation"})
            });
            applications.insert(name, description);
        }
    }
    Ok(json!({"uma":crate::VERSION, "apps":applications}))
}

struct NoApproval;

impl Approval for NoApproval {
    fn confirm(&mut self, _: &str) -> Result<()> {
        Err(Reason::UpdateApprovalRequired.error("Administrative approval required; run uma up from the terminal"))
    }
}

fn read_request(stream: &UnixStream) -> Result<Request> {
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut line = Vec::new();
    BufReader::new(stream.take(4097)).read_until(b'\n', &mut line)?;
    ensure!(line.len() <= 4096 && line.ends_with(b"\n"), "Expected one JSON line");
    Request::parse(&line)
}

fn send(mut stream: &UnixStream, response: &Value) -> Result<()> {
    serde_json::to_writer(&mut stream, response)?;
    stream.write_all(b"\n")?;
    stream.shutdown(Shutdown::Write)?;
    Ok(())
}

enum Work {
    Check(Deployment, Option<Version>),
    Update(Deployment, Option<Version>),
}

fn dispatch(name: &str, stream: &UnixStream) -> Result<(Value, Option<Work>)> {
    validate_name(name)?;
    let peer = getsockopt(stream, PeerCredentials)?;
    let (uid, _) = account(name)?;
    ensure!(peer.uid() == uid.as_raw() || peer.uid() == 0, Reason::RequestDenied.error("Access denied"));
    let directory = Path::new(APPS).join(name);
    ensure!(State::load(&directory)?.account_uid == Some(uid.as_raw()),
        Reason::RequestDenied.error("Service account changed"));
    let request = read_request(stream).with_reason(Reason::RequestInvalid)?;
    let Request::Update { check_only, version } = request else {
        return Ok((describe(name, false)?, None));
    };

    // Opening a deployment can reconcile an interrupted operation. Check permission first.
    load_update_policy(&directory)?;
    let mut deployment = Deployment::open(name)?;
    let local = load_update_policy(&directory)?;
    ensure!(deployment.state.proposed_source(&directory, &local)? == deployment.state.source,
        Reason::UpdateApprovalRequired.error("Source change requires administrator approval"));
    deployment.state.source.index()
        .ok_or_else(|| Reason::SourceNotConfigured.error("Local installation requires a wheel"))?;
    let (id, work) = if check_only {
        (deployment.begin_check()?, Work::Check(deployment, version))
    } else {
        (deployment.begin_update(Origin::Api)?, Work::Update(deployment, version))
    };
    Ok((json!({"id": id, "error": null, "msg": null}), Some(work)))
}

fn load_update_policy(directory: &Path) -> Result<Local> {
    let local = Local::load(directory)?;
    ensure!(local.update, Reason::UpdateDisabled.error("Updates disabled by administrator"));
    Ok(local)
}

/// One socket-activated process per connection. A lost reply never cancels accepted work.
pub fn serve(name: &str, stream: UnixStream) -> Result<()> {
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    let (reply, work) = match dispatch(name, &stream) {
        Ok(result) => result,
        Err(error) => return send(&stream, &json!({"id": null, "error": Reason::from_error(&error), "msg": error.to_string()})),
    };
    let delivery = send(&stream, &reply);
    drop(stream);
    match work {
        Some(Work::Check(mut deployment, version)) => deployment.check_update(version.as_ref())?,
        Some(Work::Update(mut deployment, version)) => {
            deployment.update(version, Default::default(), &mut NoApproval)?;
        }
        None => (),
    }
    delivery
}
