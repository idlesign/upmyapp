//! Install the pinned Linux x86-64 build of uv.
use std::fs;
use std::io::{Cursor, Read, Seek, Write};
use std::os::unix::fs::symlink;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use tempfile::tempfile;
use uuid::Uuid;

use crate::files::{create_directory, digest};
use crate::reason::{Reason, WithReason};
use crate::source::{Index, download};
use crate::state::write_atomic;
use crate::system::command;

const VERSION: &str = "0.13.16";
const WHEEL_SHA256: &str = "b2d4c03b032f94ccf6bce685225c963b0843ca66593e1644342ff7d66cab6dfb";
const GITHUB_SHA256: &str = "26978cb79bfc8ce241cbe9d991003bd83a261c4e585d54c8a02901ee4783f806";
const MAX_DOWNLOAD: usize = 64 << 20;

fn download_github_release() -> Result<Vec<u8>> {
    let url = format!("https://github.com/astral-sh/uv/releases/download/{VERSION}/uv-x86_64-unknown-linux-gnu.tar.gz");
    let bytes = download(&url, MAX_DOWNLOAD).with_reason(Reason::DownloadFailed)?;
    ensure!(digest(&bytes) == GITHUB_SHA256, Reason::DownloadChecksumMismatch.error("uv checksum mismatch"));

    // Extract just the verified executable to stdout, never unpack archive paths as root.
    let mut archive = tempfile()?;
    archive.write_all(&bytes)?;
    archive.rewind()?;
    let output = command("/usr/bin/tar")
        .args(["-xzOf", "-", "--", "uv-x86_64-unknown-linux-gnu/uv"])
        .stdin(archive).output()?;
    ensure!(output.status.success() && !output.stdout.is_empty(), "Could not extract uv from GitHub release");
    Ok(output.stdout)
}

fn download_uv(index: &Index) -> Result<Vec<u8>> {
    let bytes = if index.is_public() {
        let url = format!("https://files.pythonhosted.org/packages/3a/71/\
            c0aa8794ab445f8581776920d3981e12dea1e4fb0ee08820fd293c9cf8b7/\
            uv-{VERSION}-py3-none-manylinux2014_x86_64.manylinux_2_17_x86_64.whl");
        match download(&url, MAX_DOWNLOAD) {
            Ok(bytes) => bytes,
            Err(error) => return download_github_release()
                .with_context(|| format!("uv download from PyPI failed ({error}); GitHub fallback failed")),
        }
    } else {
        index.download(&index.resolve("uv", Some(&VERSION.parse()?))?)?
    };
    ensure!(digest(&bytes) == WHEEL_SHA256, Reason::DownloadChecksumMismatch.error("uv checksum mismatch"));
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes))?;
    let mut program = Vec::new();
    archive.by_name(&format!("uv-{VERSION}.data/scripts/uv"))?.read_to_end(&mut program)?;
    Ok(program)
}

/// Reuse the pinned executable across applications and link it only after installation.
pub(crate) fn install_uv(index: &Index) -> Result<()> {
    let directory = Path::new("/opt/uma/bin");
    create_directory(directory, 0o755)?;
    let name = format!("uv-{VERSION}");
    let executable = directory.join(&name);
    if !executable.try_exists()? {
        write_atomic(&executable, &download_uv(index)?, 0o755)?;
    }
    let temporary = directory.join(Uuid::new_v4().to_string());
    symlink(name, &temporary)?;
    fs::rename(temporary, directory.join("uv"))?;
    Ok(())
}
