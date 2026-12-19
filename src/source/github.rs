//! One-off source builds for the administrative CLI. GitHub is not an update index.
use std::io::{Cursor, Read, Seek, Write};
use std::process::Stdio;
use std::str::FromStr;

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use zip::ZipArchive;

use super::{Index, Source, Wheel, download, install_uv};
use crate::system::command;
use crate::system::files::lock;

#[derive(Debug, PartialEq)]
pub struct GitHub {
    project: Repository,
    dependencies: Vec<Repository>,
}

#[derive(Debug, PartialEq)]
struct Repository {
    name: String,
    reference: String,
}

#[derive(Deserialize)]
struct Commit {
    sha: String,
}

impl FromStr for Repository {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        let target = value.strip_prefix("gh:").context("Expected gh:owner/repository[@ref]")?;
        let (name, reference) = target.split_once('@').unwrap_or((target, "HEAD"));
        let (owner, repo) = name.split_once('/').context("Expected gh:owner/repository[@ref]")?;
        let valid = |part: &str| !part.is_empty() && !part.starts_with(['-', '.']) && !part.ends_with('.')
            && part.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte));
        ensure!(owner.len() <= 39 && valid(owner) && !owner.contains(['.', '_']) && !owner.ends_with('-')
            && repo.len() <= 100 && valid(repo), "Invalid GitHub repository");
        ensure!(reference.len() <= 255 && !reference.contains("..")
            && reference.split('/').all(valid), "Invalid GitHub reference");
        Ok(Self { name: name.to_ascii_lowercase(), reference: reference.to_owned() })
    }
}

impl GitHub {
    pub(super) fn parse(value: &str) -> Result<Self> {
        Ok(Self { project: value.parse()?, dependencies: Vec::new() })
    }

    /// Build a replacement for a dependency from a second repository.
    pub fn add_dependency(&mut self, value: &str) -> Result<()> {
        let dependency: Repository = value.parse()?;
        ensure!(dependency.name != self.project.name && !self.dependencies.iter().any(|repo| repo.name == dependency.name),
            "Duplicate GitHub repository");
        self.dependencies.push(dependency);
        Ok(())
    }

    pub(super) fn load(&self) -> Result<Wheel> {
        let _guard = lock(".maintenance", true)?;
        install_uv(&Index::default())?;
        let (sha, archive) = self.project.fetch()?;
        let lockfile = inspect(&archive)?;
        let (filename, bytes) = build(&archive).with_context(|| format!("Cannot build {}", self.project.name))?;
        let mut wheel = Wheel::parse(&filename, bytes, Source::Local)?;
        wheel.set_lock(lockfile)?;
        wheel.revisions.insert(self.project.name.clone(), sha);
        for dependency in &self.dependencies {
            let (sha, archive) = dependency.fetch()?;
            inspect(&archive)?;
            let (filename, bytes) = build(&archive).with_context(|| format!("Cannot build {}", dependency.name))?;
            wheel.add_dependency(filename, bytes)?;
            wheel.revisions.insert(dependency.name.clone(), sha);
        }
        Ok(wheel)
    }
}

impl Repository {
    fn fetch(&self) -> Result<(String, Vec<u8>)> {
        let reference = self.reference.replace('/', "%2F");
        let api = format!("https://api.github.com/repos/{}/commits/{reference}", self.name);
        let commit: Commit = serde_json::from_slice(&download(&api, 16 << 20)?)?;
        ensure!(commit.sha.len() == 40 && commit.sha.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "Invalid GitHub commit");
        if self.reference.len() == 40 && self.reference.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            ensure!(commit.sha.eq_ignore_ascii_case(&self.reference), "Unexpected GitHub commit");
        }
        let url = format!("https://codeload.github.com/{}/zip/{}", self.name, commit.sha);
        Ok((commit.sha, download(&url, 64 << 20)?))
    }
}

/// Read the original lock before running any build code. Only uv unpacks the archive.
fn inspect(bytes: &[u8]) -> Result<Option<Vec<u8>>> {
    let mut archive = ZipArchive::new(Cursor::new(bytes))?;
    let mut remaining = 256u64 << 20;
    let mut lockfile = None;
    let mut root = None;
    let mut paths = std::collections::BTreeSet::new();
    for index in 0..archive.len() {
        let entry = archive.by_index(index)?;
        let name = entry.name()?;
        let (prefix, path) = name.split_once('/').context("Expected a GitHub source archive")?;
        ensure!(entry.enclosed_name().is_some() && !entry.is_symlink() && !name.contains('\\')
            && !name.trim_end_matches('/').split('/').any(|part| matches!(part, "" | "." | ".."))
            && root.get_or_insert_with(|| prefix.to_owned()) == prefix && paths.insert(path.to_owned()),
            "Unsafe GitHub archive");
        remaining = remaining.checked_sub(entry.size()).context("GitHub archive too large")?;
        if path == "uv.lock" {
            let mut data = Vec::new();
            entry.take((8 << 20) + 1).read_to_end(&mut data)?;
            ensure!(data.len() <= 8 << 20, "Oversized uv.lock");
            lockfile = Some(data);
        }
    }
    ensure!(paths.contains("pyproject.toml"), "Missing pyproject.toml in repository root");
    Ok(lockfile)
}

/// The build backend gets no writable host paths. Return one bounded wheel over a pipe.
fn build(archive: &[u8]) -> Result<(String, Vec<u8>)> {
    let mut input = tempfile::tempfile()?;
    input.write_all(archive)?;
    input.rewind()?;
    let mut process = command("/usr/bin/systemd-run")
        .args(["--quiet", "--wait", "--collect", "--pipe", "--expand-environment=no", "--service-type=exec",
            "-p", "DynamicUser=yes", "-p", "NoNewPrivileges=yes", "-p", "ProtectSystem=strict",
            "-p", "ProtectHome=yes", "-p", "PrivateTmp=yes", "-p", "PrivateDevices=yes",
            "-p", "RestrictSUIDSGID=yes", "-p", "RestrictNamespaces=yes", "-p", "RuntimeMaxSec=300",
            "-p", "TasksMax=128", "-p", "MemoryMax=1G", "--setenv=HOME=/tmp",
            "--", "/bin/sh", "-c", include_str!("templates/build.sh")])
        .stdin(input).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
    let mut output = Vec::new();
    let result = process.stdout.take().context("Missing build output")?
        .take((256 << 20) + 257).read_to_end(&mut output);
    let status = process.wait()?;
    result?;
    ensure!(status.success(), "Isolated wheel build failed ({status})");
    let end = output.iter().position(|byte| *byte == b'\n').filter(|end| *end <= 255)
        .context("Missing wheel filename")?;
    let filename = std::str::from_utf8(&output[..end])?.to_owned();
    output.drain(..=end);
    Ok((filename, output))
}
