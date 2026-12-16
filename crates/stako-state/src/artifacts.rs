use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::fsutil;
use crate::paths::Paths;
use crate::stack::still_at_path;

const OWNER_ALL: u32 = 0o700;
const KEPT_MODE_BITS: u32 = 0o777;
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
    if !still_at_path(&file, &path)? {
        return Err(Error::StackNotFound(id.to_owned()));
    }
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
    let stack_dir = paths.stack_dir(id)?;
    if !stack_dir.is_dir() {
        return Err(Error::StackNotFound(id.to_owned()));
    }
    let dir = paths.artifacts_dir(id)?;
    fsutil::ensure_private_dir(&dir)?;
    if metadata.is_dir() {
        refuse_containing_tree(paths, service, source, &dir)?;
    }
    let mut number = match artifact_copies(paths, id, service)?.last() {
        Some(copy) => next_number(copy.number, source)?,
        None => 1,
    };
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
                number = next_number(number, source)?;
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

fn next_number(number: u32, source: &Path) -> Result<u32> {
    number.checked_add(1).ok_or_else(|| {
        Error::io(
            "copying",
            source,
            io::Error::other("the artifact copies have run out of numbers"),
        )
    })
}

fn refuse_containing_tree(paths: &Paths, service: &str, source: &Path, dir: &Path) -> Result<()> {
    let canonical =
        |path: &Path| fs::canonicalize(path).map_err(|error| Error::io("resolving", path, error));
    let source_dir = canonical(source)?;
    for inside in [canonical(dir)?, canonical(paths.root())?] {
        if inside.starts_with(&source_dir) {
            return Err(Error::ArtifactContainsState {
                service: service.to_owned(),
                path: source.to_path_buf(),
                state: inside,
            });
        }
    }
    Ok(())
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
        remove_artifact_copy(&copy.path)?;
        removed.push(copy.path.clone());
    }
    Ok(removed)
}

pub fn remove_artifact_copy(path: &Path) -> Result<()> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(Error::io("removing", path, error)),
    };
    let removed = if metadata.is_dir() {
        let _ = make_removable(path);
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
        fs::create_dir(destination)?;
        let copied = fs::set_permissions(destination, fs::Permissions::from_mode(OWNER_ALL))
            .and_then(|()| copy_tree(source, destination, mode));
        if copied.is_err() {
            let _ = make_removable(destination);
            let _ = fs::remove_dir_all(destination);
        }
        copied.map_err(inner_error)
    } else if metadata.is_file() {
        copy_file(source, destination, metadata.permissions().mode(), mode)
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is neither a file nor a directory", source.display()),
        ))
    }
}

fn inner_error(error: io::Error) -> io::Error {
    if error.kind() == io::ErrorKind::AlreadyExists {
        io::Error::other(format!("two entries collide in the copy: {error}"))
    } else {
        error
    }
}

fn make_removable(path: &Path) -> io::Result<()> {
    let mut pending = vec![path.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let metadata = fs::symlink_metadata(&dir)?;
        if !metadata.is_dir() {
            continue;
        }
        fs::set_permissions(
            &dir,
            fs::Permissions::from_mode(metadata.permissions().mode() | OWNER_ALL),
        )?;
        let children: Vec<PathBuf> = fs::read_dir(&dir)?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<io::Result<_>>()?;
        pending.extend(children);
    }
    Ok(())
}

struct Entry {
    from: PathBuf,
    to: PathBuf,
    kind: fs::FileType,
}

fn copy_tree(source: &Path, destination: &Path, mode: CloneMode) -> io::Result<CopyMethod> {
    let mut files = 0usize;
    let mut cloned = 0usize;
    let mut directories = vec![(
        destination.to_path_buf(),
        fs::metadata(source)?.permissions().mode(),
    )];
    let mut pending = vec![(source.to_path_buf(), destination.to_path_buf())];
    while let Some((from_dir, to_dir)) = pending.pop() {
        let entries: Vec<Entry> = fs::read_dir(&from_dir)?
            .map(|entry| {
                let entry = entry?;
                Ok(Entry {
                    from: entry.path(),
                    to: to_dir.join(entry.file_name()),
                    kind: entry.file_type()?,
                })
            })
            .collect::<io::Result<_>>()?;
        for entry in entries {
            if entry.kind.is_symlink() {
                std::os::unix::fs::symlink(fs::read_link(&entry.from)?, &entry.to)?;
            } else if entry.kind.is_dir() {
                let source_mode = fs::symlink_metadata(&entry.from)?.permissions().mode();
                fs::create_dir(&entry.to)?;
                fs::set_permissions(&entry.to, fs::Permissions::from_mode(OWNER_ALL))?;
                directories.push((entry.to.clone(), source_mode));
                pending.push((entry.from, entry.to));
            } else if entry.kind.is_file() {
                let permissions = fs::symlink_metadata(&entry.from)?.permissions().mode();
                files += 1;
                if copy_file(&entry.from, &entry.to, permissions, mode)? == CopyMethod::Cloned {
                    cloned += 1;
                }
            } else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "{} is neither a file, a directory nor a symbolic link",
                        entry.from.display()
                    ),
                ));
            }
        }
    }
    for (dir, source_mode) in directories.into_iter().rev() {
        fs::set_permissions(
            &dir,
            fs::Permissions::from_mode((source_mode & KEPT_MODE_BITS) | OWNER_ALL),
        )?;
    }
    Ok(if files > 0 && cloned == files {
        CopyMethod::Cloned
    } else {
        CopyMethod::Copied
    })
}

fn copy_file(
    source: &Path,
    destination: &Path,
    permissions: u32,
    mode: CloneMode,
) -> io::Result<CopyMethod> {
    let permissions = fs::Permissions::from_mode(permissions & KEPT_MODE_BITS);
    #[cfg(target_os = "macos")]
    if mode == CloneMode::Auto {
        match clone_whole_file(source, destination) {
            Ok(()) => {
                let finished = fs::symlink_metadata(destination).and_then(|metadata| {
                    if metadata.is_file() {
                        fs::set_permissions(destination, permissions.clone())
                    } else {
                        Err(io::Error::other(format!(
                            "{} stopped being a file while it was copied",
                            source.display()
                        )))
                    }
                });
                return match finished {
                    Ok(()) => Ok(CopyMethod::Cloned),
                    Err(error) => {
                        let _ = remove_artifact_copy(destination);
                        Err(error)
                    }
                };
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
    to.set_len(0)?;
    io::copy(from, to)?;
    Ok(CopyMethod::Copied)
}

#[cfg(not(target_os = "linux"))]
fn fill(from: &mut File, to: &mut File, _mode: CloneMode) -> io::Result<CopyMethod> {
    io::copy(from, to)?;
    Ok(CopyMethod::Copied)
}
