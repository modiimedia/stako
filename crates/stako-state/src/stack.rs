use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, File, Metadata, OpenOptions, TryLockError};
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd, RawFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use arri::Arri;

use crate::error::{Error, Result};
use crate::fsutil;
use crate::names;
use crate::paths::Paths;
use crate::ports::{self, PortPlan, PortRequest};
use crate::registry::{Registry, RegistryGuard, StackEntry};

#[derive(Arri, Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[arri(rename_all = "lowercase")]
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

fn same_file(a: &Metadata, b: &Metadata) -> bool {
    a.dev() == b.dev() && a.ino() == b.ino()
}

pub(crate) fn still_at_path(file: &File, path: &Path) -> Result<bool> {
    let open = file
        .metadata()
        .map_err(|error| Error::io("inspecting", path, error))?;
    match fs::symlink_metadata(path) {
        Ok(on_disk) => Ok(same_file(&open, &on_disk)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(Error::io("inspecting", path, error)),
    }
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
        let lock_path = paths.supervisor_lock_path(id)?;
        let raw = fd.as_raw_fd();
        let file = File::from(fd);
        if !still_at_path(&file, &lock_path)? {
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
        let lock_path = paths.supervisor_lock_path(id)?;
        for _ in 0..3 {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .open(&lock_path)
                .map_err(|error| Error::io("opening", &lock_path, error))?;
            match file.try_lock() {
                Ok(()) => {}
                Err(TryLockError::WouldBlock) => return Ok(None),
                Err(TryLockError::Error(error)) => {
                    return Err(Error::io("locking", &lock_path, error));
                }
            }
            if still_at_path(&file, &lock_path)? {
                return Ok(Some(SupervisorLock {
                    file,
                    id: id.to_string(),
                }));
            }
        }
        Err(Error::io(
            "locking",
            &lock_path,
            io::Error::other("the lock file kept being replaced while it was locked"),
        ))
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
    let lock_path = paths.supervisor_lock_path(id)?;
    let file = match File::open(&lock_path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Liveness::Crashed),
        Err(error) => return Err(Error::io("opening", &lock_path, error)),
    };
    match file.try_lock_shared() {
        Ok(()) => Ok(Liveness::Crashed),
        Err(TryLockError::WouldBlock) => Ok(Liveness::Alive),
        Err(TryLockError::Error(error)) => Err(Error::io("checking lock", &lock_path, error)),
    }
}

pub fn is_crashed(paths: &Paths, id: &str) -> Result<bool> {
    Ok(liveness(paths, id)? == Liveness::Crashed)
}

pub fn try_lock_supervisor(paths: &Paths, id: &str) -> Result<Option<SupervisorLock>> {
    let stack_dir = paths.stack_dir(id)?;
    let guard = Registry::lock(paths)?;
    if guard.registry().by_id(id).is_none() {
        return Err(Error::StackNotFound(id.to_string()));
    }
    fsutil::create_dir_all_private(&stack_dir)?;
    let lock = SupervisorLock::take(paths, id);
    drop(guard);
    lock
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
    match registry.by_name(name).or_else(|| registry.by_id(name)) {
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
        if ensure_name_free(registry, &name).is_ok() {
            return Ok(name);
        }
    }
}

fn pick_id(guard: &RegistryGuard) -> Result<String> {
    loop {
        let id = names::generate_stack_id();
        if guard.registry().by_id(&id).is_none()
            && guard.registry().by_name(&id).is_none()
            && !guard.paths().stack_dir(&id)?.exists()
        {
            return Ok(id);
        }
    }
}

fn path_string(field: &'static str, path: PathBuf) -> Result<String> {
    path.into_os_string()
        .into_string()
        .map_err(|raw| Error::NonUtf8Path {
            field,
            path: PathBuf::from(raw),
        })
}

pub fn create_stack(paths: &Paths, plan: &PortPlan, new: NewStack) -> Result<CreatedStack> {
    let manifest_path = path_string("manifest_path", new.manifest_path)?;
    let source_dir = path_string("source_dir", new.source_dir)?;
    let compose_files = new
        .compose_files
        .into_iter()
        .map(|path| path_string("compose_files", path))
        .collect::<Result<Vec<_>>>()?;

    let mut guard = Registry::lock(paths)?;
    let name = pick_name(guard.registry(), new.name.as_deref(), &new.manifest_name)?;
    let ports = ports::lease_ports(
        guard.registry(),
        plan,
        &new.port_requests,
        new.default_ports,
    )?;
    let id = pick_id(&guard)?;
    let entry = StackEntry {
        compose_project: StackEntry::compose_project_for(&id),
        id: id.clone(),
        name,
        manifest_name: new.manifest_name,
        manifest_path,
        source_dir,
        profile: new.profile,
        ports,
        default_ports: new.default_ports,
        compose_files,
        compose_command: new.compose_command,
        owner: new.owner,
        labels: new.labels,
        created_at: humantime::format_rfc3339_seconds(SystemTime::now()).to_string(),
    };
    let stack_dir = paths.stack_dir(&id)?;
    let lock = match create_stack_dir(paths, &id) {
        Ok(lock) => lock,
        Err(error) => {
            let _ = fs::remove_dir_all(&stack_dir);
            return Err(error);
        }
    };
    guard.registry_mut().stacks.push(entry.clone());
    if let Err(error) = guard.save() {
        guard.registry_mut().stacks.pop();
        drop(lock);
        let _ = fs::remove_dir_all(&stack_dir);
        return Err(error);
    }
    Ok(CreatedStack { entry, lock })
}

fn create_stack_dir(paths: &Paths, id: &str) -> Result<SupervisorLock> {
    fsutil::create_dir_all_private(&paths.stack_dir(id)?)?;
    SupervisorLock::take(paths, id)?.ok_or_else(|| Error::StackLocked(id.to_string()))
}

pub fn remove_stack(paths: &Paths, id: &str) -> Result<StackEntry> {
    let stack_dir = paths.stack_dir(id)?;
    let mut guard = Registry::lock(paths)?;
    let Some(position) = guard
        .registry()
        .stacks
        .iter()
        .position(|stack| stack.id == id)
    else {
        return Err(Error::StackNotFound(id.to_string()));
    };
    remove_dir_with_retries(&stack_dir)?;
    let entry = guard.registry_mut().stacks.remove(position);
    guard.save()?;
    Ok(entry)
}

fn remove_dir_with_retries(dir: &Path) -> Result<()> {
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
    use std::os::unix::ffi::OsStringExt;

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
        let _quiet = crate::test_support::no_children_spawning();
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::for_root(dir.path()).unwrap();
        let created = create_stack(&paths, &plan(23000), new_stack(Some("shop-one"))).unwrap();
        let entry = &created.entry;
        assert!(names::is_valid_stack_id(&entry.id));
        assert_eq!(entry.compose_project, format!("stako-{}", entry.id));
        assert_eq!(entry.manifest_path, "/src/stako.yaml");
        assert_eq!(entry.ports.len(), 2);
        assert_eq!(entry.ports[1].port, entry.ports[0].port + 1);
        assert!(entry.created_at_time().is_some());
        assert!(paths.stack_dir(&entry.id).unwrap().is_dir());
        assert_eq!(liveness(&paths, &entry.id).unwrap(), Liveness::Alive);
        assert_eq!(created.lock.id(), entry.id);
        let id = entry.id.clone();
        drop(created);
        assert!(is_crashed(&paths, &id).unwrap());
        let removed = remove_stack(&paths, &id).unwrap();
        assert_eq!(removed.name, "shop-one");
        assert!(!paths.stack_dir(&id).unwrap().exists());
        assert!(Registry::load(&paths).unwrap().stacks.is_empty());
        assert!(matches!(
            remove_stack(&paths, &id),
            Err(Error::StackNotFound(_))
        ));
    }

    #[test]
    fn non_utf8_paths_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::for_root(dir.path()).unwrap();
        let mut stack = new_stack(None);
        stack.source_dir = PathBuf::from(std::ffi::OsString::from_vec(b"/src/\xff".to_vec()));
        let error = create_stack(&paths, &plan(23000), stack).unwrap_err();
        assert!(
            matches!(
                error,
                Error::NonUtf8Path {
                    field: "source_dir",
                    ..
                }
            ),
            "{error}"
        );
        assert!(Registry::load(&paths).unwrap().stacks.is_empty());
    }

    #[test]
    fn a_name_cannot_be_another_stacks_id() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::for_root(dir.path()).unwrap();
        let mut id = names::generate_stack_id();
        while names::validate_name(&id).is_err() {
            id = names::generate_stack_id();
        }
        let first = create_stack(&paths, &plan(23000), new_stack(Some("first"))).unwrap();
        let first_id = first.entry.id.clone();
        drop(first.lock);
        if names::validate_name(&first_id).is_ok() {
            let error = create_stack(&paths, &plan(23000), new_stack(Some(&first_id))).unwrap_err();
            assert!(matches!(error, Error::NameTaken { .. }), "{error}");
        }
        let named = create_stack(&paths, &plan(23000), new_stack(Some(&id))).unwrap();
        drop(named.lock);
        let guard = Registry::lock(&paths).unwrap();
        for _ in 0..50 {
            assert_ne!(pick_id(&guard).unwrap(), id);
        }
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
    fn failed_save_leaves_no_directory() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::for_root(dir.path()).unwrap();
        drop(Registry::lock(&paths).unwrap());
        fs::create_dir(paths.registry_path()).unwrap();
        fs::write(paths.registry_path().join("blocker"), b"").unwrap();
        let error = create_stack(&paths, &plan(23000), new_stack(None)).unwrap_err();
        assert!(matches!(error, Error::Io { .. }), "{error}");
        assert_eq!(fs::read_dir(paths.stacks_dir()).unwrap().count(), 0);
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
        let _quiet = crate::test_support::no_children_spawning();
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
        let _quiet = crate::test_support::no_children_spawning();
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
    fn concurrent_liveness_checks_agree_on_a_crashed_stack() {
        let _quiet = crate::test_support::no_children_spawning();
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::for_root(dir.path()).unwrap();
        let created = create_stack(&paths, &plan(26000), new_stack(None)).unwrap();
        let id = created.entry.id.clone();
        drop(created.lock);
        let lock_path = paths.supervisor_lock_path(&id).unwrap();
        let checker = File::open(&lock_path).unwrap();
        checker.try_lock_shared().unwrap();
        assert_eq!(liveness(&paths, &id).unwrap(), Liveness::Crashed);
        assert!(try_lock_supervisor(&paths, &id).unwrap().is_none());
        drop(checker);
        assert!(try_lock_supervisor(&paths, &id).unwrap().is_some());
    }

    #[test]
    fn try_lock_supervisor_needs_a_registry_entry() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::for_root(dir.path()).unwrap();
        assert!(matches!(
            try_lock_supervisor(&paths, "abcd1234"),
            Err(Error::StackNotFound(_))
        ));
        assert!(!paths.stack_dir("abcd1234").unwrap().exists());
        assert!(matches!(
            try_lock_supervisor(&paths, "../../x"),
            Err(Error::InvalidStackId(_))
        ));

        let created = create_stack(&paths, &plan(26000), new_stack(None)).unwrap();
        let id = created.entry.id.clone();
        drop(created.lock);
        fs::remove_dir_all(paths.stack_dir(&id).unwrap()).unwrap();
        let lock = try_lock_supervisor(&paths, &id).unwrap().unwrap();
        remove_stack(&paths, &id).unwrap();
        drop(lock);
        assert!(!paths.stack_dir(&id).unwrap().exists());
        assert!(matches!(
            try_lock_supervisor(&paths, &id),
            Err(Error::StackNotFound(_))
        ));
        assert!(!paths.stack_dir(&id).unwrap().exists());
    }

    #[test]
    fn missing_stack_dir_is_crashed() {
        let _quiet = crate::test_support::no_children_spawning();
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::for_root(dir.path()).unwrap();
        assert_eq!(liveness(&paths, "abcd1234").unwrap(), Liveness::Crashed);
        assert!(matches!(
            liveness(&paths, ".."),
            Err(Error::InvalidStackId(_))
        ));
    }

    #[test]
    fn state_names() {
        assert_eq!(
            arri::json::to_string(&StackState::Degraded).unwrap(),
            "\"degraded\""
        );
        assert_eq!(
            arri::json::from_str::<StackState>("\"crashed\"").unwrap(),
            StackState::Crashed
        );
        assert_eq!(StackState::Crashed.to_string(), "crashed");
    }
}
