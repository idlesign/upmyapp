use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use nix::errno::Errno;
use nix::fcntl::{AT_FDCWD, OFlag, OpenHow, ResolveFlag, openat2};
use nix::unistd::{Gid, Uid, chown};

use crate::files::{ROOT, secure_directory};
use crate::manifest::SECRET_LENGTH;
use crate::state::write_atomic;

/// Optional inputs for a new installation, never for a running deployment.
#[derive(Default)]
pub struct Restore<'a> {
    pub directory: Option<&'a Path>,
    pub state: Option<&'a Path>,
    pub env: Option<&'a Path>,
    pub generated: Option<&'a Path>,
}

#[derive(Default)]
pub(crate) struct Backup {
    state: Option<File>,
    env: Option<String>,
    generated: Option<File>,
}

// Pin the object without opening devices or blocking on FIFOs. Reopen only
// checked regular files via the descriptor, not via a replaceable filename.
fn open_optional(parent: Option<&File>, path: &Path) -> Result<Option<File>> {
    let mut resolve = ResolveFlag::RESOLVE_NO_SYMLINKS;
    if parent.is_some() {
        resolve |= ResolveFlag::RESOLVE_NO_XDEV | ResolveFlag::RESOLVE_BENEATH;
    } else {
        secure_directory(path.parent().context("Expected an absolute restore path below /")?)?;
    }
    let flags = OpenHow::new().flags(OFlag::O_PATH | OFlag::O_CLOEXEC).resolve(resolve);
    let descriptor = match parent {
        Some(directory) => openat2(directory, path, flags),
        None => openat2(AT_FDCWD, path, flags),
    };
    if matches!(descriptor, Err(Errno::ENOENT)) {
        return Ok(None);
    }
    let file = File::from(descriptor.context("Cannot open restore source without following links")?);
    ensure!(file.metadata()?.mode() & 0o022 == 0, "Restore inputs must not be writable by group or others");
    Ok(Some(file))
}

fn open_source(parent: Option<&File>, path: &Path) -> Result<File> {
    open_optional(parent, path)?.with_context(|| format!("Missing restore source: {}", path.display()))
}

fn pinned_path(source: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", source.as_raw_fd()))
}

fn open_directory(path: &Path, app: &Path) -> Result<File> {
    let source = open_source(None, path)?;
    ensure!(source.metadata()?.is_dir(), "Expected a restore directory: {}", path.display());
    let origin = fs::read_link(pinned_path(&source))?;
    ensure!(!app.starts_with(&origin) && !origin.starts_with(app) && !origin.starts_with(ROOT),
        "Restore source overlaps the installation");
    Ok(source)
}

fn open_regular(source: &File) -> Result<File> {
    let metadata = source.metadata()?;
    ensure!(metadata.is_file() && metadata.nlink() == 1, "Expected a regular file without hard links");
    Ok(File::open(pinned_path(source))?)
}

fn copy_directory(source: &File, destination: &Path, source_uid: u32, uid: Uid, gid: Gid) -> Result<()> {
    for entry in fs::read_dir(pinned_path(source))? {
        let name = entry?.file_name();
        let child = open_source(Some(source), Path::new(&name))?;
        let metadata = child.metadata()?;
        ensure!(metadata.uid() == source_uid || metadata.uid() == 0,
            "State entries must belong to the state directory owner or root");
        let path = destination.join(name);
        if metadata.is_dir() {
            DirBuilder::new().mode(0o700).create(&path)?;
            copy_directory(&child, &path, source_uid, uid, gid)?;
        } else {
            let input = open_regular(&child)?;
            let mut output = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path)?;
            let size = input.metadata()?.len();
            let copied = io::copy(&mut input.take(size + 1), &mut output)?;
            ensure!(copied == size, "Restore file changed during copy");
            output.sync_all()?;
        }
        chown(&path, Some(uid), Some(gid))?;
    }
    Ok(())
}

impl Restore<'_> {
    pub(crate) fn requested(&self) -> bool {
        self.directory.is_some() || self.state.is_some() || self.env.is_some() || self.generated.is_some()
    }

    pub(crate) fn open(&self, app: &Path) -> Result<Backup> {
        let (state, generated, env) = if let Some(root) = self.directory {
            ensure!(self.state.is_none() && self.generated.is_none() && self.env.is_none(),
                "--restore cannot be combined with other restore options");
            (
                Some(open_directory(&root.join("state"), app)?),
                Some(open_directory(&root.join("generated"), app)?),
                open_optional(None, &root.join(".env.local"))?,
            )
        } else {
            (
                self.state.map(|path| open_directory(path, app)).transpose()?,
                self.generated.map(|path| open_directory(path, app)).transpose()?,
                self.env.map(|path| open_source(None, path)).transpose()?,
            )
        };
        if let Some(source) = &generated {
            ensure!(source.metadata()?.uid() == 0, "Generated directory must be owned by root");
        }
        let env = if let Some(source) = env {
            ensure!(source.metadata()?.uid() == 0, "Environment file must be owned by root");
            let file = open_regular(&source)?;
            let mut env = String::new();
            const LIMIT: u64 = 1024 * 1024;
            file.take(LIMIT + 1).read_to_string(&mut env)?;
            ensure!(env.len() <= LIMIT as usize && !env.contains('\0'), "Invalid environment file");
            Some(env)
        } else {
            None
        };
        Ok(Backup { state, env, generated })
    }
}

impl Backup {
    pub(crate) fn read_secret(&self, name: &str) -> Result<Option<Vec<u8>>> {
        let Some(directory) = &self.generated else { return Ok(None) };
        let Some(source) = open_optional(Some(directory), Path::new(name))? else { return Ok(None) };
        let metadata = source.metadata()?;
        ensure!(metadata.uid() == 0 && metadata.mode() & 0o007 == 0, "Unsafe owner or permissions for secret {name}");
        let mut secret = Vec::new();
        open_regular(&source)?.take(*SECRET_LENGTH.end() as u64 + 1).read_to_end(&mut secret)?;
        ensure!(SECRET_LENGTH.contains(&secret.len()) && secret.len() as u64 == metadata.len()
            && secret.iter().all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(byte)),
            "Invalid generated secret: {name}");
        Ok(Some(secret))
    }

    pub(crate) fn initialize(&self, app: &Path, uid: Uid, gid: Gid) -> Result<()> {
        let state = app.join("state");
        // Keep the entire tree inaccessible to the service account until copying finishes.
        DirBuilder::new().mode(0o700).create(&state)?;
        if let Some(source) = &self.state {
            copy_directory(source, &state, source.metadata()?.uid(), uid, gid)
                .context("Cannot restore application state")?;
        }
        if let Some(env) = &self.env {
            write_atomic(&app.join(".env.local"), env.as_bytes(), 0o600)?;
        }
        chown(&state, Some(uid), Some(gid))?;
        Ok(())
    }
}
