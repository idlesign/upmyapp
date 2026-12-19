use std::fs::OpenOptions;
use std::io::{self, BufRead, BufReader, Write};
use std::os::fd::AsFd;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, ExitCode};

use anyhow::{Result, bail, ensure};
use nix::sys::stat::{Mode, umask};
use nix::unistd::Uid;

use upmyapp::deploy::{self, Approval, Restore, ServiceAction};
use upmyapp::{Reason, api, configure, maintenance, network::Overrides, services, source::Target};

struct Terminal;

impl Approval for Terminal {
    fn confirm_settings(&mut self, description: &str) -> Result<()> {
        let mut tty = OpenOptions::new().read(true).write(true).open("/dev/tty")
            .map_err(|_| anyhow::anyhow!("Settings require confirmation in a terminal"))?;
        write!(tty, "{description}Confirm [y/N] ")?;
        tty.flush()?;
        let mut reply = String::new();
        BufReader::new(tty).read_line(&mut reply)?;
        ensure!(matches!(reply.trim(), "y" | "yes"), Reason::OperationCancelled.error("Cancelled"));
        Ok(())
    }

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
    let usage = include_str!("templates/usage.txt").trim_end();
    let arguments = std::env::args_os().skip(1)
        .map(|value| value.into_string().map_err(|_| anyhow::anyhow!("Expected UTF-8 arguments")))
        .collect::<Result<Vec<_>>>()?;
    let parts: Vec<_> = arguments.iter().map(String::as_str).collect();
    let mut installation = None;
    let mut restore = Restore::default();
    let mut settings = Vec::new();
    match parts.as_slice() {
        [] | ["--help" | "-h"] => {
            println!("UMA is a lightweight upstaller for self-hosted applications.\n\n{usage}");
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
        [action @ ("up" | "configure"), target, options @ ..] => {
            let install = if *action == "configure" {
                upmyapp::manifest::validate_name(target)?;
                false
            } else {
                installation = Some(target.parse::<Target>()?);
                !matches!(installation, Some(Target::Registered(_)))
            };
            for pair in options.chunks(2) {
                let [option, path] = pair else { bail!("Missing path or value for {}", pair[0]) };
                if *option == "--set" {
                    settings.push(*path);
                    continue;
                }
                if *option == "--with" {
                    let Some(Target::GitHub(github)) = &mut installation else {
                        bail!("--with requires a gh: installation");
                    };
                    github.add_dependency(path)?;
                    continue;
                }
                ensure!(install, "Restore options require a new installation");
                let slot = match *option {
                    "--restore" => &mut restore.directory,
                    "--restore-state" => &mut restore.state,
                    "--restore-env" => &mut restore.env,
                    "--restore-generated" => &mut restore.generated,
                    _ => bail!("{usage}"),
                };
                ensure!(slot.is_none(), "Duplicate option: {option}");
                let path = Path::new(path);
                ensure!(path.is_absolute(), "{option} requires an absolute path");
                *slot = Some(path);
            }
            ensure!(restore.directory.is_none() || (restore.state.is_none() && restore.env.is_none() && restore.generated.is_none()),
                "--restore cannot be combined with other restore options");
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
        ["_renew"] if Uid::effective().is_root() => {
            maintenance::verify_installation()?;
            return configure::renew();
        }
        ["_verify-mdns", host, address] => return services::verify_mdns(host, address.parse()?),
        ["_serve", name] if Uid::effective().is_root() => {
            maintenance::verify_installation()?;
            let socket = io::stdin().as_fd().try_clone_to_owned()?;
            return api::serve(name, socket.into());
        }
        _ => bail!("{usage}"),
    }
    let overrides = Overrides::parse(&settings)?;
    if !Uid::effective().is_root() {
        let error = Command::new("/usr/bin/sudo").args(["--", "/usr/local/bin/uma"]).args(&arguments).exec();
        return Err(error.into());
    }
    maintenance::verify_installation()?;
    match parts.as_slice() {
        ["up", ..] => deploy::up(installation.ok_or_else(|| anyhow::anyhow!("Missing target"))?,
            restore, overrides, &mut Terminal)?,
        ["configure", name, ..] => configure::configure(name, overrides, &mut Terminal)?,
        ["stop", name] => deploy::manage_services(name, ServiceAction::Stop)?,
        ["start", name] => deploy::manage_services(name, ServiceAction::Start)?,
        ["restart", name] => deploy::manage_services(name, ServiceAction::Restart)?,
        ["down", name] => deploy::down(name, &mut Terminal)?,
        ["self-update"] => {
            let version = maintenance::update()?;
            println!("UMA: {} -> {version}", upmyapp::VERSION);
            return Ok(());
        }
        ["self-remove"] => maintenance::remove(&mut Terminal)?,
        _ => bail!("{usage}"),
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
