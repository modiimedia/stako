use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};

pub(crate) const PRIVATE_DIR_MODE: u32 = 0o700;
const PRIVATE_FILE_MODE: u32 = 0o600;

pub(crate) fn random_alphanumeric(len: usize) -> String {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let limit = u8::MAX - (u8::MAX % ALPHABET.len() as u8);
    let mut out = String::with_capacity(len);
    let mut buffer = [0u8; 32];
    while out.len() < len {
        getrandom::fill(&mut buffer).expect("the OS random number generator failed");
        for byte in buffer {
            if byte < limit && out.len() < len {
                out.push(ALPHABET[usize::from(byte) % ALPHABET.len()] as char);
            }
        }
    }
    out
}

pub(crate) fn create_dir_all_private(path: &Path) -> Result<()> {
    DirBuilder::new()
        .recursive(true)
        .mode(PRIVATE_DIR_MODE)
        .create(path)
        .map_err(|error| Error::io("creating directory", path, error))
}

fn parent_dir(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

fn create_temp(dir: &Path, file_name: &str) -> Result<(PathBuf, File)> {
    let mut attempts = 0;
    loop {
        let temp = dir.join(format!(".{file_name}.{}.tmp", random_alphanumeric(8)));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(PRIVATE_FILE_MODE)
            .open(&temp)
        {
            Ok(file) => return Ok((temp, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists && attempts < 10 => {
                attempts += 1;
            }
            Err(error) => return Err(Error::io("creating", &temp, error)),
        }
    }
}

fn directory_sync_unsupported(error: &io::Error) -> bool {
    matches!(
        error.raw_os_error(),
        Some(code) if code == libc::EINVAL || code == libc::EROFS || code == libc::ENOSYS
    )
}

fn sync_dir(dir: &Path) -> Result<()> {
    let handle = File::open(dir).map_err(|error| Error::io("opening", dir, error))?;
    match handle.sync_all() {
        Ok(()) => Ok(()),
        Err(error) if directory_sync_unsupported(&error) => Ok(()),
        Err(error) => Err(Error::io("flushing", dir, error)),
    }
}

pub(crate) fn write_atomic(path: &Path, contents: &[u8]) -> Result<()> {
    let dir = parent_dir(path);
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let (temp, mut file) = create_temp(dir, &file_name)?;
    let result = (|| {
        file.write_all(contents)
            .map_err(|error| Error::io("writing", &temp, error))?;
        file.sync_all()
            .map_err(|error| Error::io("flushing", &temp, error))?;
        fs::rename(&temp, path).map_err(|error| Error::io("replacing", path, error))
    })();
    drop(file);
    if let Err(error) = result {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    sync_dir(dir)
}

pub(crate) fn read_optional(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(Error::io("reading", path, error)),
    }
}

fn without_trailing_slashes(path: &Path) -> &Path {
    let bytes = path.as_os_str().as_bytes();
    let mut end = bytes.len();
    while end > 1 && bytes[end - 1] == b'/' {
        end -= 1;
    }
    Path::new(std::ffi::OsStr::from_bytes(&bytes[..end]))
}

pub fn ensure_private_dir(path: &Path) -> Result<()> {
    let path = without_trailing_slashes(path);
    match DirBuilder::new().mode(PRIVATE_DIR_MODE).create(path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(Error::io("creating directory", path, error)),
    }
    check_private_dir(path)
}

pub fn check_private_dir(path: &Path) -> Result<()> {
    let path = without_trailing_slashes(path);
    let unsafe_dir = |reason: &str| Error::UnsafeDirectory {
        path: path.to_path_buf(),
        reason: reason.to_string(),
    };
    let metadata =
        fs::symlink_metadata(path).map_err(|error| Error::io("inspecting", path, error))?;
    if metadata.file_type().is_symlink() {
        return Err(unsafe_dir("it is a symbolic link"));
    }
    if !metadata.is_dir() {
        return Err(unsafe_dir("it is not a directory"));
    }
    let uid = unsafe { libc::geteuid() };
    if metadata.uid() != uid {
        return Err(unsafe_dir(&format!(
            "it is owned by uid {}, not the current user ({uid})",
            metadata.uid()
        )));
    }
    if metadata.mode() & 0o077 != 0 {
        return Err(unsafe_dir(&format!(
            "other users can access it (mode {:o}); run chmod 700 on it or remove it",
            metadata.mode() & 0o777
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn random_strings_use_the_alphabet() {
        let value = random_alphanumeric(200);
        assert_eq!(value.len(), 200);
        assert!(
            value
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        );
    }

    #[test]
    fn atomic_write_replaces_contents() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file.json");
        write_atomic(&path, b"one").unwrap();
        write_atomic(&path, b"two").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"two");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn private_dir_is_created_with_mode_700() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sockets");
        ensure_private_dir(&path).unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
        ensure_private_dir(&path).unwrap();
    }

    #[test]
    fn private_dir_refuses_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        ensure_private_dir(&target).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let error = ensure_private_dir(&link).unwrap_err();
        assert!(error.to_string().contains("symbolic link"), "{error}");
    }

    #[test]
    fn private_dir_refuses_symlinks_with_trailing_slashes() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        ensure_private_dir(&target).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        for suffix in ["/", "//"] {
            let with_slash = PathBuf::from(format!("{}{suffix}", link.display()));
            for result in [
                check_private_dir(&with_slash),
                ensure_private_dir(&with_slash),
            ] {
                let error = result.unwrap_err();
                assert!(error.to_string().contains("symbolic link"), "{error}");
            }
        }
        assert_eq!(without_trailing_slashes(Path::new("/")), Path::new("/"));
        assert_eq!(without_trailing_slashes(Path::new("a//")), Path::new("a"));
    }

    #[test]
    fn atomic_write_to_a_bare_file_name_uses_the_current_dir() {
        assert_eq!(parent_dir(Path::new("registry.json")), Path::new("."));
        assert_eq!(parent_dir(Path::new("/a/b")), Path::new("/a"));
    }

    #[test]
    fn failed_atomic_write_leaves_existing_files_alone() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("missing").join("file.json");
        assert!(write_atomic(&target, b"x").is_err());
        let path = dir.path().join("file.json");
        write_atomic(&path, b"one").unwrap();
        let dir_as_target = dir.path().join("sub");
        fs::create_dir(&dir_as_target).unwrap();
        fs::write(dir_as_target.join("keep"), b"keep").unwrap();
        assert!(write_atomic(&dir_as_target, b"x").is_err());
        assert_eq!(fs::read(dir_as_target.join("keep")).unwrap(), b"keep");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn private_dir_refuses_open_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("open");
        fs::create_dir(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        let error = ensure_private_dir(&path).unwrap_err();
        assert!(error.to_string().contains("other users"), "{error}");
    }

    #[test]
    fn private_dir_refuses_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file");
        fs::write(&path, b"").unwrap();
        let error = ensure_private_dir(&path).unwrap_err();
        assert!(error.to_string().contains("not a directory"), "{error}");
    }

    #[test]
    fn private_dir_refuses_other_owners() {
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let error = check_private_dir(Path::new("/")).unwrap_err();
        assert!(error.to_string().contains("owned by uid"), "{error}");
    }
}
