//! Install the pinned Linux build of uv for the target architecture.
use std::fs;
use std::io::{Cursor, Read, Seek, Write};
use std::os::unix::fs::symlink;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use tempfile::tempfile;
use uuid::Uuid;

use crate::files::{create_directory, digest};
use crate::platform::{ARCH, is_native_executable};
use crate::reason::{Reason, WithReason};
use crate::source::{Index, download};
use crate::state::write_atomic;
use crate::system::command;

const VERSION: &str = "0.13.16";
const MAX_DOWNLOAD: usize = 64 << 20;

struct Build {
    wheel_path: &'static str,
    wheel_tag: &'static str,
    wheel_sha256: &'static str,
    mirror_sha256: Option<&'static str>,
    github_sha256: &'static str,
}

#[cfg(target_arch = "x86_64")]
const BUILD: Build = Build {
    wheel_path: "3a/71/c0aa8794ab445f8581776920d3981e12dea1e4fb0ee08820fd293c9cf8b7",
    wheel_tag: "manylinux2014_x86_64.manylinux_2_17_x86_64",
    wheel_sha256: "b2d4c03b032f94ccf6bce685225c963b0843ca66593e1644342ff7d66cab6dfb",
    mirror_sha256: None,
    github_sha256: "26978cb79bfc8ce241cbe9d991003bd83a261c4e585d54c8a02901ee4783f806",
};

#[cfg(target_arch = "aarch64")]
const BUILD: Build = Build {
    wheel_path: "77/b3/5532111f683ff5ebc8f5b127a101b535dd97cb417092819ee266fc538fb0",
    wheel_tag: "manylinux_2_28_aarch64",
    wheel_sha256: "e8fa51868fbc4d286a65f4d223c9fcd9be47053f3a6bd8014e2450fb375cfda1",
    // A mirror can carry the official manylinux2014 build instead.
    mirror_sha256: Some("5d126a0896efaf5f30ad2dac999ec3347ddd1d37c0b77cbd85119c0d66ca03ce"),
    github_sha256: "749fd234af76f25cbcce0d2d2e9be86e3c0d66fbfe41d8154f29f29b9face1fe",
};

fn download_github_release() -> Result<Vec<u8>> {
    let name = format!("uv-{ARCH}-unknown-linux-gnu");
    let url = format!("https://github.com/astral-sh/uv/releases/download/{VERSION}/{name}.tar.gz");
    let bytes = download(&url, MAX_DOWNLOAD).with_reason(Reason::DownloadFailed)?;
    ensure!(digest(&bytes) == BUILD.github_sha256, Reason::DownloadChecksumMismatch.error("uv checksum mismatch"));

    // Extract just the verified executable to stdout, never unpack archive paths as root.
    let mut archive = tempfile()?;
    archive.write_all(&bytes)?;
    archive.rewind()?;
    let output = command("/usr/bin/tar")
        .args(["-xzOf", "-", "--"]).arg(format!("{name}/uv"))
        .stdin(archive).output()?;
    ensure!(output.status.success() && !output.stdout.is_empty(), "Could not extract uv from GitHub release");
    Ok(output.stdout)
}

fn download_uv(index: &Index) -> Result<Vec<u8>> {
    let bytes = if index.is_public() {
        let url = format!("https://files.pythonhosted.org/packages/{}/uv-{VERSION}-py3-none-{}.whl",
            BUILD.wheel_path, BUILD.wheel_tag);
        match download(&url, MAX_DOWNLOAD) {
            Ok(bytes) => bytes,
            Err(error) => return download_github_release()
                .with_context(|| format!("uv download from PyPI failed ({error}); GitHub fallback failed")),
        }
    } else {
        index.download(&index.resolve("uv", Some(&VERSION.parse()?))?)?
    };
    let checksum = digest(&bytes);
    ensure!(checksum == BUILD.wheel_sha256 || (!index.is_public() && BUILD.mirror_sha256 == Some(&checksum)),
        Reason::DownloadChecksumMismatch.error("uv checksum mismatch"));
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
        let program = download_uv(index)?;
        ensure!(is_native_executable(&program), "Expected a Linux {ARCH} uv executable");
        write_atomic(&executable, &program, 0o755)?;
    }
    let temporary = directory.join(Uuid::new_v4().to_string());
    symlink(name, &temporary)?;
    fs::rename(temporary, directory.join("uv"))?;
    Ok(())
}
