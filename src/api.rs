use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use nix::sys::socket::{getsockopt, sockopt::PeerCredentials};
use serde::{Deserialize, Deserializer, de::MapAccess, de::Visitor};
use serde_json::{Value, json};

use crate::deploy::{Approval, Deployment, account};
use crate::files::{APPS, secure_directory};
use crate::manifest::{Local, validate_name};
use crate::reason::{Reason, WithReason};
use crate::source::pypi::latest;
use crate::state::{Origin, State};
use crate::system::inspect;

#[derive(Debug, PartialEq)]
pub enum Request {
    Diag,
    Check,
    Update,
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
    #[serde(default, deserialize_with = "read_boolean")]
    check_only: Option<bool>,
}

fn read_boolean<'de, D: serde::Deserializer<'de>>(input: D) -> Result<Option<bool>, D::Error> {
    bool::deserialize(input).map(Some)
}

impl Request {
    /// A misspelled or null flag must not turn a check into an installation.
    pub fn parse(line: &[u8]) -> Result<Self> {
        let mut parser = serde_json::Deserializer::from_slice(line);
        let request: Envelope = read_object(&mut parser).context("Invalid request")?;
        parser.end().context("Unexpected data after request")?;
        match (request.action.as_str(), request.params.check_only) {
            ("diag", None) => Ok(Self::Diag),
            ("update", Some(true)) => Ok(Self::Check),
            ("update", None | Some(false)) => Ok(Self::Update),
            _ => bail!("Unknown operation or unexpected parameters"),
        }
    }
}

fn describe(name: &str) -> Result<Value> {
    validate_name(name)?;
    let directory = Path::new(APPS).join(name);
    secure_directory(&directory)?;
    let mut state = State::load(&directory)?;
    // A power loss leaves a running record but releases the kernel lock. Diagnostics
    // should expose the interruption without starting or stopping anything.
    if state.operations.first().is_some_and(|item| item.status == "running")
        && let Ok(_guard) = crate::files::lock(name, false) {
        state = State::load(&directory)?;
        if state.operations.first().is_some_and(|item| item.status == "running") {
            state.finish(Some((Reason::OperationInterrupted, "Interrupted operation; run uma up to reconcile")))?;
        }
    }
    let running = state.operations.first().is_some_and(|item| item.status == "running");
    let mut units = serde_json::Map::new();
    for unit in &state.units {
        let description = match inspect(unit) {
            Ok(status) => json!(status),
            Err(_) => json!({"status":"unavailable"}),
        };
        units.insert(unit.clone(), description);
    }
    let policy = Local::load(&directory).and_then(|local| {
        let changed = state.version.is_some() && !running &&
            state.proposed_source(&directory, &local)? != state.source;
        Ok((local.update, changed))
    });
    let policy_error = policy.is_err();
    let (enabled, changed) = policy.unwrap_or_default();
    let index = state.source.index();
    Ok(json!({
        "name": name, "version": state.version, "updated_at": state.updated_at,
        "distribution": state.distribution,
        "source": if index.is_some() { "pypi" } else { "local" }, "source_url": index,
        "units": units, "operations": state.operations,
        "recovery_required": state.recovery_required && !running,
        "policy_error": policy_error, "source_change_pending": changed,
        "capabilities": {
            "update": enabled && !changed && index.is_some() && !state.recovery_required && !running
        }
    }))
}

/// Administrative diagnostics. An API peer never has access to the full inventory.
pub fn diagnose(name: Option<&str>) -> Result<Value> {
    if let Some(name) = name {
        return describe(name);
    }
    let mut applications = serde_json::Map::new();
    if Path::new(APPS).try_exists()? {
        secure_directory(Path::new(APPS))?;
        for entry in fs::read_dir(APPS)? {
            let item = entry?;
            if crate::files::is_config_only(&item.path()).unwrap_or(false) {
                continue;
            }
            let name = item.file_name().into_string().map_err(|_| anyhow::anyhow!("Invalid registry entry"))?;
            let description = describe(&name).unwrap_or_else(|error| {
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

fn dispatch(name: &str, stream: &UnixStream) -> Result<(Value, Option<Deployment>)> {
    validate_name(name)?;
    let peer = getsockopt(stream, PeerCredentials)?;
    let (uid, _) = account(name)?;
    ensure!(peer.uid() == uid.as_raw() || peer.uid() == 0, Reason::RequestDenied.error("Access denied"));
    let directory = Path::new(APPS).join(name);
    ensure!(State::load(&directory)?.account_uid == Some(uid.as_raw()),
        Reason::RequestDenied.error("Service account changed"));
    let request = read_request(stream).with_reason(Reason::RequestInvalid)?;
    if request == Request::Diag {
        return Ok((describe(name)?, None));
    }

    // Opening a deployment can reconcile an interrupted operation. Check permission first.
    load_update_policy(&directory)?;
    let mut deployment = Deployment::open(name)?;
    let local = load_update_policy(&directory)?;
    ensure!(deployment.state.proposed_source(&directory, &local)? == deployment.state.source,
        Reason::UpdateApprovalRequired.error("Source change requires administrator approval"));
    let index = deployment.state.source.index()
        .ok_or_else(|| Reason::SourceNotConfigured.error("Local installation requires a wheel"))?;
    if request == Request::Check {
        let installed = deployment.state.version.as_ref().context("Incomplete installation")?;
        ensure!(!deployment.state.recovery_required, Reason::OperationRecoveryRequired.error("Manual recovery required"));
        let candidate = latest(index, &deployment.state.distribution)?;
        return Ok((json!({"available":candidate > *installed, "version":candidate}), None));
    }
    let id = deployment.begin_update(Origin::Api)?;
    Ok((json!({"accepted":true,"id":id}), Some(deployment)))
}

fn load_update_policy(directory: &Path) -> Result<Local> {
    let local = Local::load(directory)?;
    ensure!(local.update, Reason::UpdateDisabled.error("Updates disabled by administrator"));
    Ok(local)
}

/// One socket-activated process per connection. A lost reply never cancels an accepted update.
pub fn serve(name: &str, stream: UnixStream) -> Result<()> {
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    let (reply, work) = match dispatch(name, &stream) {
        Ok(result) => result,
        Err(error) => return send(&stream, &json!({"error":Reason::from_error(&error), "msg":error.to_string()})),
    };
    let delivery = send(&stream, &reply);
    drop(stream);
    if let Some(mut deployment) = work {
        deployment.update(&mut NoApproval)?;
    }
    delivery
}
