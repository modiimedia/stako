mod common;

use std::collections::HashSet;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use common::{paths, plan, range, stack, three_ports};
use stako_state::{
    Error, Liveness, PortHolder, PortRange, Registry, SupervisorLock, create_stack,
    holder_tool_available, liveness, set_inheritable,
};

const ROLE_VAR: &str = "STAKO_STATE_TEST_ROLE";
const ROOT_VAR: &str = "STAKO_STATE_TEST_ROOT";
const POOL_VAR: &str = "STAKO_STATE_TEST_POOL";
const LOCK_FD_VAR: &str = "STAKO_STATE_TEST_LOCK_FD";
const STACK_ID_VAR: &str = "STAKO_STATE_TEST_STACK_ID";
const CHILD_PREFIX: &str = "STAKO_CHILD ";

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct PidGuard(i32);

impl Drop for PidGuard {
    fn drop(&mut self) {
        unsafe { libc::kill(self.0, libc::SIGKILL) };
    }
}

fn child_command(role: &str, root: &Path, pool: &str) -> Command {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", "child_worker", "--nocapture", "--test-threads=1"])
        .env(ROLE_VAR, role)
        .env(ROOT_VAR, root)
        .env(POOL_VAR, pool)
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    command
}

fn spawn_child(role: &str, root: &Path, pool: &str) -> ChildGuard {
    ChildGuard(child_command(role, root, pool).spawn().unwrap())
}

fn report(line: impl std::fmt::Display) {
    println!("{CHILD_PREFIX}{line}");
    std::io::stdout().flush().unwrap();
}

fn sleep_forever() -> ! {
    loop {
        std::thread::sleep(std::time::Duration::from_secs(60));
    }
}

fn eventually_crashed(paths: &stako_state::Paths, id: &str) -> bool {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if liveness(paths, id).unwrap() == Liveness::Crashed {
            return true;
        }
        if std::time::Instant::now() > deadline {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

fn process_exists(pid: i32) -> bool {
    unsafe { libc::kill(pid, 0) == 0 }
}

fn child_lines(child: &mut ChildGuard) -> impl Iterator<Item = String> + '_ {
    BufReader::new(child.0.stdout.as_mut().unwrap())
        .lines()
        .map_while(Result::ok)
        .filter_map(|line| {
            line.find(CHILD_PREFIX)
                .map(|at| line[at + CHILD_PREFIX.len()..].trim().to_string())
        })
}

#[test]
fn child_worker() {
    let Ok(role) = std::env::var(ROLE_VAR) else {
        return;
    };
    let root = PathBuf::from(std::env::var(ROOT_VAR).unwrap());
    let pool: PortRange = std::env::var(POOL_VAR).unwrap().parse().unwrap();
    let paths = paths(&root);
    match role.as_str() {
        "lease" => {
            for _ in 0..3 {
                let created = create_stack(
                    &paths,
                    &plan(pool, &[]),
                    stack("child", &three_ports(), false),
                )
                .unwrap();
                report(&created.entry.id);
            }
        }
        "hold" => {
            let created = create_stack(
                &paths,
                &plan(pool, &[]),
                stack("held", &three_ports(), false),
            )
            .unwrap();
            report(&created.entry.id);
            sleep_forever();
        }
        "adopt" => {
            let fd: i32 = std::env::var(LOCK_FD_VAR).unwrap().parse().unwrap();
            let id = std::env::var(STACK_ID_VAR).unwrap();
            let lock =
                SupervisorLock::adopt(&paths, &id, unsafe { OwnedFd::from_raw_fd(fd) }).unwrap();
            let grandchild = ChildGuard(
                Command::new("sleep")
                    .arg("60")
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .spawn()
                    .unwrap(),
            );
            report(grandchild.0.id());
            let _keep = (lock, grandchild);
            sleep_forever();
        }
        other => panic!("unknown role {other}"),
    }
}

#[test]
fn concurrent_leases_never_overlap() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let pool = range(20000, 22999);
    let mut children: Vec<ChildGuard> = (0..5)
        .map(|_| spawn_child("lease", &root, &pool.to_string()))
        .collect();
    let threads: Vec<_> = (0..4)
        .map(|_| {
            let root = root.clone();
            std::thread::spawn(move || {
                for _ in 0..2 {
                    create_stack(
                        &paths(&root),
                        &plan(pool, &[]),
                        stack("thread", &three_ports(), false),
                    )
                    .unwrap();
                }
            })
        })
        .collect();
    for thread in threads {
        thread.join().unwrap();
    }
    let mut child_ids = 0;
    for child in &mut children {
        child_ids += child_lines(child).count();
        assert!(child.0.wait().unwrap().success());
    }
    assert_eq!(child_ids, 15);

    let registry = Registry::load(&paths(&root)).unwrap();
    assert_eq!(registry.stacks.len(), 15 + 8);
    let mut ports = HashSet::new();
    let mut blocks = HashSet::new();
    let mut names = HashSet::new();
    let mut ids = HashSet::new();
    for entry in &registry.stacks {
        assert!(names.insert(entry.name.clone()));
        assert!(ids.insert(entry.id.clone()));
        assert!(blocks.insert(entry.ports[0].port / 100));
        for leased in &entry.ports {
            assert!(pool.contains(leased.port));
            assert!(
                ports.insert(leased.port),
                "port {} leased twice",
                leased.port
            );
        }
    }
}

#[test]
fn killed_lock_holder_is_crashed() {
    let dir = tempfile::tempdir().unwrap();
    let mut child = spawn_child("hold", dir.path(), "31000-31499");
    let id = child_lines(&mut child)
        .next()
        .expect("child reported a stack id");
    let paths = paths(dir.path());
    assert_eq!(liveness(&paths, &id).unwrap(), Liveness::Alive);
    assert_eq!(liveness(&paths, &id).unwrap(), Liveness::Alive);
    child.0.kill().unwrap();
    child.0.wait().unwrap();
    assert!(eventually_crashed(&paths, &id));
    assert!(Registry::load(&paths).unwrap().by_id(&id).is_some());
}

#[test]
fn lock_handoff_to_a_child_process() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths(dir.path());
    let pool = range(31000, 31499);
    let created = create_stack(&paths, &plan(pool, &[]), stack("handoff", &[], false)).unwrap();
    let id = created.entry.id.clone();
    let fd = created.lock.as_raw_fd();
    let mut command = child_command("adopt", dir.path(), &pool.to_string());
    command
        .env(LOCK_FD_VAR, fd.to_string())
        .env(STACK_ID_VAR, &id);
    unsafe {
        command.pre_exec(move || set_inheritable(BorrowedFd::borrow_raw(fd), true));
    }
    let mut child = ChildGuard(command.spawn().unwrap());
    let grandchild: i32 = child_lines(&mut child)
        .next()
        .expect("child adopted the lock")
        .parse()
        .unwrap();
    let _grandchild = PidGuard(grandchild);

    drop(created.lock);
    assert_eq!(liveness(&paths, &id).unwrap(), Liveness::Alive);

    child.0.kill().unwrap();
    child.0.wait().unwrap();
    assert!(
        process_exists(grandchild),
        "the grandchild should outlive the child"
    );
    assert!(eventually_crashed(&paths, &id));
    assert!(process_exists(grandchild));
}

#[test]
fn default_port_held_by_a_process_names_it() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths(dir.path());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let error = create_stack(
        &paths,
        &plan(range(31500, 31999), &[]),
        stack("alpha", &[("db", "port", port)], true),
    )
    .unwrap_err();
    let Error::DefaultPortsTaken(taken) = &error else {
        panic!("unexpected error {error}");
    };
    assert_eq!(taken.taken[0].port, port);
    if holder_tool_available() {
        match &taken.taken[0].holder {
            PortHolder::Process {
                pid: Some(pid),
                command,
            } => {
                assert_eq!(*pid, std::process::id());
                assert!(!command.is_empty());
            }
            other => panic!("expected this process as the holder, found {other:?}"),
        }
    } else {
        eprintln!("neither ss nor lsof is installed; only the port was checked");
    }
    assert!(Registry::load(&paths).unwrap().stacks.is_empty());
}
