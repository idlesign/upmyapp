//! Read a local artifact once, before requesting approval.
use std::fs::File;
use std::io::Read;
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};

use super::{Source, Wheel};
use crate::manifest::Manifest;
use crate::system::Layout;

fn read_file(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    let file = File::open(path)?;
    ensure!(file.metadata()?.is_file(), "Expected a regular file");
    file.take(limit + 1).read_to_end(&mut data)?;
    ensure!(data.len() as u64 <= limit, "File too large");
    Ok(data)
}

pub(super) fn load(path: &Path) -> Result<Wheel> {
    let data = read_file(path, 256 << 20)?;
    let filename = path.file_name().and_then(|name| name.to_str()).context("Invalid filename")?;
    Wheel::parse(filename, data, Source::Local)
}

/// Check a local manifest or packaged application without installing or running it.
pub fn validate(path: &Path) -> Result<()> {
    match path.extension().and_then(|suffix| suffix.to_str()) {
        Some("yml" | "yaml") => {
            Manifest::parse(&read_file(path, 8 << 20)?)?;
        }
        Some("whl") => {
            let package = load(path)?;
            Layout::build(&package.manifest, &package.resources)?;
        }
        _ => bail!("Expected a local manifest (.yml or .yaml) or package (.whl)"),
    }
    Ok(())
}
