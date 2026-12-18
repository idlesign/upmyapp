//! PyPI project references, public release API and private Simple repositories.
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, ensure};
use pep440_rs::Version;
use scraper::{Html, Selector};
use serde::{Deserialize, Serialize};
use url::Url;

use super::{Source, Target, Wheel, download, normalize_distribution};
use crate::files::{digest, protected_file};
use crate::reason::{Reason, WithReason};
use crate::system::command;

const PUBLIC: &str = "https://pypi.org/simple/";
const NETRC: &str = "/opt/uma/.netrc";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct Index(String);

impl Default for Index {
    fn default() -> Self {
        Self(PUBLIC.into())
    }
}

impl TryFrom<String> for Index {
    type Error = anyhow::Error;

    fn try_from(value: String) -> Result<Self> {
        let url = Url::parse(&value).context("Invalid PyPI index")?;
        ensure!(url.scheme() == "https" && url.has_host() && url.username().is_empty()
            && url.password().is_none() && url.query().is_none() && url.fragment().is_none()
            && !value.contains(['@', '\\']) && !value.contains(char::is_whitespace),
            "Expected an HTTPS index without credentials, query or fragment");
        Ok(Self(format!("{}/", url.as_str().trim_end_matches('/'))))
    }
}

impl Index {
    pub fn url(&self) -> &str {
        &self.0
    }

    pub(crate) fn is_public(&self) -> bool {
        self.url() == PUBLIC
    }

    pub(crate) fn configure_uv(&self, process: &mut Command) -> Result<()> {
        if !self.is_public() {
            process.env("UV_SYSTEM_CERTS", "true");
            if protected_file(Path::new(NETRC), 0o077)? {
                process.env("NETRC", NETRC);
            }
        }
        Ok(())
    }

    fn fetch(&self, url: &Url, limit: usize) -> Result<Vec<u8>> {
        ensure!(url.origin() == Url::parse(self.url())?.origin()
            && url.username().is_empty() && url.password().is_none(), "Untrusted PyPI URL");
        let mut curl = command("/usr/bin/curl");
        curl.args(["-q", "-fsSL", "--globoff", "--proto", "=https", "--max-redirs", "0",
            "--connect-timeout", "10", "--max-time", "180", "--max-filesize"]).arg(limit.to_string());
        if protected_file(Path::new(NETRC), 0o077)? {
            curl.args(["--netrc-file", NETRC]);
        }
        let response = curl.args(["--header", "Accept: application/vnd.pypi.simple.v1+json, text/html;q=0.9, */*;q=0.1",
            "--", url.as_str()]).output()?;
        ensure!(response.status.success() && response.stdout.len() <= limit,
            "Private PyPI download failed (curl {})", response.status.code().unwrap_or(-1));
        Ok(response.stdout)
    }

    pub(crate) fn resolve(&self, package: &str, requested: Option<&Version>) -> Result<Candidate> {
        let page = self.page(package)?;
        let data = self.fetch(&page, 32 << 20).with_reason(Reason::SourceUnavailable)?;
        self.select(package, requested, &data).with_reason(Reason::SourceUnavailable)
    }

    fn page(&self, package: &str) -> Result<Url> {
        ensure!(normalize_distribution(package)? == package, "Noncanonical PyPI name");
        Ok(Url::parse(self.url())?.join(&format!("{package}/"))?)
    }

    /// Select a hashed wheel from a PEP 503 HTML or PEP 691 JSON project page.
    pub fn select(&self, package: &str, requested: Option<&Version>, data: &[u8]) -> Result<Candidate> {
        let page = self.page(package)?;
        let text = std::str::from_utf8(data)?.trim_start();
        let files = if text.starts_with('{') {
            let listing: Listing = serde_json::from_str(text)?;
            ensure!(normalize_distribution(&listing.name)? == package, "Unexpected PyPI project");
            listing.files
        } else {
            let document = Html::parse_document(text);
            let links = Selector::parse("a[href]:not([data-yanked])")
                .map_err(|_| anyhow::anyhow!("Invalid link selector"))?;
            document.select(&links).map(|link| SimpleFile {
                filename: link.text().collect::<String>().trim().into(),
                url: link.attr("href").unwrap_or_default().into(),
                ..Default::default()
            }).collect()
        };
        let (version, file) = files.into_iter().filter_map(|file| {
            let version = file.version(package)?;
            if requested.is_some_and(|target| *target != version) {
                return None;
            }
            Some((version, file))
        }).max_by_key(|(version, file)| (version.clone(), file.filename.ends_with("-none-any.whl")))
            .context("No matching Linux x86-64 wheel in PyPI index")?;

        let mut url = page.join(&file.url)?;
        ensure!(url.origin() == page.origin() && url.username().is_empty() && url.password().is_none()
            && url.query().is_none(), "Unexpected wheel URL");
        let hash = file.hashes.get("sha256").map(String::as_str)
            .or_else(|| url.fragment()?.strip_prefix("sha256=")).context("Missing wheel SHA-256")?;
        ensure!(hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()), "Invalid wheel SHA-256");
        let sha256 = hash.to_ascii_lowercase();
        url.set_fragment(None);
        Ok(Candidate { filename: file.filename, version, url, sha256 })
    }

    pub(crate) fn download(&self, candidate: &Candidate) -> Result<Vec<u8>> {
        let bytes = self.fetch(&candidate.url, 256 << 20).with_reason(Reason::DownloadFailed)?;
        ensure!(digest(&bytes) == candidate.sha256, Reason::DownloadChecksumMismatch.error("Wheel checksum mismatch"));
        Ok(bytes)
    }
}

pub struct Candidate {
    pub filename: String,
    pub version: Version,
    url: Url,
    sha256: String,
}

#[derive(Deserialize)]
struct Listing {
    name: String,
    files: Vec<SimpleFile>,
}

#[derive(Default, Deserialize)]
struct SimpleFile {
    filename: String,
    url: String,
    #[serde(default)]
    hashes: BTreeMap<String, String>,
    #[serde(default)]
    yanked: serde_json::Value,
}

impl SimpleFile {
    fn version(&self, package: &str) -> Option<Version> {
        if !matches!(self.yanked, serde_json::Value::Null | serde_json::Value::Bool(false)) {
            return None;
        }
        let parts: Vec<_> = self.filename.strip_suffix(".whl")?.split('-').collect();
        if !(5..=6).contains(&parts.len()) || normalize_distribution(parts[0]).ok()? != package
            || !parts.last()?.split('.').any(|tag| tag == "any" || tag == "linux_x86_64"
                || (tag.starts_with("manylinux") && tag.ends_with("_x86_64"))) {
            return None;
        }
        parts[1].parse().ok()
    }
}

#[derive(Deserialize)]
struct Release {
    info: Info,
    urls: Vec<Artifact>,
}

#[derive(Deserialize)]
struct Info {
    version: Version,
    name: String,
}

#[derive(Deserialize)]
struct Artifact {
    filename: String,
    url: String,
    digests: BTreeMap<String, String>,
    yanked: bool,
}

impl Release {
    fn fetch(package: &str, requested: Option<&Version>) -> Result<Self> {
        ensure!(normalize_distribution(package)? == package, "Noncanonical PyPI name");
        let suffix = requested.map(|version| format!("/{version}")).unwrap_or_default();
        let data = download(&format!("https://pypi.org/pypi/{package}{suffix}/json"), 32 << 20)?;
        let mut release: Self = serde_json::from_slice(&data)?;
        ensure!(normalize_distribution(&release.info.name)? == package
            && requested.is_none_or(|version| *version == release.info.version), "Unexpected PyPI release");
        release.urls.retain(|item| !item.yanked && item.filename.strip_suffix(".whl")
            .and_then(|base| base.rsplit('-').next())
            .is_some_and(|tags| tags.split('.').any(|tag| tag == "any" || tag == "linux_x86_64"
                || (tag.starts_with("manylinux") && tag.ends_with("_x86_64")))));
        ensure!(!release.urls.is_empty(), "No Linux x86-64 wheel for this release");
        Ok(release)
    }
}

pub(crate) fn latest(index: &Index, package: &str) -> Result<Version> {
    if index.is_public() {
        Ok(Release::fetch(package, None).with_reason(Reason::SourceUnavailable)?.info.version)
    } else {
        Ok(index.resolve(package, None)?.version)
    }
}

pub(super) fn parse(requirement: &str) -> Result<Target> {
    let (project, version) = match requirement.split_once("==") {
        Some((project, version)) => (project, Some(version.parse().map_err(|_| anyhow::anyhow!("Invalid PyPI version"))?)),
        None => (requirement, None),
    };
    let (package, index) = if let Some(address) = project.strip_prefix("https://") {
        let path = address.strip_suffix('/').unwrap_or(address);
        let (base, name) = path.rsplit_once('/').context("Expected an HTTPS project URL")?;
        ensure!(!base.is_empty() && !base.starts_with('/') && !base.ends_with('/'),
            "Invalid PyPI project URL");
        (name, Index::try_from(format!("https://{base}/"))?)
    } else {
        (project, Index::default())
    };
    Ok(Target::PyPi { package: normalize_distribution(package)?, version, index })
}

pub(super) fn load(package: &str, version: Option<&Version>, index: &Index) -> Result<Wheel> {
    let (filename, expected, data) = if index.is_public() {
        let release = Release::fetch(package, version).with_reason(Reason::SourceUnavailable)?;
        let artifact = release.urls.into_iter()
            .min_by_key(|item| !item.filename.ends_with("-none-any.whl"))
            .context("No wheel for this release")?;
        ensure!(artifact.url.starts_with("https://files.pythonhosted.org/"), "Unexpected wheel host");
        let data = download(&artifact.url, 256 << 20).with_reason(Reason::DownloadFailed)?;
        ensure!(artifact.digests.get("sha256") == Some(&digest(&data)),
            Reason::DownloadChecksumMismatch.error("Wheel checksum mismatch"));
        (artifact.filename, release.info.version, data)
    } else {
        let artifact = index.resolve(package, version)?;
        let data = index.download(&artifact)?;
        (artifact.filename, artifact.version, data)
    };
    let wheel = Wheel::parse(&filename, data, Source::PyPi { index: index.clone() })?;
    ensure!(wheel.distribution == package && wheel.version == expected,
        "Wheel does not match the requested project");
    Ok(wheel)
}
