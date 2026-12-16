use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use stako_manifest::{Manifest, Platform, StackFacts};
use stako_state::{
    NewStack, PortPlan, PortRange, PortRequest, Registry, StackEntry, create_stack,
    try_lock_supervisor,
};
use stako_supervisor::{
    ServiceState, StackFile, remove_compose_project, spawn_supervisor, stop_leftover_processes,
};

use crate::support::{Fixture, Stack, eventually};

const PROJECT_LABEL: &str = "com.docker.compose.project";
const SERVICE_LABEL: &str = "com.docker.compose.service";

fn example_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/shopfront")
}

fn docker_unavailable() -> Option<String> {
    for args in [&["info"][..], &["compose", "version"][..]] {
        let shown = format!("docker {}", args.join(" "));
        match Command::new("docker")
            .args(args)
            .stdin(Stdio::null())
            .output()
        {
            Ok(output) if output.status.success() => {}
            Ok(output) => {
                return Some(format!(
                    "`{shown}` failed: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                ));
            }
            Err(error) => return Some(format!("`{shown}` could not run: {error}")),
        }
    }
    None
}

macro_rules! require_docker {
    ($test:literal) => {
        if let Some(reason) = docker_unavailable() {
            eprintln!("skipping {}: {reason}", $test);
            return;
        }
    };
}

fn docker(args: &[&str]) -> Output {
    let output = Command::new("docker")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "`docker {}` failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn docker_lines(args: &[&str]) -> Vec<String> {
    String::from_utf8_lossy(&docker(args).stdout)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

fn project_filter(project: &str) -> String {
    format!("label={PROJECT_LABEL}={project}")
}

fn containers(project: &str, extra: &[&str]) -> Vec<String> {
    let filter = project_filter(project);
    let mut args = vec!["ps", "-aq", "--filter", &filter];
    args.extend_from_slice(extra);
    docker_lines(&args)
}

fn volumes(project: &str) -> Vec<String> {
    docker_lines(&["volume", "ls", "-q", "--filter", &project_filter(project)])
}

fn networks(project: &str) -> Vec<String> {
    docker_lines(&["network", "ls", "-q", "--filter", &project_filter(project)])
}

fn running_container(project: &str, service: &str) -> String {
    let service_filter = format!("label={SERVICE_LABEL}={service}");
    let found = containers(
        project,
        &["--filter", &service_filter, "--filter", "status=running"],
    );
    assert_eq!(
        found.len(),
        1,
        "{service} containers of {project}: {found:?}"
    );
    found.into_iter().next().unwrap()
}

fn psql(project: &str, sql: &str) -> Vec<String> {
    let container = running_container(project, "postgres");
    docker_lines(&[
        "exec",
        "-i",
        &container,
        "psql",
        "-U",
        "postgres",
        "-d",
        "shop",
        "-v",
        "ON_ERROR_STOP=1",
        "-tAc",
        sql,
    ])
}

struct ProjectGuard(StackEntry);

impl Drop for ProjectGuard {
    fn drop(&mut self) {
        if let Err(error) = remove_compose_project(&self.0) {
            eprintln!("cleaning up after the test failed; remove the project by hand: {error}");
        }
    }
}

struct ComposeStack {
    stack: Stack,
    entry: StackEntry,
    source: PathBuf,
    _guard: ProjectGuard,
}

impl ComposeStack {
    fn project(&self) -> &str {
        &self.entry.compose_project
    }

    fn create_runs(&self) -> Vec<String> {
        self.stack
            .supervisor_log()
            .lines()
            .filter(|line| {
                line.contains("compose driver: running") && line.contains(" up --no-start ")
            })
            .map(str::to_owned)
            .collect()
    }
}

struct ComposeFixture {
    fixture: Fixture,
    sources: tempfile::TempDir,
    pool: PortRange,
}

impl ComposeFixture {
    fn new(pool: PortRange) -> ComposeFixture {
        ComposeFixture {
            fixture: Fixture::new(),
            sources: tempfile::tempdir().unwrap(),
            pool,
        }
    }

    fn copy_example(&self, name: &str) -> PathBuf {
        let source = self.sources.path().join(name);
        fs::create_dir_all(source.join("migrations")).unwrap();
        let example = example_dir();
        for file in [
            "stako.yaml",
            "docker-compose.yml",
            "migrations/001_init.sql",
        ] {
            fs::copy(example.join(file), source.join(file)).unwrap();
        }
        source
    }

    fn launch(&self, name: &str, profile: &str) -> ComposeStack {
        self.launch_with(name, profile, true)
    }

    fn launch_with(&self, name: &str, profile: &str, wait: bool) -> ComposeStack {
        let source = self.copy_example(name);
        let manifest_path = source.join("stako.yaml");
        let manifest = Manifest::load(&manifest_path).unwrap_or_else(|error| panic!("{error}"));
        let plan = PortPlan::new(self.pool, &[], None);
        let requests = manifest.port_requests();
        let paths = &self.fixture.paths;
        let created = create_stack(
            paths,
            &plan,
            NewStack {
                manifest_name: manifest.name().to_owned(),
                manifest_path: manifest_path.clone(),
                source_dir: source.clone(),
                profile: Some(profile.to_owned()),
                port_requests: requests
                    .iter()
                    .map(|request| {
                        PortRequest::new(&request.service, &request.name, request.default)
                    })
                    .collect(),
                compose_files: vec![source.join("docker-compose.yml")],
                compose_command: Some(vec!["docker".to_owned(), "compose".to_owned()]),
                owner: "tester".to_owned(),
                ..NewStack::default()
            },
        )
        .unwrap();
        let entry = created.entry.clone();
        let guard = ProjectGuard(entry.clone());
        let facts = StackFacts {
            name: entry.name.clone(),
            id: entry.id.clone(),
            dir: paths.stack_dir(&entry.id).unwrap(),
            manifest_dir: source.clone(),
            ports: requests
                .iter()
                .map(|request| {
                    let port = entry.port(&request.service, &request.name).unwrap();
                    (request.key(), port)
                })
                .collect(),
            platform: Platform::current(),
            artifacts: Default::default(),
        };
        let selected = manifest.profile_services(Some(profile)).unwrap();
        let resolved = manifest
            .resolve(&facts, &selected)
            .unwrap_or_else(|error| panic!("{error}"));
        StackFile::new(&entry.id, &entry.name, resolved, selected)
            .write(paths)
            .unwrap();
        let process =
            spawn_supervisor(self.fixture.harness_command(&entry.id), &created.lock).unwrap();
        drop(created.lock);
        let mut stack = Stack {
            paths: paths.clone(),
            id: entry.id.clone(),
            child: Some(process.child),
            startup: Some(process.startup),
            events: Vec::new(),
        };
        if wait && let Err(error) = stack.wait_ready() {
            let logs: String = ["postgres", "redis", "migrate"]
                .iter()
                .map(|service| format!("{service}.log:\n{}\n", stack.service_log(service)))
                .collect();
            panic!(
                "the stack did not start: {error}\nsupervisor.log:\n{}\n{logs}",
                stack.supervisor_log()
            );
        }
        ComposeStack {
            stack,
            entry,
            source,
            _guard: guard,
        }
    }
}

fn pool(start: u16) -> PortRange {
    PortRange::new(start, start + 999).unwrap()
}

#[test]
fn two_stacks_run_postgres_side_by_side_without_sharing_data() {
    require_docker!("two_stacks_run_postgres_side_by_side_without_sharing_data");
    let fixture = ComposeFixture::new(pool(24000));
    let first = fixture.launch("first", "test");
    let second = fixture.launch("second", "test");

    assert_ne!(first.project(), second.project());
    let first_port = first.entry.port("postgres", "main").unwrap();
    let second_port = second.entry.port("postgres", "main").unwrap();
    assert_ne!(first_port, second_port);
    for stack in [&first, &second] {
        let postgres = stack.stack.service("postgres");
        assert_eq!(postgres.state, ServiceState::Running);
        assert_eq!(postgres.driver, "compose");
        let container = running_container(stack.project(), "postgres");
        let published = docker_lines(&["port", &container, "5432/tcp"]);
        let port = stack.entry.port("postgres", "main").unwrap();
        assert_eq!(published, [format!("127.0.0.1:{port}")]);
        assert_eq!(
            stack.stack.service("migrate").state,
            ServiceState::Completed
        );
    }

    psql(
        first.project(),
        "INSERT INTO items (name) VALUES ('only in first')",
    );
    assert_eq!(
        psql(first.project(), "SELECT name FROM items"),
        ["only in first"]
    );
    assert!(psql(second.project(), "SELECT name FROM items").is_empty());

    psql(
        second.project(),
        "INSERT INTO items (name) VALUES ('only in second')",
    );
    assert_eq!(
        psql(first.project(), "SELECT name FROM items"),
        ["only in first"]
    );
    assert_eq!(
        psql(second.project(), "SELECT name FROM items"),
        ["only in second"]
    );
}

#[test]
fn compose_services_are_created_once_per_start() {
    require_docker!("compose_services_are_created_once_per_start");
    let fixture = ComposeFixture::new(pool(25000));
    let stack = fixture.launch("create", "test");

    let runs = stack.create_runs();
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert!(
        runs[0].ends_with(" up --no-start --no-deps postgres redis`"),
        "{}",
        runs[0]
    );

    let mut client = stack.stack.client();
    client.stop(&["redis".to_owned()]).unwrap();
    let redis_filter = format!("label={SERVICE_LABEL}=redis");
    assert!(
        containers(
            stack.project(),
            &["--filter", &redis_filter, "--filter", "status=running"]
        )
        .is_empty(),
        "compose stop left redis running"
    );
    assert!(
        stack.stack.service_log("redis").contains(&format!(
            "stopping with `docker compose -p {}",
            stack.project()
        )),
        "{}",
        stack.stack.service_log("redis")
    );

    client
        .restart(&["postgres".to_owned(), "redis".to_owned()])
        .unwrap();
    let runs = stack.create_runs();
    assert_eq!(runs.len(), 2, "{runs:?}");
    assert!(
        runs[1].ends_with(" up --no-start --no-deps postgres redis`"),
        "{}",
        runs[1]
    );
    running_container(stack.project(), "redis");
    running_container(stack.project(), "postgres");
}

#[test]
fn a_crashed_stack_with_a_deleted_source_directory_is_fully_removed() {
    require_docker!("a_crashed_stack_with_a_deleted_source_directory_is_fully_removed");
    let fixture = ComposeFixture::new(pool(26000));
    let mut crashed = fixture.launch("crashed", "test");
    let project = crashed.project().to_owned();
    let postgres = running_container(&project, "postgres");
    assert!(!volumes(&project).is_empty());
    assert!(!networks(&project).is_empty());

    crashed.stack.kill_supervisor();
    let paths = crashed.stack.paths.clone();
    let id = crashed.stack.id.clone();
    assert!(
        eventually(Duration::from_secs(5), || stako_state::is_crashed(
            &paths, &id
        )
        .unwrap()),
        "the stack still looks alive after its supervisor was killed"
    );
    assert_eq!(running_container(&project, "postgres"), postgres);

    let lock = try_lock_supervisor(&paths, &id)
        .unwrap()
        .expect("a crashed stack's lock can be taken");
    let report = stop_leftover_processes(&paths, &id, Duration::from_secs(15)).unwrap();
    assert!(report.is_complete(), "{report:?}");
    assert!(
        report
            .stopped
            .iter()
            .any(|record| record.service == "postgres")
            || report
                .killed
                .iter()
                .any(|record| record.service == "postgres"),
        "{report:?}"
    );

    fs::remove_dir_all(&crashed.source).unwrap();
    let entry = Registry::load(&paths).unwrap().by_id(&id).unwrap().clone();
    assert!(!Path::new(&entry.source_dir).exists());
    remove_compose_project(&entry).unwrap();

    assert!(containers(&project, &[]).is_empty(), "containers are left");
    assert!(volumes(&project).is_empty(), "volumes are left");
    assert!(networks(&project).is_empty(), "networks are left");

    remove_compose_project(&entry).unwrap();
    drop(lock);
}

#[test]
fn a_stop_during_startup_leaves_no_container_running() {
    require_docker!("a_stop_during_startup_leaves_no_container_running");
    let fixture = ComposeFixture::new(pool(27000));
    let stack = fixture.launch_with("early", "test", false);
    let mut client = None;
    assert!(
        eventually(Duration::from_secs(60), || {
            let Ok(mut connected) =
                stako_supervisor::Client::connect(&stack.stack.paths, &stack.stack.id)
            else {
                return false;
            };
            let started = connected
                .status()
                .ok()
                .and_then(|status| {
                    status
                        .services
                        .into_iter()
                        .find(|service| service.name == "postgres")
                })
                .is_some_and(|postgres| postgres.pid.is_some());
            if started {
                client = Some(connected);
            }
            started
        }),
        "postgres never got a process"
    );
    let mut client = client.unwrap();
    let began = std::time::Instant::now();
    client.stop(&["postgres".to_owned()]).unwrap();
    let took = began.elapsed();
    assert_eq!(stack.stack.service("postgres").state, ServiceState::Stopped);
    let postgres_filter = format!("label={SERVICE_LABEL}=postgres");
    assert!(
        eventually(Duration::from_secs(5), || containers(
            stack.project(),
            &["--filter", &postgres_filter, "--filter", "status=running"]
        )
        .is_empty()),
        "a postgres container is still running after the stop\n{}",
        stack.stack.service_log("postgres")
    );
    assert!(
        took < Duration::from_secs(15),
        "stopping took {took:?}\n{}",
        stack.stack.service_log("postgres")
    );
}
