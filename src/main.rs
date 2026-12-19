use std::io::{self, Write};
use std::os::fd::AsFd;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, ExitCode};

use anyhow::{Result, bail, ensure};
use nix::sys::stat::{Mode, umask};
use nix::unistd::Uid;

use upmyapp::deploy::{self, Approval, Restore, ServiceAction};
use upmyapp::{Reason, api, maintenance, source::Target};

const HELP: &str = "Usage:
  uma up <pypi:distribution[==version] | pypi:https://host/simple/distribution[==version] | file.whl>
         [--restore /directory | --restore-state /directory --restore-env /file --restore-generated /directory]
         (new installations only; individual restore options can be used separately)
  uma up <application>
  uma stop <application>
  uma start <application>
  uma restart <application>
  uma down <application>
  uma diag [application]
  uma validate <uma.yml | file.whl>
  uma self-update
  uma self-remove";

struct Terminal;

impl Approval for Terminal {
    fn confirm(&mut self, description: &str) -> Result<()> {
        eprint!("{description} [y/N] ");
        io::stderr().flush()?;
        let mut reply = String::new();
        io::stdin().read_line(&mut reply)?;
        ensure!(matches!(reply.trim(), "y" | "yes"), Reason::OperationCancelled.error("Cancelled"));
        Ok(())
    }
}

fn run() -> Result<()> {
    let arguments = std::env::args_os().skip(1)
        .map(|value| value.into_string().map_err(|_| anyhow::anyhow!("Expected UTF-8 arguments")))
        .collect::<Result<Vec<_>>>()?;
    let parts: Vec<_> = arguments.iter().map(String::as_str).collect();
    let mut restore = Restore::default();
    match parts.as_slice() {
        [] | ["--help" | "-h"] => {
            println!("UMA is a lightweight upstaller for self-hosted applications.\n\n{HELP}");
            return Ok(());
        }
        ["--version"] => {
            println!("uma {}", upmyapp::VERSION);
            return Ok(());
        }
        ["validate", path] => {
            upmyapp::source::validate(Path::new(path))?;
            println!("Validation passed.");
            return Ok(());
        }
        ["up", target, options @ ..] => {
            let target = target.parse::<Target>()?;
            ensure!(options.is_empty() || !matches!(target, Target::Registered(_)),
                "Restore options require a new installation");
            for pair in options.chunks(2) {
                let [option, path] = pair else { bail!("Missing path for {}", pair[0]) };
                let slot = match *option {
                    "--restore" => {
                        ensure!(options.len() == 2, "--restore cannot be combined with other restore options");
                        &mut restore.directory
                    }
                    "--restore-state" => &mut restore.state,
                    "--restore-env" => &mut restore.env,
                    "--restore-generated" => &mut restore.generated,
                    _ => bail!("{HELP}"),
                };
                ensure!(slot.is_none(), "Duplicate option: {option}");
                let path = Path::new(path);
                ensure!(path.is_absolute(), "{option} requires an absolute path");
                *slot = Some(path);
            }
        }
        ["diag"] | ["diag", _] => {
            if let Some(name) = parts.get(1) {
                upmyapp::manifest::validate_name(name)?;
            }
            if Uid::effective().is_root() || !Path::new("/opt/uma/apps").try_exists()? {
                let response = api::diagnose(parts.get(1).copied())?;
                println!("{}", serde_json::to_string_pretty(&response)?);
                return Ok(());
            }
        }
        ["stop" | "start" | "restart" | "down", name] => upmyapp::manifest::validate_name(name)?,
        ["self-update" | "self-remove"] => (),
        ["_serve", name] if Uid::effective().is_root() => {
            maintenance::verify_installation()?;
            let socket = io::stdin().as_fd().try_clone_to_owned()?;
            return api::serve(name, socket.into());
        }
        _ => bail!("{HELP}"),
    }
    if !Uid::effective().is_root() {
        let error = Command::new("/usr/bin/sudo").args(["--", "/usr/local/bin/uma"]).args(&arguments).exec();
        return Err(error.into());
    }
    maintenance::verify_installation()?;
    match parts.as_slice() {
        ["up", target, ..] => deploy::up(target.parse()?, restore, &mut Terminal)?,
        ["stop", name] => deploy::manage_services(name, ServiceAction::Stop)?,
        ["start", name] => deploy::manage_services(name, ServiceAction::Start)?,
        ["restart", name] => deploy::manage_services(name, ServiceAction::Restart)?,
        ["down", name] => deploy::down(name, &mut Terminal)?,
        ["self-update"] => maintenance::update()?,
        ["self-remove"] => maintenance::remove(&mut Terminal)?,
        _ => bail!("{HELP}"),
    }
    println!("Operation completed.");
    Ok(())
}

fn main() -> ExitCode {
    umask(Mode::from_bits_truncate(0o022));
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("uma: {error:#}");
            ExitCode::FAILURE
        }
    }
}
