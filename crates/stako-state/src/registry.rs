use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::unix::fs::OpenOptionsExt;

use arri::Arri;

use crate::error::{Error, Result};
use crate::names;
use crate::paths::Paths;
use crate::versioned;

pub const REGISTRY_VERSION: u32 = 1;

#[derive(Arri, Debug, Clone, PartialEq, Eq)]
#[arri(strict)]
pub struct LeasedPort {
    pub service: String,
    pub name: String,
    pub port: u16,
}

#[derive(Arri, Debug, Clone, PartialEq, Eq)]
#[arri(strict)]
pub struct StackEntry {
    pub id: String,
    pub name: String,
    pub manifest_name: String,
    pub manifest_path: String,
    pub source_dir: String,
    pub profile: Option<String>,
    pub ports: Vec<LeasedPort>,
    pub default_ports: bool,
    pub compose_project: String,
    pub compose_files: Vec<String>,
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

#[derive(Arri, Debug, Clone, PartialEq, Eq)]
#[arri(strict)]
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
        let _lock = match File::open(&lock_path) {
            Ok(file) => {
                file.lock_shared()
                    .map_err(|error| Error::io("locking", &lock_path, error))?;
                Some(file)
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(Error::io("opening", lock_path, error)),
        };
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
        let Some(registry) = versioned::read::<Registry>(&path, REGISTRY_VERSION)? else {
            return Ok(Registry::default());
        };
        if let Some(bad) = registry
            .stacks
            .iter()
            .find(|stack| !names::is_valid_stack_id(&stack.id))
        {
            return Err(Error::Corrupt {
                path,
                message: format!("{:?} is not a valid stack id", bad.id),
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
        versioned::write(&self.paths.registry_path(), &self.registry)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str, name: &str, ports: &[u16]) -> StackEntry {
        StackEntry {
            id: id.to_string(),
            name: name.to_string(),
            manifest_name: "shop".to_string(),
            manifest_path: "/src/stako.yaml".to_string(),
            source_dir: "/src".to_string(),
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
        let mut first = entry("abcd1234", "one", &[20000]);
        first.profile = Some("test".to_string());
        first
            .labels
            .insert("purpose".to_string(), "review".to_string());
        guard.registry_mut().stacks.push(first);
        guard.save().unwrap();
        drop(guard);
        let registry = Registry::load(&paths).unwrap();
        assert_eq!(registry.by_name("one").unwrap().id, "abcd1234");
        assert_eq!(
            registry.by_name("one").unwrap().profile.as_deref(),
            Some("test")
        );
        assert_eq!(registry.holder_of(20000).unwrap().name, "one");
        assert!(registry.holder_of(20001).is_none());
        let text = std::fs::read_to_string(paths.registry_path()).unwrap();
        for field in [
            "\"id\":\"abcd1234\"",
            "\"manifest_name\"",
            "\"compose_project\":\"stako-abcd1234\"",
            "\"created_at\"",
            "\"default_ports\":false",
            "\"labels\":{\"purpose\":\"review\"}",
        ] {
            assert!(text.contains(field), "{field} missing from {text}");
        }
    }

    #[test]
    fn corrupt_registries_are_errors() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::for_root(dir.path()).unwrap();
        drop(Registry::lock(&paths).unwrap());
        for text in [
            "{not json",
            r#"{"stacks": []}"#,
            r#"{"version": "1", "stacks": []}"#,
            r#"{"version": 1, "stacks": [], "extra": true}"#,
        ] {
            std::fs::write(paths.registry_path(), text).unwrap();
            assert!(
                matches!(Registry::load(&paths), Err(Error::Corrupt { .. })),
                "{text}"
            );
        }
    }

    #[test]
    fn future_versions_are_refused_before_decoding_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::for_root(dir.path()).unwrap();
        drop(Registry::lock(&paths).unwrap());
        std::fs::write(
            paths.registry_path(),
            br#"{"version": 2, "stacks": {"renamed": [1, 2]}, "new_field": null}"#,
        )
        .unwrap();
        let error = Registry::load(&paths).unwrap_err();
        assert!(
            matches!(error, Error::UnsupportedVersion { version: 2, .. }),
            "{error}"
        );
    }

    #[test]
    fn invalid_ids_are_corrupt() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::for_root(dir.path()).unwrap();
        let mut guard = Registry::lock(&paths).unwrap();
        guard.registry_mut().stacks.push(entry("..", "bad", &[]));
        guard.save().unwrap();
        drop(guard);
        let error = Registry::load(&paths).unwrap_err();
        assert!(matches!(error, Error::Corrupt { .. }), "{error}");
    }

    #[test]
    fn reads_the_registry_even_without_its_lock_file() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::for_root(dir.path()).unwrap();
        let mut guard = Registry::lock(&paths).unwrap();
        guard
            .registry_mut()
            .stacks
            .push(entry("abcd1234", "one", &[20000]));
        guard.save().unwrap();
        drop(guard);
        std::fs::remove_file(paths.registry_lock_path()).unwrap();
        assert_eq!(Registry::load(&paths).unwrap().stacks.len(), 1);
        assert!(!paths.registry_lock_path().exists());
    }
}
