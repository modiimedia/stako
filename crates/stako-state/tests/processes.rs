mod common;

use std::collections::HashSet;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use common::{paths, plan, range, stack, three_ports};
use stako_state::{Error, Liveness, PortHolder, PortRange, Registry, create_stack, liveness};

const ROLE_VAR: &str = "STAKO_STATE_TEST_ROLE";
const ROOT_VAR: &str = "STAKO_STATE_TEST_ROOT";
const POOL_VAR: &str = "STAKO_STATE_TEST_POOL";
const CHILD_PREFIX: &str = "STAKO_CHILD ";

fn spawn_child(role: &str, root: &Path, pool: &str) -> Child {
    Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "child_worker", "--nocapture", "--test-threads=1"])
        .env(ROLE_VAR, role)
        .env(ROOT_VAR, root)
        .env(POOL_VAR, pool)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

fn child_lines(child: &mut Child) -> impl Iterator<Item = String> + '_ {
    BufReader::new(child.stdout.as_mut().unwrap())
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
                println!("{CHILD_PREFIX}{}", created.entry.id);
            }
        }
        "hold" => {
            let created = create_stack(
                &paths,
                &plan(pool, &[]),
                stack("held", &three_ports(), false),
            )
            .unwrap();
            println!("{CHILD_PREFIX}{}", created.entry.id);
            std::io::stdout().flush().unwrap();
            loop {
                std::thread::sleep(std::time::Duration::from_secs(60));
            }
        }
        other => panic!("unknown role {other}"),
    }
}

#[test]
fn concurrent_leases_never_overlap() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let pool = range(20000, 22999);
    let mut children: Vec<Child> = (0..5)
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
        assert!(child.wait().unwrap().success());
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
    child.kill().unwrap();
    child.wait().unwrap();
    assert_eq!(liveness(&paths, &id).unwrap(), Liveness::Crashed);
    assert!(Registry::load(&paths).unwrap().by_id(&id).is_some());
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
    match &taken.taken[0].holder {
        PortHolder::Process { pid: Some(pid), .. } => assert_eq!(*pid, std::process::id()),
        PortHolder::Process { pid: None, .. } | PortHolder::Unknown => {
            eprintln!("port holder lookup unavailable; only the port was checked")
        }
        other => panic!("unexpected holder {other}"),
    }
    assert!(Registry::load(&paths).unwrap().stacks.is_empty());
}
