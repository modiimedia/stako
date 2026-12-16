use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd, RawFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::PathBuf;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::fsutil;
use crate::names;
use crate::paths::Paths;
use crate::ports::{self, PortPlan, PortRequest};
use crate::registry::{Registry, RegistryGuard, StackEntry};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StackState {
    Starting,
    Running,
    Degraded,
    Stopping,
    Crashed,
}

impl StackState {
    pub fn as_str(self) -> &'static str {
        match self {
            StackState::Starting => "starting",
            StackState::Running => "running",
            StackState::Degraded => "degraded",
            StackState::Stopping => "stopping",
            StackState::Crashed => "crashed",
        }
    }
}

impl fmt::Display for StackState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Liveness {
    Alive,
    Crashed,
}

#[derive(Debug)]
pub struct SupervisorLock {
    file: File,
    id: String,
}

pub fn set_inheritable(fd: BorrowedFd<'_>, inheritable: bool) -> io::Result<()> {
    let raw = fd.as_raw_fd();
    let flags = unsafe { libc::fcntl(raw, libc::F_GETFD) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    let flags = if inheritable {
        flags & !libc::FD_CLOEXEC
    } else {
        flags | libc::FD_CLOEXEC
    };
    if unsafe { libc::fcntl(raw, libc::F_SETFD, flags) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

impl SupervisorLock {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn set_inheritable(&self, inheritable: bool) -> io::Result<()> {
        set_inheritable(self.file.as_fd(), inheritable)
    }

    pub fn into_owned_fd(self) -> OwnedFd {
        OwnedFd::from(self.file)
    }

    pub fn adopt(paths: &Paths, id: &str, fd: OwnedFd) -> Result<Self> {
        let raw = fd.as_raw_fd();
        let file = File::from(fd);
        let lock_path = paths.supervisor_lock_path(id);
        let expected =
            fs::metadata(&lock_path).map_err(|error| Error::io("inspecting", &lock_path, error))?;
        let actual = file
            .metadata()
            .map_err(|error| Error::io("inspecting inherited lock for", &lock_path, error))?;
        if expected.dev() != actual.dev() || expected.ino() != actual.ino() {
            return Err(Error::NotSupervisorLock {
                fd: raw,
                id: id.to_string(),
            });
        }
        set_inheritable(file.as_fd(), false)
            .map_err(|error| Error::io("setting close-on-exec on", &lock_path, error))?;
        match file.try_lock() {
            Ok(()) => Ok(SupervisorLock {
                file,
                id: id.to_string(),
            }),
            Err(TryLockError::WouldBlock) => Err(Error::StackLocked(id.to_string())),
            Err(TryLockError::Error(error)) => Err(Error::io("locking", &lock_path, error)),
        }
    }

    fn take(paths: &Paths, id: &str) -> Result<Option<Self>> {
        let lock_path = paths.supervisor_lock_path(id);
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&lock_path)
            .map_err(|error| Error::io("opening", &lock_path, error))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(SupervisorLock {
                file,
                id: id.to_string(),
            })),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(error)) => Err(Error::io("locking", &lock_path, error)),
        }
    }
}

impl AsFd for SupervisorLock {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.file.as_fd()
    }
}

impl AsRawFd for SupervisorLock {
    fn as_raw_fd(&self) -> RawFd {
        self.file.as_raw_fd()
    }
}

pub fn liveness(paths: &Paths, id: &str) -> Result<Liveness> {
    let lock_path = paths.supervisor_lock_path(id);
    let file = match File::open(&lock_path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Liveness::Crashed),
        Err(error) => return Err(Error::io("opening", &lock_path, error)),
    };
    match file.try_lock() {
        Ok(()) => Ok(Liveness::Crashed),
        Err(TryLockError::WouldBlock) => Ok(Liveness::Alive),
        Err(TryLockError::Error(error)) => Err(Error::io("checking lock", &lock_path, error)),
    }
}

pub fn is_crashed(paths: &Paths, id: &str) -> Result<bool> {
    Ok(liveness(paths, id)? == Liveness::Crashed)
}

pub fn try_lock_supervisor(paths: &Paths, id: &str) -> Result<Option<SupervisorLock>> {
    fsutil::create_dir_all_private(&paths.stack_dir(id))?;
    SupervisorLock::take(paths, id)
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NewStack {
    pub name: Option<String>,
    pub manifest_name: String,
    pub manifest_path: PathBuf,
    pub source_dir: PathBuf,
    pub profile: Option<String>,
    pub port_requests: Vec<PortRequest>,
    pub default_ports: bool,
    pub compose_files: Vec<PathBuf>,
    pub compose_command: Option<Vec<String>>,
    pub owner: String,
    pub labels: BTreeMap<String, String>,
}

#[derive(Debug)]
pub struct CreatedStack {
    pub entry: StackEntry,
    pub lock: SupervisorLock,
}

pub fn check_name_available(paths: &Paths, name: &str) -> Result<()> {
    names::validate_name(name)?;
    ensure_name_free(&Registry::load(paths)?, name)
}

fn ensure_name_free(registry: &Registry, name: &str) -> Result<()> {
    match registry.by_name(name) {
        Some(holder) => Err(Error::NameTaken {
            name: name.to_string(),
            holder_id: holder.id.clone(),
        }),
        None => Ok(()),
    }
}

fn pick_name(registry: &Registry, requested: Option<&str>, manifest_name: &str) -> Result<String> {
    if let Some(name) = requested {
        names::validate_name(name)?;
        ensure_name_free(registry, name)?;
        return Ok(name.to_string());
    }
    loop {
        let name = names::generate_name(manifest_name);
        if registry.by_name(&name).is_none() {
            return Ok(name);
        }
    }
}

fn pick_id(guard: &RegistryGuard) -> String {
    loop {
        let id = names::generate_stack_id();
        if guard.registry().by_id(&id).is_none() && !guard.paths().stack_dir(&id).exists() {
            return id;
        }
    }
}

pub fn create_stack(paths: &Paths, plan: &PortPlan, new: NewStack) -> Result<CreatedStack> {
    let mut guard = Registry::lock(paths)?;
    let name = pick_name(guard.registry(), new.name.as_deref(), &new.manifest_name)?;
    let ports = ports::lease_ports(
        guard.registry(),
        plan,
        &new.port_requests,
        new.default_ports,
    )?;
    let id = pick_id(&guard);
    let entry = StackEntry {
        compose_project: StackEntry::compose_project_for(&id),
        id: id.clone(),
        name,
        manifest_name: new.manifest_name,
        manifest_path: new.manifest_path,
        source_dir: new.source_dir,
        profile: new.profile,
        ports,
        default_ports: new.default_ports,
        compose_files: new.compose_files,
        compose_command: new.compose_command,
        owner: new.owner,
        labels: new.labels,
        created_at: humantime::format_rfc3339_seconds(SystemTime::now()).to_string(),
    };
    guard.registry_mut().stacks.push(entry.clone());
    guard.save()?;
    match create_stack_dir(paths, &id) {
        Ok(lock) => Ok(CreatedStack { entry, lock }),
        Err(error) => {
            let _ = fs::remove_dir_all(paths.stack_dir(&id));
            guard.registry_mut().stacks.retain(|stack| stack.id != id);
            guard.save()?;
            Err(error)
        }
    }
}

fn create_stack_dir(paths: &Paths, id: &str) -> Result<SupervisorLock> {
    fsutil::create_dir_all_private(&paths.stack_dir(id))?;
    SupervisorLock::take(paths, id)?.ok_or_else(|| Error::StackLocked(id.to_string()))
}

pub fn remove_stack(paths: &Paths, id: &str) -> Result<StackEntry> {
    let mut guard = Registry::lock(paths)?;
    let Some(position) = guard
        .registry()
        .stacks
        .iter()
        .position(|stack| stack.id == id)
    else {
        return Err(Error::StackNotFound(id.to_string()));
    };
    remove_dir_with_retries(&paths.stack_dir(id))?;
    let entry = guard.registry_mut().stacks.remove(position);
    guard.save()?;
    Ok(entry)
}

fn remove_dir_with_retries(dir: &std::path::Path) -> Result<()> {
    let mut attempts = 0;
    loop {
        match fs::remove_dir_all(dir) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) if attempts < 5 && error.kind() == io::ErrorKind::DirectoryNotEmpty => {
                attempts += 1;
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Err(error) => return Err(Error::io("removing", dir, error)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::PortRange;

    fn plan(start: u16) -> PortPlan {
        PortPlan::new(PortRange::new(start, start + 999).unwrap(), &[], None)
    }

    fn new_stack(name: Option<&str>) -> NewStack {
        NewStack {
            name: name.map(str::to_string),
            manifest_name: "shop".to_string(),
            manifest_path: PathBuf::from("/src/stako.yaml"),
            source_dir: PathBuf::from("/src"),
            port_requests: vec![
                PortRequest::new("api", "http", 8080),
                PortRequest::new("db", "port", 5432),
            ],
            owner: "me".to_string(),
            ..NewStack::default()
        }
    }

    #[test]
    fn creates_and_removes_a_stack() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::for_root(dir.path()).unwrap();
        let created = create_stack(&paths, &plan(23000), new_stack(Some("shop-one"))).unwrap();
        let entry = &created.entry;
        assert!(names::is_valid_stack_id(&entry.id));
        assert_eq!(entry.compose_project, format!("stako-{}", entry.id));
        assert_eq!(entry.ports.len(), 2);
        assert_eq!(entry.ports[1].port, entry.ports[0].port + 1);
        assert!(entry.created_at_time().is_some());
        assert!(paths.stack_dir(&entry.id).is_dir());
        assert_eq!(liveness(&paths, &entry.id).unwrap(), Liveness::Alive);
        assert_eq!(created.lock.id(), entry.id);
        let id = entry.id.clone();
        drop(created);
        assert!(is_crashed(&paths, &id).unwrap());
        let removed = remove_stack(&paths, &id).unwrap();
        assert_eq!(removed.name, "shop-one");
        assert!(!paths.stack_dir(&id).exists());
        assert!(Registry::load(&paths).unwrap().stacks.is_empty());
        assert!(matches!(
            remove_stack(&paths, &id),
            Err(Error::StackNotFound(_))
        ));
    }

    #[test]
    fn names_are_unique_and_validated() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::for_root(dir.path()).unwrap();
        let first = create_stack(&paths, &plan(23000), new_stack(Some("taken"))).unwrap();
        drop(first.lock);
        let error = create_stack(&paths, &plan(23000), new_stack(Some("taken"))).unwrap_err();
        match &error {
            Error::NameTaken { holder_id, .. } => assert_eq!(holder_id, &first.entry.id),
            other => panic!("unexpected {other}"),
        }
        assert!(error.to_string().contains(&first.entry.id));
        assert!(matches!(
            check_name_available(&paths, "taken"),
            Err(Error::NameTaken { .. })
        ));
        assert!(matches!(
            create_stack(&paths, &plan(23000), new_stack(Some("logs"))),
            Err(Error::InvalidName { .. })
        ));
        check_name_available(&paths, "free").unwrap();
        let generated = create_stack(&paths, &plan(23000), new_stack(None)).unwrap();
        assert!(generated.entry.name.starts_with("shop-"));
        assert_eq!(Registry::load(&paths).unwrap().stacks.len(), 2);
    }

    #[test]
    fn stacks_get_disjoint_blocks() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::for_root(dir.path()).unwrap();
        let one = create_stack(&paths, &plan(24000), new_stack(None)).unwrap();
        let two = create_stack(&paths, &plan(24000), new_stack(None)).unwrap();
        let first = one.entry.ports[0].port;
        let second = two.entry.ports[0].port;
        assert_eq!(first % 100, 0);
        assert_eq!(second % 100, 0);
        assert_ne!(first / 100, second / 100);
    }

    #[test]
    fn adopt_checks_the_file_and_keeps_the_lock() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::for_root(dir.path()).unwrap();
        let created = create_stack(&paths, &plan(25000), new_stack(None)).unwrap();
        let id = created.entry.id.clone();
        created.lock.set_inheritable(true).unwrap();
        let flags = unsafe { libc::fcntl(created.lock.as_raw_fd(), libc::F_GETFD) };
        assert_eq!(flags & libc::FD_CLOEXEC, 0);
        let fd = created.lock.into_owned_fd();
        let adopted = SupervisorLock::adopt(&paths, &id, fd).unwrap();
        let flags = unsafe { libc::fcntl(adopted.as_raw_fd(), libc::F_GETFD) };
        assert_ne!(flags & libc::FD_CLOEXEC, 0);
        assert_eq!(liveness(&paths, &id).unwrap(), Liveness::Alive);

        let other = File::open(paths.registry_path()).unwrap();
        assert!(matches!(
            SupervisorLock::adopt(&paths, &id, OwnedFd::from(other)),
            Err(Error::NotSupervisorLock { .. })
        ));
        drop(adopted);
        assert_eq!(liveness(&paths, &id).unwrap(), Liveness::Crashed);
    }

    #[test]
    fn liveness_check_does_not_release_the_holder() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::for_root(dir.path()).unwrap();
        let created = create_stack(&paths, &plan(26000), new_stack(None)).unwrap();
        let id = &created.entry.id;
        for _ in 0..3 {
            assert_eq!(liveness(&paths, id).unwrap(), Liveness::Alive);
        }
        assert!(try_lock_supervisor(&paths, id).unwrap().is_none());
        drop(created.lock);
        let taken = try_lock_supervisor(&paths, id).unwrap();
        assert!(taken.is_some());
        assert_eq!(liveness(&paths, id).unwrap(), Liveness::Alive);
    }

    #[test]
    fn missing_stack_dir_is_crashed() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::for_root(dir.path()).unwrap();
        assert_eq!(liveness(&paths, "abcd1234").unwrap(), Liveness::Crashed);
    }

    #[test]
    fn state_names() {
        assert_eq!(
            serde_json::to_string(&StackState::Degraded).unwrap(),
            "\"degraded\""
        );
        assert_eq!(StackState::Crashed.to_string(), "crashed");
    }
}
