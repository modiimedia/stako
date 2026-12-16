use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use stako_cli::output::{ServicesOutput, StackInfo, UpOutput};
use stako_supervisor::{ServiceState, StackFile};

use crate::support::{Fixture, eventually};

const MANIFEST: &str = r#"version: 1
name: builds
services:
  app:
    build: [sh, build.sh]
    artifact: ../target/app
    run: ["{{ self.artifact }}"]
    health: { log: running, interval: 100ms }
"#;

const SHARED_MANIFEST: &str = r#"version: 1
name: shared
services:
  app:
    build: sh build.sh
    artifact: ../target/app
    run: ["{{ self.artifact }}"]
    health: { log: running, interval: 100ms }
  twin:
    build: [sh, build.sh]
    artifact: ../target/app
    run: ["{{ self.artifact }}"]
    health: { log: running, interval: 100ms }
"#;

const BUILD_SCRIPT: &str = r#"set -e
echo build >> builds.log
if [ -f broken ]; then
  echo "error: compile error in main.rs" >&2
  exit 3
fi
version=$(cat version)
mkdir -p ../target
printf '#!/bin/sh\necho "running %s from $0"\nexec sleep 300\n' "$version" > ../target/app
chmod 755 ../target/app
echo "built $version"
"#;

fn prepare_source(dir: &Path, manifest: &str, version: &str) {
    fs::create_dir_all(dir).unwrap();
    fs::write(dir.join("stako.yaml"), manifest).unwrap();
    fs::write(dir.join("build.sh"), BUILD_SCRIPT).unwrap();
    fs::write(dir.join("version"), version).unwrap();
}

fn builds_run(dir: &Path) -> usize {
    fs::read_to_string(dir.join("builds.log"))
        .unwrap_or_default()
        .lines()
        .count()
}

fn artifact(fixture: &Fixture, id: &str, service: &str) -> PathBuf {
    let file = StackFile::read(&fixture.paths, id).unwrap();
    PathBuf::from(
        file.stack.services[service]
            .artifact
            .clone()
            .expect("a pinned artifact"),
    )
}

fn copies(fixture: &Fixture, id: &str) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(fixture.paths.artifacts_dir(id).unwrap())
        .map(|entries| {
            entries
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

fn service(fixture: &Fixture, stack: &str, name: &str) -> stako_supervisor::ServiceStatus {
    let info: StackInfo = fixture.stako(&[stack, "status", "--json"]).json();
    info.services
        .into_iter()
        .find(|service| service.name == name)
        .expect("the service")
}

fn logs(fixture: &Fixture, stack: &str, service: &str) -> String {
    fixture
        .stako(&[stack, "logs", service, "--all"])
        .ok()
        .stdout
        .clone()
}

fn crash(fixture: &Fixture, stack: &str, name: &str) {
    let before = service(fixture, stack, name);
    unsafe {
        libc::kill(before.pid.unwrap() as i32, libc::SIGKILL);
    }
    assert!(
        eventually(Duration::from_secs(15), || {
            let now = service(fixture, stack, name);
            now.restarts == before.restarts + 1 && now.state == ServiceState::Running
        }),
        "{name} was not restarted after the crash"
    );
}

#[test]
fn a_rebuild_in_one_checkout_never_changes_another_stacks_binary() {
    let fixture = Fixture::new(MANIFEST);
    let base = fixture.work.parent().unwrap().join("base");
    let feature = fixture.work.parent().unwrap().join("feature");
    prepare_source(&base, MANIFEST, "v1");
    prepare_source(&feature, MANIFEST, "v1");

    let up_base = fixture.output(fixture.command_in(&base, &["up", "--json", "--name", "base"]));
    up_base.ok();
    assert!(up_base.stderr.contains("built v1"), "{}", up_base.stderr);
    let base_id = up_base.json::<UpOutput>().id;
    let feature_id = fixture
        .output(fixture.command_in(&feature, &["up", "--json", "--name", "feature"]))
        .ok()
        .json::<UpOutput>()
        .id;
    let base_copy = artifact(&fixture, &base_id, "app");
    assert_eq!(
        base_copy,
        fixture.paths.artifacts_dir(&base_id).unwrap().join("app.1")
    );
    assert_eq!(
        fs::metadata(&base_copy).unwrap().permissions().mode() & 0o777,
        0o755
    );

    fs::write(feature.join("version"), "v2").unwrap();
    let restarted =
        fixture.output(fixture.command_in(&feature, &["feature", "restart", "app", "--json"]));
    restarted.ok();
    assert!(
        restarted.stderr.contains("built v2"),
        "{}",
        restarted.stderr
    );
    let output: ServicesOutput = restarted.json();
    assert_eq!(output.services[0].state, ServiceState::Running);
    assert!(logs(&fixture, "feature", "app").contains("running v2"));
    assert_eq!(
        artifact(&fixture, &feature_id, "app"),
        fixture
            .paths
            .artifacts_dir(&feature_id)
            .unwrap()
            .join("app.2")
    );
    assert!(
        fs::read_to_string(fixture.work.parent().unwrap().join("target/app"))
            .unwrap()
            .contains("running v2")
    );

    assert!(
        fs::read_to_string(&base_copy)
            .unwrap()
            .contains("running v1")
    );
    crash(&fixture, "base", "app");
    let base_logs = logs(&fixture, "base", "app");
    assert_eq!(base_logs.matches("running v1").count(), 2, "{base_logs}");
    assert!(!base_logs.contains("running v2"), "{base_logs}");
    assert_eq!(artifact(&fixture, &base_id, "app"), base_copy);

    crash(&fixture, "feature", "app");
    let feature_logs = logs(&fixture, "feature", "app");
    assert_eq!(
        feature_logs.matches("running v2").count(),
        2,
        "{feature_logs}"
    );

    fixture.stako(&["base", "down"]).ok();
    fixture.stako(&["feature", "down"]).ok();
}

#[test]
fn restart_builds_against_the_stacks_snapshot_and_cleans_old_copies() {
    let fixture = Fixture::new(MANIFEST);
    let source = fixture.work.clone();
    prepare_source(&source, MANIFEST, "v1");
    let up = fixture.up(&["--name", "pinned"]);
    assert_eq!(builds_run(&source), 1);

    fs::write(
        source.join("stako.yaml"),
        MANIFEST.replace("[sh, build.sh]", "[sh, -c, \"exit 9\"]"),
    )
    .unwrap();
    for version in ["v2", "v3", "v4"] {
        fs::write(source.join("version"), version).unwrap();
        fixture.stako(&["pinned", "restart", "app"]).ok();
        assert!(logs(&fixture, "pinned", "app").contains(&format!("running {version}")));
    }
    assert_eq!(builds_run(&source), 4);
    assert_eq!(copies(&fixture, &up.id), ["app.3", "app.4"]);
    assert_eq!(
        artifact(&fixture, &up.id, "app"),
        fixture.paths.artifacts_dir(&up.id).unwrap().join("app.4")
    );

    let pid = service(&fixture, "pinned", "app").pid;
    let same = fixture.stako(&["pinned", "restart", "app", "--no-rebuild"]);
    same.ok();
    assert_eq!(builds_run(&source), 4);
    assert_ne!(service(&fixture, "pinned", "app").pid, pid);
    assert_eq!(
        artifact(&fixture, &up.id, "app"),
        fixture.paths.artifacts_dir(&up.id).unwrap().join("app.4")
    );
    assert_eq!(copies(&fixture, &up.id), ["app.3", "app.4"]);

    let stack_dir = fixture.paths.stack_dir(&up.id).unwrap();
    fixture.stako(&["pinned", "down"]).ok();
    assert!(!stack_dir.exists());
}

#[test]
fn a_broken_build_on_restart_leaves_the_service_running() {
    let fixture = Fixture::new(MANIFEST);
    let source = fixture.work.clone();
    prepare_source(&source, MANIFEST, "v1");
    let up = fixture.up(&["--name", "steady"]);
    let before = service(&fixture, "steady", "app");
    let copy = artifact(&fixture, &up.id, "app");

    fs::write(source.join("broken"), "").unwrap();
    fs::write(source.join("version"), "v2").unwrap();
    let failed = fixture.stako(&["steady", "restart", "app", "--json"]);
    assert_eq!(failed.code(), 1, "{failed:#?}");
    assert!(failed.stdout.is_empty(), "{failed:#?}");
    assert!(
        failed.stderr.contains("error: compile error in main.rs"),
        "{}",
        failed.stderr
    );
    assert!(
        failed.stderr.contains("exited with status 3"),
        "{}",
        failed.stderr
    );
    assert!(
        failed.stderr.contains("Nothing was restarted"),
        "{}",
        failed.stderr
    );

    let after = service(&fixture, "steady", "app");
    assert_eq!(after.pid, before.pid);
    assert_eq!(after.state, ServiceState::Running);
    assert_eq!(artifact(&fixture, &up.id, "app"), copy);
    assert_eq!(copies(&fixture, &up.id), ["app.1"]);
    assert!(!logs(&fixture, "steady", "app").contains("running v2"));

    let unknown = fixture.stako(&["steady", "restart", "nope"]);
    assert_eq!(unknown.code(), 2, "{unknown:#?}");
    assert_eq!(builds_run(&source), 2);
    fixture.stako(&["steady", "down"]).ok();
}

#[test]
fn services_sharing_a_build_run_it_once_and_get_their_own_copies() {
    let fixture = Fixture::new(SHARED_MANIFEST);
    let source = fixture.work.clone();
    prepare_source(&source, SHARED_MANIFEST, "v1");
    let up = fixture.up(&["--name", "twins"]);
    assert_eq!(builds_run(&source), 1);
    assert_eq!(copies(&fixture, &up.id), ["app.1", "twin.1"]);
    assert_ne!(
        artifact(&fixture, &up.id, "app"),
        artifact(&fixture, &up.id, "twin")
    );

    crash(&fixture, "twins", "app");
    crash(&fixture, "twins", "twin");
    assert_eq!(builds_run(&source), 1);

    fs::write(source.join("version"), "v2").unwrap();
    fixture.stako(&["twins", "restart", "app", "twin"]).ok();
    assert_eq!(builds_run(&source), 2);
    assert_eq!(
        copies(&fixture, &up.id),
        ["app.1", "app.2", "twin.1", "twin.2"]
    );
    assert!(logs(&fixture, "twins", "twin").contains("running v2"));

    fs::write(source.join("version"), "v3").unwrap();
    let only_twin = fixture.stako(&["twins", "restart", "twin"]);
    only_twin.ok();
    assert!(
        only_twin.stderr.contains("Building twin: sh build.sh"),
        "{}",
        only_twin.stderr
    );
    assert_eq!(builds_run(&source), 3);
    assert_eq!(
        copies(&fixture, &up.id),
        ["app.1", "app.2", "twin.2", "twin.3"]
    );
    assert!(!logs(&fixture, "twins", "app").contains("running v3"));
    fixture.stako(&["twins", "down"]).ok();
}

#[test]
fn a_failing_build_during_up_leaves_nothing_behind() {
    let fixture = Fixture::new(MANIFEST);
    let source = fixture.work.clone();
    prepare_source(&source, MANIFEST, "v1");
    fs::write(source.join("broken"), "").unwrap();
    let failed = fixture.stako(&["up", "--json", "--name", "never"]);
    assert_eq!(failed.code(), 1, "{failed:#?}");
    assert!(failed.stdout.is_empty(), "{failed:#?}");
    assert!(
        failed.stderr.contains("error: compile error in main.rs"),
        "{}",
        failed.stderr
    );
    assert!(fixture.registry().stacks.is_empty());
    let stacks = fs::read_dir(fixture.paths.stacks_dir())
        .map(|entries| entries.count())
        .unwrap_or(0);
    assert_eq!(stacks, 0);

    let run = fixture.stako(&["run", "--", "true"]);
    assert_eq!(run.code(), 125, "{run:#?}");
    assert!(fixture.registry().stacks.is_empty());
}

#[test]
fn run_builds_too() {
    let fixture = Fixture::new(MANIFEST);
    let source = fixture.work.clone();
    prepare_source(&source, MANIFEST, "v7");
    let run = fixture.stako(&["run", "--", "sh", "-c", "ls \"$STAKO_STACK_DIR/artifacts\""]);
    run.ok();
    assert_eq!(run.stdout.trim(), "app.1");
    assert!(run.stderr.contains("built v7"), "{}", run.stderr);
    assert_eq!(builds_run(&source), 1);
    assert!(fixture.registry().stacks.is_empty());
}

#[test]
fn a_profile_only_builds_what_it_starts() {
    let manifest = format!(
        "{SHARED_MANIFEST}  other:\n    build: [sh, -c, \"echo other >> builds.log\"]\n    run: [sleep, \"300\"]\nprofiles:\n  quick: [other]\n"
    );
    let fixture = Fixture::new(&manifest);
    let source = fixture.work.clone();
    prepare_source(&source, &manifest, "v1");
    let up = fixture.up(&["--name", "quick", "--profile", "quick"]);
    assert_eq!(
        fs::read_to_string(source.join("builds.log")).unwrap(),
        "other\n"
    );
    assert!(copies(&fixture, &up.id).is_empty());
    fixture.stako(&["quick", "restart", "other"]).ok();
    assert_eq!(builds_run(&source), 2);
    fixture.stako(&["quick", "down"]).ok();
}

#[test]
fn a_failed_copy_during_up_removes_the_new_stack() {
    let manifest = r#"version: 1
name: nothing
services:
  app:
    build: [sh, -c, "echo pretending to build"]
    artifact: out/app
    run: ["{{ self.artifact }}"]
"#;
    let fixture = Fixture::new(manifest);
    let failed = fixture.stako(&["up", "--name", "empty"]);
    assert_eq!(failed.code(), 1, "{failed:#?}");
    assert!(
        failed.stderr.contains("pretending to build"),
        "{}",
        failed.stderr
    );
    assert!(
        failed.stderr.contains("service `app`'s artifact")
            && failed.stderr.contains("out/app does not exist"),
        "{}",
        failed.stderr
    );
    assert!(fixture.registry().stacks.is_empty());
    let stacks = fs::read_dir(fixture.paths.stacks_dir())
        .map(|entries| entries.count())
        .unwrap_or(0);
    assert_eq!(stacks, 0);
}

fn running_from(fixture: &Fixture, stack: &str) -> Option<PathBuf> {
    logs(fixture, stack, "app").lines().rev().find_map(|line| {
        line.split_once(" from ")
            .map(|(_, path)| PathBuf::from(path.trim()))
    })
}

fn started_from(fixture: &Fixture, stack: &str, pid: u32) -> Option<PathBuf> {
    let marker = format!("[stako] started process {pid}: ");
    logs(fixture, stack, "app").lines().rev().find_map(|line| {
        line.split_once(&marker)
            .map(|(_, path)| PathBuf::from(path.trim()))
    })
}

#[test]
fn concurrent_restarts_never_delete_a_running_copy() {
    let fixture = Fixture::new(MANIFEST);
    let source = fixture.work.clone();
    prepare_source(&source, MANIFEST, "v1");
    let up = fixture.up(&["--name", "busy"]);
    let restarts: Vec<_> = (0..4)
        .map(|_| fixture.spawn(fixture.command(&["busy", "restart", "app"])))
        .collect();
    let mut checks = 0;
    let mut running = true;
    while running {
        let info: StackInfo = fixture.stako(&["busy", "status", "--json"]).json();
        let app = info
            .services
            .iter()
            .find(|service| service.name == "app")
            .unwrap();
        if let Some(pid) = app.pid
            && let Some(path) = started_from(&fixture, "busy", pid)
            && !path.exists()
        {
            assert!(
                !crate::support::process_exists(pid as i32),
                "process {pid} still runs {}, but the copy is gone",
                path.display()
            );
        }
        checks += 1;
        running = restarts
            .iter()
            .any(|restart| stako_state::process_info(restart.pid()).is_ok_and(|info| !info.zombie));
    }
    for restart in restarts {
        restart.wait_with_timeout(Duration::from_secs(60)).ok();
    }
    assert!(checks > 0);
    let current = artifact(&fixture, &up.id, "app");
    assert_eq!(running_from(&fixture, "busy"), Some(current.clone()));
    assert!(current.exists());
    assert_eq!(copies(&fixture, &up.id), ["app.4", "app.5"]);
    assert_eq!(builds_run(&source), 5);
    fixture.stako(&["busy", "down"]).ok();
}

#[test]
fn the_snapshot_is_the_manifest_that_was_validated() {
    let manifest = MANIFEST.replace(
        "[sh, build.sh]",
        "[sh, -c, \"sh build.sh && echo 'broken: [' >> stako.yaml\"]",
    );
    let fixture = Fixture::new(&manifest);
    let source = fixture.work.clone();
    prepare_source(&source, &manifest, "v1");
    let up = fixture.up(&["--name", "edited"]);
    let snapshot =
        fs::read_to_string(fixture.paths.stack_dir(&up.id).unwrap().join("stako.yaml")).unwrap();
    assert_eq!(snapshot, manifest);
    assert!(
        fs::read_to_string(source.join("stako.yaml"))
            .unwrap()
            .contains("broken: [")
    );
    fixture.stako(&["edited", "down"]).ok();
}

#[test]
fn a_restart_whose_source_directory_is_gone_says_so() {
    let fixture = Fixture::new(MANIFEST);
    let source = fixture.work.parent().unwrap().join("gone");
    prepare_source(&source, MANIFEST, "v1");
    fixture
        .output(fixture.command_in(&source, &["up", "--name", "orphan"]))
        .ok();
    fs::remove_dir_all(&source).unwrap();
    let failed = fixture.stako(&["orphan", "restart", "app"]);
    assert_eq!(failed.code(), 1, "{failed:#?}");
    assert!(
        failed.stderr.contains("does not exist") && failed.stderr.contains("gone"),
        "{}",
        failed.stderr
    );
    assert!(
        !failed.stderr.contains("`sh` was not found"),
        "{}",
        failed.stderr
    );
    assert_eq!(
        service(&fixture, "orphan", "app").state,
        ServiceState::Running
    );
    fixture.stako(&["orphan", "down"]).ok();
}
