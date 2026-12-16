use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::paths::Paths;

const OWNER_ALL: u32 = 0o700;
const MAX_NUMBER_ATTEMPTS: u32 = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CloneMode {
    #[default]
    Auto,
    Never,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyMethod {
    Cloned,
    Copied,
}

impl CopyMethod {
    fn and(self, other: CopyMethod) -> CopyMethod {
        if self == CopyMethod::Cloned && other == CopyMethod::Cloned {
            CopyMethod::Cloned
        } else {
            CopyMethod::Copied
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedArtifact {
    pub service: String,
    pub number: u32,
    pub path: PathBuf,
    pub method: CopyMethod,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ArtifactCopy {
    pub number: u32,
    pub path: PathBuf,
}

#[derive(Debug)]
pub struct ArtifactsLock {
    _file: File,
}

pub fn lock_artifacts(paths: &Paths, id: &str) -> Result<ArtifactsLock> {
    let path = paths.artifacts_lock_path(id)?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(&path)
        .map_err(|error| match error.kind() {
            io::ErrorKind::NotFound => Error::StackNotFound(id.to_owned()),
            _ => Error::io("opening", &path, error),
        })?;
    file.lock()
        .map_err(|error| Error::io("locking", &path, error))?;
    Ok(ArtifactsLock { _file: file })
}

pub fn artifact_copies(paths: &Paths, id: &str, service: &str) -> Result<Vec<ArtifactCopy>> {
    let dir = paths.artifacts_dir(id)?;
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(Error::io("listing", &dir, error)),
    };
    let prefix = format!("{service}.");
    let mut copies = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| Error::io("listing", &dir, error))?;
        let name = entry.file_name();
        let Some(number) = name
            .to_str()
            .and_then(|name| name.strip_prefix(&prefix))
            .filter(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|digits| digits.parse::<u32>().ok())
        else {
            continue;
        };
        copies.push(ArtifactCopy {
            number,
            path: entry.path(),
        });
    }
    copies.sort();
    Ok(copies)
}

pub fn pin_artifact(
    paths: &Paths,
    id: &str,
    service: &str,
    source: &Path,
) -> Result<PinnedArtifact> {
    pin_artifact_with(paths, id, service, source, CloneMode::Auto)
}

pub fn pin_artifact_with(
    paths: &Paths,
    id: &str,
    service: &str,
    source: &Path,
    mode: CloneMode,
) -> Result<PinnedArtifact> {
    let metadata = match fs::metadata(source) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(Error::ArtifactMissing {
                service: service.to_owned(),
                path: source.to_path_buf(),
            });
        }
        Err(error) => return Err(Error::io("reading", source, error)),
    };
    if !metadata.is_file() && !metadata.is_dir() {
        return Err(Error::ArtifactNotCopyable {
            service: service.to_owned(),
            path: source.to_path_buf(),
        });
    }
    let dir = paths.artifacts_dir(id)?;
    let stack_dir = paths.stack_dir(id)?;
    if !stack_dir.is_dir() {
        return Err(Error::StackNotFound(id.to_owned()));
    }
    match fs::create_dir(&dir) {
        Ok(()) => fs::set_permissions(&dir, fs::Permissions::from_mode(OWNER_ALL))
            .map_err(|error| Error::io("creating", &dir, error))?,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(Error::io("creating", &dir, error)),
    }
    let mut number = artifact_copies(paths, id, service)?
        .last()
        .map_or(1, |copy| copy.number + 1);
    for _ in 0..MAX_NUMBER_ATTEMPTS {
        let path = dir.join(format!("{service}.{number}"));
        match copy_artifact(source, &path, mode) {
            Ok(method) => {
                return Ok(PinnedArtifact {
                    service: service.to_owned(),
                    number,
                    path,
                    method,
                });
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                number += 1;
            }
            Err(error) => return Err(Error::io("copying", source, error)),
        }
    }
    Err(Error::io(
        "copying",
        source,
        io::Error::new(
            io::ErrorKind::AlreadyExists,
            "every candidate path for the copy was taken",
        ),
    ))
}

pub fn remove_old_copies(
    paths: &Paths,
    id: &str,
    service: &str,
    current: &Path,
) -> Result<Vec<PathBuf>> {
    let copies = artifact_copies(paths, id, service)?;
    let Some(current) = copies.iter().find(|copy| copy.path == current) else {
        return Ok(Vec::new());
    };
    let previous = copies
        .iter()
        .filter(|copy| copy.number < current.number)
        .map(|copy| copy.number)
        .max();
    let mut removed = Vec::new();
    for copy in &copies {
        if copy.number == current.number || Some(copy.number) == previous {
            continue;
        }
        remove_copy(&copy.path)?;
        removed.push(copy.path.clone());
    }
    Ok(removed)
}

fn remove_copy(path: &Path) -> Result<()> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(Error::io("removing", path, error)),
    };
    let removed = if metadata.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    };
    match removed {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            Err(Error::io("removing", path, error))
        }
        _ => Ok(()),
    }
}

pub fn copy_artifact(source: &Path, destination: &Path, mode: CloneMode) -> io::Result<CopyMethod> {
    let metadata = fs::metadata(source)?;
    if metadata.is_dir() {
        let copied = copy_dir(source, destination, mode);
        if copied.is_err() && !already_exists(&copied) {
            let _ = make_removable(destination);
            let _ = fs::remove_dir_all(destination);
        }
        copied
    } else if metadata.is_file() {
        copy_file(source, destination, metadata.permissions().mode(), mode)
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is neither a file nor a directory", source.display()),
        ))
    }
}

fn already_exists<T>(result: &io::Result<T>) -> bool {
    matches!(result, Err(error) if error.kind() == io::ErrorKind::AlreadyExists)
}

fn make_removable(path: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.is_dir() {
        fs::set_permissions(
            path,
            fs::Permissions::from_mode(metadata.permissions().mode() | OWNER_ALL),
        )?;
        for entry in fs::read_dir(path)? {
            make_removable(&entry?.path())?;
        }
    }
    Ok(())
}

fn copy_dir(source: &Path, destination: &Path, mode: CloneMode) -> io::Result<CopyMethod> {
    let source_mode = fs::metadata(source)?.permissions().mode();
    fs::create_dir(destination)?;
    fs::set_permissions(destination, fs::Permissions::from_mode(OWNER_ALL))?;
    let mut method = CopyMethod::Cloned;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let from = entry.path();
        let to = destination.join(entry.file_name());
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            std::os::unix::fs::symlink(fs::read_link(&from)?, &to)?;
        } else if file_type.is_dir() {
            method = method.and(copy_dir(&from, &to, mode)?);
        } else if file_type.is_file() {
            let permissions = entry.metadata()?.permissions().mode();
            method = method.and(copy_file(&from, &to, permissions, mode)?);
        } else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "{} is neither a file, a directory nor a symbolic link",
                    from.display()
                ),
            ));
        }
    }
    fs::set_permissions(
        destination,
        fs::Permissions::from_mode((source_mode & 0o7777) | OWNER_ALL),
    )?;
    Ok(method)
}

fn copy_file(
    source: &Path,
    destination: &Path,
    permissions: u32,
    mode: CloneMode,
) -> io::Result<CopyMethod> {
    let permissions = fs::Permissions::from_mode(permissions & 0o7777);
    #[cfg(target_os = "macos")]
    if mode == CloneMode::Auto {
        match clone_whole_file(source, destination) {
            Ok(()) => {
                fs::set_permissions(destination, permissions)?;
                return Ok(CopyMethod::Cloned);
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => return Err(error),
            Err(_) => {}
        }
    }
    let mut from = File::open(source)?;
    let mut to = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(destination)?;
    let written = fill(&mut from, &mut to, mode).and_then(|method| {
        to.set_permissions(permissions)?;
        Ok(method)
    });
    if written.is_err() {
        drop(to);
        let _ = fs::remove_file(destination);
    }
    written
}

#[cfg(target_os = "macos")]
fn clone_whole_file(source: &Path, destination: &Path) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let invalid = |_| io::Error::new(io::ErrorKind::InvalidInput, "a path contains a NUL byte");
    let from = CString::new(source.as_os_str().as_bytes()).map_err(invalid)?;
    let to = CString::new(destination.as_os_str().as_bytes()).map_err(invalid)?;
    if unsafe { libc::clonefile(from.as_ptr(), to.as_ptr(), 0) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(target_os = "linux")]
fn fill(from: &mut File, to: &mut File, mode: CloneMode) -> io::Result<CopyMethod> {
    use std::os::fd::AsRawFd;
    if mode == CloneMode::Auto
        && unsafe { libc::ioctl(to.as_raw_fd(), libc::FICLONE, from.as_raw_fd()) } == 0
    {
        return Ok(CopyMethod::Cloned);
    }
    io::copy(from, to)?;
    Ok(CopyMethod::Copied)
}

#[cfg(not(target_os = "linux"))]
fn fill(from: &mut File, to: &mut File, _mode: CloneMode) -> io::Result<CopyMethod> {
    io::copy(from, to)?;
    Ok(CopyMethod::Copied)
}
