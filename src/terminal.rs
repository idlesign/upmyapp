//! Interactive prompts, transient progress and the final CLI report.
use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::{self, BufRead, BufReader, IsTerminal, Write};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use anyhow::{Result, ensure};

use upmyapp::Reason;
use upmyapp::deploy::{Approval, Change, Progress, UpResult};
use upmyapp::state::Stage;

#[derive(Default)]
pub struct Terminal {
    spinner: Option<(Sender<String>, JoinHandle<()>)>,
}

impl Terminal {
    fn stop_spinner(&mut self) {
        if let Some((sender, worker)) = self.spinner.take() {
            drop(sender);
            let _ = worker.join();
        }
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        self.stop_spinner();
    }
}

impl Approval for Terminal {
    fn progress(&mut self, event: Progress<'_>) {
        let message = describe_progress(event);
        if io::stderr().is_terminal() && std::env::var("TERM").as_deref() != Ok("dumb") {
            if self.spinner.is_none() {
                let (sender, receiver) = mpsc::channel();
                if let Ok(worker) = thread::Builder::new().spawn(move || animate(receiver)) {
                    self.spinner = Some((sender, worker));
                }
            }
            if let Some((sender, _)) = &self.spinner {
                let _ = sender.send(message);
                return;
            }
        }
        eprintln!("{message}");
    }

    fn confirm_settings(&mut self, description: &str) -> Result<()> {
        self.stop_spinner();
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
        self.stop_spinner();
        eprint!("{description} [y/N] ");
        io::stderr().flush()?;
        let mut reply = String::new();
        io::stdin().read_line(&mut reply)?;
        if !io::stdin().is_terminal() || !io::stderr().is_terminal() {
            eprintln!();
        }
        ensure!(matches!(reply.trim(), "y" | "yes"), Reason::OperationCancelled.error("Cancelled"));
        Ok(())
    }
}

fn animate(receiver: mpsc::Receiver<String>) {
    let Ok(mut message) = receiver.recv() else { return };
    for frame in ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'].into_iter().cycle() {
        if write!(io::stderr(), "\r\x1b[2K{frame} {message}").is_err() {
            return;
        }
        match receiver.recv_timeout(Duration::from_millis(90)) {
            Ok(next) => message = next,
            Err(RecvTimeoutError::Timeout) => (),
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    let _ = write!(io::stderr(), "\r\x1b[2K");
}

fn describe_progress(event: Progress<'_>) -> String {
    match event {
        Progress::Checking(version) => return format!("Checking for updates (installed: {version})..."),
        Progress::Downloading(version) => return format!("Downloading version {version}..."),
        Progress::Building => "Building from GitHub...",
        Progress::Configuring => "Checking settings...",
        Progress::Stage(stage) => match stage {
            Stage::SrcCheck => "Checking package index...",
            Stage::PkgDownload => "Downloading package...",
            Stage::PkgValidate => "Validating package...",
            Stage::EnvPrepare => "Preparing environment...",
            Stage::PkgInstall => "Installing packages...",
            Stage::HookCheck => "Running update checks...",
            Stage::SvcStop => "Stopping services...",
            Stage::HookBootstrap => "Initializing application...",
            Stage::HookBefore => "Running pre-update hook...",
            Stage::VerSwap => "Switching release...",
            Stage::HookAfter => "Running post-update hook...",
            Stage::SvcStart => "Starting services...",
            Stage::PkgRemove => "Removing package...",
        },
    }.to_owned()
}

fn describe_revisions(revisions: &BTreeMap<String, String>) -> String {
    if revisions.is_empty() {
        return String::new();
    }
    let labels = revisions.iter().map(|(repo, sha)| {
        let short = sha.get(..8).unwrap_or(sha);
        format!("{repo}@{short}")
    }).collect::<Vec<_>>();
    format!(" [{}]", labels.join(", "))
}

/// Describe the committed release, including changes to GitHub dependencies.
pub fn describe_result(result: &UpResult) -> String {
    let name = &result.name;
    let release = format!("{}{}", result.version, describe_revisions(&result.revisions));
    match &result.change {
        Change::Installed => format!("✓ Installed {name} {release}"),
        Change::Updated { previous, previous_revisions } => {
            let old = describe_revisions(previous_revisions);
            format!("✓ Updated {name}: {previous}{old} → {release}")
        }
        Change::Configured => format!("✓ Configuration updated for {name} ({release})"),
        Change::Unchanged => format!("✓ {name} is already up to date ({release})"),
    }
}
