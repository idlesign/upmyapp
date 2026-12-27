//! Shared wheel validation and installation, independent of the download mechanism.
use std::collections::BTreeMap;
use std::fs;
use std::io::{Cursor, Read};
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use pep440_rs::{Version, VersionSpecifiers};
use zip::ZipArchive;

use super::{Index, Source, Target, local, lockfile, normalize_distribution};
use crate::manifest::Manifest;
use crate::reason::{Reason, WithReason};
use crate::system::command;
use crate::system::files::digest;
use crate::system::platform::{ARCH, supports_wheel};

pub struct Wheel {
    pub distribution: String,
    pub version: Version,
    pub python: String,
    pub filename: String,
    pub manifest: Manifest,
    pub resources: BTreeMap<String, Vec<u8>>,
    pub origin: Source,
    pub(crate) revisions: BTreeMap<String, String>,
    bytes: Vec<u8>,
    lock: Option<Vec<u8>>,
    overrides: BTreeMap<String, (String, Vec<u8>)>,
}

impl Wheel {
    /// Resolve one immutable input. Never reopen the original file after approval.
    pub fn load(target: &Target) -> Result<Self> {
        match target {
            Target::Registered(_) => bail!("Expected a resolved source"),
            Target::GitHub(github) => github.load(),
            Target::Local(path) => local::load(path),
            Target::PyPi { package, version, index } => {
                index.load_wheel(package, &index.resolve(package, version.as_ref())?)
            }
        }
    }

    pub(super) fn parse(filename: &str, bytes: Vec<u8>, origin: Source) -> Result<Self> {
        let Contents { distribution, version, python, mut resources } = Contents::read(filename, &bytes)?;
        let data = resources.get("uma.yml").ok_or_else(|| Reason::PackageInvalidManifest.error("Missing uma.yml"))?;
        let manifest = Manifest::parse(data).with_reason(Reason::PackageInvalidManifest)?;
        let lock = resources.remove("uv.lock");
        Ok(Self { distribution, version, python, filename: filename.to_owned(), manifest,
            resources, origin, bytes, lock, overrides: BTreeMap::new(), revisions: BTreeMap::new() })
    }

    pub(super) fn set_lock(&mut self, lock: Option<Vec<u8>>) -> Result<()> {
        if let Some(data) = lock {
            ensure!(self.lock.as_ref().is_none_or(|embedded| *embedded == data), "Conflicting uv.lock files");
            self.lock = Some(data);
        }
        Ok(())
    }

    pub(super) fn add_dependency(&mut self, filename: String, bytes: Vec<u8>) -> Result<()> {
        let package = Contents::read(&filename, &bytes)?;
        ensure!(package.distribution != self.distribution && !self.overrides.contains_key(&package.distribution),
            "Duplicate wheel distribution");
        self.overrides.insert(package.distribution, (filename, bytes));
        Ok(())
    }

    /// Build at the final location so generated script paths remain valid.
    pub fn prepare(&self, uv: &Path, python_dir: &Path, destination: &Path, index: &Index) -> Result<()> {
        ensure!(!destination.try_exists()?, "Release already exists");
        let staging = tempfile::tempdir_in(destination.parent().context("Missing release directory")?)?;
        let directory = staging.path();
        let mut requirements = self.lock.as_ref().map(|data|
            lockfile::export(uv, directory, data, &self.distribution, self.overrides.keys())).transpose()?;
        let mut files = Vec::new();
        for (filename, bytes) in std::iter::once((&self.filename, &self.bytes))
            .chain(self.overrides.values().map(|(name, data)| (name, data))) {
            fs::write(directory.join(filename), bytes)?;
            if let Some(pins) = &mut requirements {
                pins.push_str(&format!("./{filename} --hash=sha256:{}\n", digest(bytes)));
            }
            files.push(filename.as_str());
        }
        let run = |arguments: &[&str]| -> Result<()> {
            let mut process = command(uv.to_str().context("Invalid uv path")?);
            index.configure_uv(&mut process)?;
            let result = process.current_dir(directory)
                .env("UV_PYTHON_INSTALL_DIR", python_dir).env("HOME", directory)
                .args(["--no-config", "--no-cache"]).args(arguments).output()?;
            ensure!(result.status.success(), "uv {} failed ({})", arguments[0], result.status);
            Ok(())
        };
        run(&["venv", "--no-project", "--python", &self.python,
            destination.to_str().context("Invalid release path")?])?;
        let python = destination.join("bin/python");
        let mut arguments = vec!["pip", "install", "--no-sources", "--only-binary", ":all:",
            "--default-index", index.url(), "--link-mode", "copy", "--python",
            python.to_str().context("Invalid interpreter path")?];
        if let Some(pins) = requirements {
            fs::write(directory.join("requirements.txt"), pins)?;
            arguments.extend(["--require-hashes", "-r", "requirements.txt"]);
        } else {
            arguments.extend(files);
        }
        run(&arguments)
    }
}

struct Contents {
    distribution: String,
    version: Version,
    python: String,
    resources: BTreeMap<String, Vec<u8>>,
}

impl Contents {
    fn read(filename: &str, bytes: &[u8]) -> Result<Self> {
        ensure!(bytes.len() <= 256 << 20 && filename.ends_with(".whl")
            && filename.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"-_.!+".contains(&byte)),
            "Invalid or oversized wheel");
        ensure!(supports_wheel(filename), "Expected a universal or Linux {ARCH} wheel");
        let mut archive = ZipArchive::new(Cursor::new(bytes)).context("Invalid wheel archive")?;
        let mut parts = filename.split('-');
        let distribution = normalize_distribution(parts.next().context("Missing distribution")?)?;
        let version: Version = parts.next().context("Missing wheel version")?.parse()?;
        let metadata_dirs: Vec<_> = archive.file_names()
            .filter_map(|path| path.ok()?.strip_suffix(".dist-info/METADATA").map(str::to_owned))
            .filter(|path| !path.contains('/')).collect();
        ensure!(metadata_dirs.len() == 1, "Expected exactly one wheel METADATA");
        let directory = format!("{}.dist-info", metadata_dirs[0]);
        let mut metadata = String::new();
        archive.by_name(&format!("{directory}/METADATA"))?.take(1 << 20).read_to_string(&mut metadata)?;
        let header = |key: &str| metadata.lines().take_while(|line| !line.is_empty())
            .find_map(|line| line.strip_prefix(key)).map(str::trim);
        ensure!(normalize_distribution(header("Name:").context("Missing Name")?)? == distribution
            && header("Version:").context("Missing Version")?.parse::<Version>()? == version,
            "Inconsistent wheel metadata");
        let mut python = header("Requires-Python:").unwrap_or(">=3").to_owned();
        let specifiers = python.parse::<VersionSpecifiers>()?;
        let fields = filename.trim_end_matches(".whl").rsplit('-').collect::<Vec<_>>();
        ensure!(fields.len() >= 5, "Invalid wheel filename");
        if fields[1] != "abi3" && let Some(minor) = fields[2].strip_prefix("cp3") {
            ensure!(!minor.is_empty() && minor.bytes().all(|byte| byte.is_ascii_digit()),
                "Unsupported CPython build");
            python = format!("3.{minor}");
        } else if specifiers.is_empty() {
            python = ">=3".into();
        }
        let prefix = format!("{directory}/extra_metadata/uma/");
        let mut resources = BTreeMap::new();
        let mut remaining = 8_388_608usize;
        for index in 0..archive.len() {
            let mut entry = archive.by_index(index)?;
            ensure!(entry.enclosed_name().is_some() && !entry.is_symlink()
                && !entry.name()?.split('/').any(|part| part == ".."), "Unsafe wheel path");
            let Some(name) = entry.name()?.strip_prefix(&prefix).map(str::to_owned) else {
                continue;
            };
            if entry.is_dir() || name == "install.sh" {
                continue;
            }
            let mut content = Vec::new();
            entry.by_ref().take(remaining as u64 + 1).read_to_end(&mut content)?;
            remaining = remaining.checked_sub(content.len()).context("Oversized UMA resources")?;
            ensure!(resources.insert(name, content).is_none(), "Duplicate UMA resource");
        }
        Ok(Self { distribution, version, python, resources })
    }
}
