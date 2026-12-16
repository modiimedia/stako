use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::fsutil;
use crate::names;

pub const MAX_SOCKET_PATH_BYTES: usize = 103;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    root: PathBuf,
    socket_dir: PathBuf,
}

struct Vars {
    stako_home: Option<OsString>,
    home: Option<OsString>,
    xdg_runtime_dir: Option<OsString>,
    uid: u32,
}

fn non_empty(value: Option<OsString>) -> Option<OsString> {
    value.filter(|value| !value.is_empty())
}

fn short_hash(bytes: &[u8]) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{:08x}", (hash >> 32) ^ (hash & 0xffff_ffff))
}

impl Paths {
    pub fn from_env() -> Result<Self> {
        Self::from_vars(Vars {
            stako_home: non_empty(std::env::var_os("STAKO_HOME")),
            home: non_empty(std::env::var_os("HOME")),
            xdg_runtime_dir: non_empty(std::env::var_os("XDG_RUNTIME_DIR")),
            uid: unsafe { libc::geteuid() },
        })
    }

    pub fn for_root(root: impl Into<PathBuf>) -> Result<Self> {
        Self::from_vars(Vars {
            stako_home: Some(root.into().into_os_string()),
            home: None,
            xdg_runtime_dir: non_empty(std::env::var_os("XDG_RUNTIME_DIR")),
            uid: unsafe { libc::geteuid() },
        })
    }

    pub fn with_socket_dir(root: impl Into<PathBuf>, socket_dir: impl Into<PathBuf>) -> Self {
        Paths {
            root: root.into(),
            socket_dir: socket_dir.into(),
        }
    }

    fn from_vars(vars: Vars) -> Result<Self> {
        let (root, hash) = match &vars.stako_home {
            Some(home) => {
                let root = std::path::absolute(Path::new(home))
                    .map_err(|error| Error::io("resolving STAKO_HOME", Path::new(home), error))?;
                let hash = short_hash(root.as_os_str().as_bytes());
                (root, Some(hash))
            }
            None => {
                let home = vars.home.as_ref().ok_or(Error::HomeNotSet(
                    "neither STAKO_HOME nor HOME is set; set STAKO_HOME to choose where stako keeps its state",
                ))?;
                (PathBuf::from(home).join(".local/state/stako"), None)
            }
        };
        let socket_dir = socket_dir_for(vars.xdg_runtime_dir.as_deref(), vars.uid, hash);
        Ok(Paths { root, socket_dir })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn registry_path(&self) -> PathBuf {
        self.root.join("registry.json")
    }

    pub fn registry_lock_path(&self) -> PathBuf {
        self.root.join("registry.lock")
    }

    pub fn stacks_dir(&self) -> PathBuf {
        self.root.join("stacks")
    }

    pub fn stack_dir(&self, id: &str) -> Result<PathBuf> {
        check_stack_id(id)?;
        Ok(self.stacks_dir().join(id))
    }

    pub fn supervisor_lock_path(&self, id: &str) -> Result<PathBuf> {
        Ok(self.stack_dir(id)?.join("supervisor.lock"))
    }

    pub fn processes_path(&self, id: &str) -> Result<PathBuf> {
        Ok(self.stack_dir(id)?.join("processes.json"))
    }

    pub fn activity_path(&self, id: &str) -> Result<PathBuf> {
        Ok(self.stack_dir(id)?.join("last_activity"))
    }

    pub fn artifacts_dir(&self, id: &str) -> Result<PathBuf> {
        Ok(self.stack_dir(id)?.join("artifacts"))
    }

    pub fn artifacts_lock_path(&self, id: &str) -> Result<PathBuf> {
        Ok(self.stack_dir(id)?.join("artifacts.lock"))
    }

    pub fn socket_dir(&self) -> &Path {
        &self.socket_dir
    }

    pub fn socket_path(&self, id: &str) -> Result<PathBuf> {
        check_stack_id(id)?;
        let path = self.socket_dir.join(format!("{id}.sock"));
        let len = path.as_os_str().len();
        if len > MAX_SOCKET_PATH_BYTES {
            return Err(Error::SocketPathTooLong { path, len });
        }
        Ok(path)
    }

    pub fn ensure_root(&self) -> Result<()> {
        fsutil::create_dir_all_private(&self.root)?;
        fsutil::create_dir_all_private(&self.stacks_dir())
    }

    pub fn ensure_socket_dir(&self) -> Result<&Path> {
        fsutil::ensure_private_dir(&self.socket_dir)?;
        Ok(&self.socket_dir)
    }
}

pub(crate) fn check_stack_id(id: &str) -> Result<()> {
    if names::is_valid_stack_id(id) {
        Ok(())
    } else {
        Err(Error::InvalidStackId(id.to_string()))
    }
}

fn socket_dir_for(xdg_runtime_dir: Option<&OsStr>, uid: u32, hash: Option<String>) -> PathBuf {
    let suffix = hash.map(|hash| format!("-{hash}")).unwrap_or_default();
    let xdg = xdg_runtime_dir
        .map(Path::new)
        .filter(|path| path.is_absolute());
    match xdg {
        Some(dir) if cfg!(target_os = "linux") => dir.join(format!("stako{suffix}")),
        _ => PathBuf::from(format!("/tmp/stako-{uid}{suffix}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars(stako_home: Option<&str>, xdg: Option<&str>) -> Vars {
        Vars {
            stako_home: stako_home.map(OsString::from),
            home: Some(OsString::from("/home/someone")),
            xdg_runtime_dir: xdg.map(OsString::from),
            uid: 1234,
        }
    }

    #[test]
    fn default_root_is_under_home() {
        let paths = Paths::from_vars(vars(None, None)).unwrap();
        assert_eq!(paths.root(), Path::new("/home/someone/.local/state/stako"));
        assert_eq!(paths.socket_dir(), Path::new("/tmp/stako-1234"));
        assert_eq!(
            paths.supervisor_lock_path("abcd1234").unwrap(),
            Path::new("/home/someone/.local/state/stako/stacks/abcd1234/supervisor.lock")
        );
    }

    #[test]
    fn stako_home_adds_a_hash_to_the_socket_dir() {
        let one = Paths::from_vars(vars(Some("/srv/one"), None)).unwrap();
        let two = Paths::from_vars(vars(Some("/srv/two"), None)).unwrap();
        assert_eq!(one.root(), Path::new("/srv/one"));
        let name = one.socket_dir().to_str().unwrap();
        assert!(name.starts_with("/tmp/stako-1234-"), "{name}");
        assert_eq!(name.len(), "/tmp/stako-1234-".len() + 8);
        assert_ne!(one.socket_dir(), two.socket_dir());
        assert_eq!(
            one.socket_dir(),
            Paths::from_vars(vars(Some("/srv/one"), None))
                .unwrap()
                .socket_dir()
        );
    }

    #[test]
    fn xdg_runtime_dir_is_used_on_linux_only() {
        let paths = Paths::from_vars(vars(None, Some("/run/user/1234"))).unwrap();
        if cfg!(target_os = "linux") {
            assert_eq!(paths.socket_dir(), Path::new("/run/user/1234/stako"));
        } else {
            assert_eq!(paths.socket_dir(), Path::new("/tmp/stako-1234"));
        }
        let relative = Paths::from_vars(vars(None, Some("relative"))).unwrap();
        assert_eq!(relative.socket_dir(), Path::new("/tmp/stako-1234"));
    }

    #[test]
    fn socket_paths_stay_under_104_bytes() {
        let paths = Paths::with_socket_dir("/srv", "/tmp/stako-1000");
        assert_eq!(
            paths.socket_path("abcd1234").unwrap(),
            Path::new("/tmp/stako-1000/abcd1234.sock")
        );
        let long = Paths::with_socket_dir("/srv", format!("/tmp/{}", "x".repeat(90)));
        assert!(matches!(
            long.socket_path("abcd1234"),
            Err(Error::SocketPathTooLong { .. })
        ));
    }

    #[test]
    fn ids_are_checked_before_building_paths() {
        let paths = Paths::with_socket_dir("/srv", "/tmp/stako-1000");
        for id in ["..", "../x", "/etc", "ABCD1234", "abcd123", "abcd/123"] {
            assert!(matches!(paths.stack_dir(id), Err(Error::InvalidStackId(_))));
            assert!(paths.socket_path(id).is_err());
        }
    }

    #[test]
    fn missing_home_is_an_error() {
        let result = Paths::from_vars(Vars {
            stako_home: None,
            home: None,
            xdg_runtime_dir: None,
            uid: 1,
        });
        assert!(matches!(result, Err(Error::HomeNotSet(_))));
    }

    #[test]
    fn ensure_socket_dir_creates_a_private_dir() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::with_socket_dir(dir.path(), dir.path().join("sock"));
        paths.ensure_socket_dir().unwrap();
        paths.ensure_socket_dir().unwrap();
    }
}
