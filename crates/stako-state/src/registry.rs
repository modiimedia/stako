use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::fsutil;
use crate::paths::Paths;

pub const REGISTRY_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeasedPort {
    pub service: String,
    pub name: String,
    pub port: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackEntry {
    pub id: String,
    pub name: String,
    pub manifest_name: String,
    pub manifest_path: PathBuf,
    pub source_dir: PathBuf,
    pub profile: Option<String>,
    pub ports: Vec<LeasedPort>,
    pub default_ports: bool,
    pub compose_project: String,
    pub compose_files: Vec<PathBuf>,
    pub compose_command: Option<Vec<String>>,
    pub owner: String,
    pub labels: BTreeMap<String, String>,
    pub created_at: String,
}

impl StackEntry {
    pub fn compose_project_for(id: &str) -> String {
        format!("stako-{id}")
    }

    pub fn created_at_time(&self) -> Option<std::time::SystemTime> {
        humantime::parse_rfc3339(&self.created_at).ok()
    }

    pub fn port(&self, service: &str, name: &str) -> Option<u16> {
        self.ports
            .iter()
            .find(|port| port.service == service && port.name == name)
            .map(|port| port.port)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Registry {
    pub version: u32,
    pub stacks: Vec<StackEntry>,
}

impl Default for Registry {
    fn default() -> Self {
        Registry {
            version: REGISTRY_VERSION,
            stacks: Vec::new(),
        }
    }
}

impl Registry {
    pub fn load(paths: &Paths) -> Result<Self> {
        let lock_path = paths.registry_lock_path();
        let file = match File::open(&lock_path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(Registry::default());
            }
            Err(error) => return Err(Error::io("opening", lock_path, error)),
        };
        file.lock_shared()
            .map_err(|error| Error::io("locking", &lock_path, error))?;
        Self::read_unlocked(paths)
    }

    pub fn lock(paths: &Paths) -> Result<RegistryGuard> {
        paths.ensure_root()?;
        let lock_path = paths.registry_lock_path();
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&lock_path)
            .map_err(|error| Error::io("opening", &lock_path, error))?;
        file.lock()
            .map_err(|error| Error::io("locking", &lock_path, error))?;
        let registry = Self::read_unlocked(paths)?;
        Ok(RegistryGuard {
            _lock: file,
            paths: paths.clone(),
            registry,
        })
    }

    fn read_unlocked(paths: &Paths) -> Result<Self> {
        let path = paths.registry_path();
        let Some(bytes) = fsutil::read_optional(&path)? else {
            return Ok(Registry::default());
        };
        let registry: Registry =
            serde_json::from_slice(&bytes).map_err(|source| Error::Corrupt {
                path: path.clone(),
                source,
            })?;
        if registry.version != REGISTRY_VERSION {
            return Err(Error::UnsupportedVersion {
                path,
                version: registry.version,
            });
        }
        Ok(registry)
    }

    pub fn by_id(&self, id: &str) -> Option<&StackEntry> {
        self.stacks.iter().find(|stack| stack.id == id)
    }

    pub fn by_name(&self, name: &str) -> Option<&StackEntry> {
        self.stacks.iter().find(|stack| stack.name == name)
    }

    pub fn holder_of(&self, port: u16) -> Option<&StackEntry> {
        self.stacks
            .iter()
            .find(|stack| stack.ports.iter().any(|leased| leased.port == port))
    }

    pub fn held_ports(&self) -> impl Iterator<Item = (u16, &StackEntry)> {
        self.stacks
            .iter()
            .flat_map(|stack| stack.ports.iter().map(move |leased| (leased.port, stack)))
    }
}

pub struct RegistryGuard {
    _lock: File,
    paths: Paths,
    registry: Registry,
}

impl RegistryGuard {
    pub fn paths(&self) -> &Paths {
        &self.paths
    }

    pub fn registry(&self) -> &Registry {
        &self.registry
    }

    pub fn registry_mut(&mut self) -> &mut Registry {
        &mut self.registry
    }

    pub fn save(&self) -> Result<()> {
        let mut bytes = serde_json::to_vec_pretty(&self.registry)
            .expect("the registry always serializes to JSON");
        bytes.push(b'\n');
        fsutil::write_atomic(&self.paths.registry_path(), &bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn entry(id: &str, name: &str, ports: &[u16]) -> StackEntry {
        StackEntry {
            id: id.to_string(),
            name: name.to_string(),
            manifest_name: "shop".to_string(),
            manifest_path: PathBuf::from("/src/stako.yaml"),
            source_dir: PathBuf::from("/src"),
            profile: None,
            ports: ports
                .iter()
                .map(|port| LeasedPort {
                    service: "svc".to_string(),
                    name: format!("p{port}"),
                    port: *port,
                })
                .collect(),
            default_ports: false,
            compose_project: StackEntry::compose_project_for(id),
            compose_files: Vec::new(),
            compose_command: None,
            owner: "me".to_string(),
            labels: BTreeMap::new(),
            created_at: "2026-12-16T00:00:00Z".to_string(),
        }
    }

    #[test]
    fn load_without_state_is_empty_and_creates_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::for_root(dir.path().join("state")).unwrap();
        assert_eq!(Registry::load(&paths).unwrap(), Registry::default());
        assert!(!dir.path().join("state").exists());
    }

    #[test]
    fn save_and_reload() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::for_root(dir.path()).unwrap();
        let mut guard = Registry::lock(&paths).unwrap();
        guard
            .registry_mut()
            .stacks
            .push(entry("abcd1234", "one", &[20000]));
        guard.save().unwrap();
        drop(guard);
        let registry = Registry::load(&paths).unwrap();
        assert_eq!(registry.by_name("one").unwrap().id, "abcd1234");
        assert_eq!(registry.holder_of(20000).unwrap().name, "one");
        assert!(registry.holder_of(20001).is_none());
        let text = std::fs::read_to_string(paths.registry_path()).unwrap();
        for field in [
            "\"id\"",
            "\"manifest_name\"",
            "\"compose_project\": \"stako-abcd1234\"",
            "\"created_at\"",
            "\"default_ports\"",
        ] {
            assert!(text.contains(field), "{field} missing from {text}");
        }
    }

    #[test]
    fn corrupt_and_future_registries_are_errors() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::for_root(dir.path()).unwrap();
        drop(Registry::lock(&paths).unwrap());
        std::fs::write(paths.registry_path(), b"{not json").unwrap();
        assert!(matches!(Registry::load(&paths), Err(Error::Corrupt { .. })));
        std::fs::write(paths.registry_path(), br#"{"version": 99, "stacks": []}"#).unwrap();
        assert!(matches!(
            Registry::load(&paths),
            Err(Error::UnsupportedVersion { version: 99, .. })
        ));
    }
}
