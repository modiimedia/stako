use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use stako_manifest::{Driver, ResolvedCompose, ResolvedService};
use stako_state::StackEntry;

use super::{DriverError, LaunchCommand, ServiceDriver, StopAction};
use crate::error::Error;

pub const DEFAULT_COMPOSE_COMMAND: [&str; 2] = ["docker", "compose"];
pub const TEARDOWN_DIR: &str = "/";
const COMPOSE_VARIABLE_PREFIX: &str = "COMPOSE_";
const STDERR_TAIL_LINES: usize = 10;

pub struct ComposeDriver {
    project: String,
    files: Vec<String>,
    command: Vec<String>,
    cwd: PathBuf,
    client_env: BTreeMap<String, String>,
}

impl ComposeDriver {
    pub fn new(compose: &ResolvedCompose, client_env: &BTreeMap<String, String>) -> ComposeDriver {
        ComposeDriver {
            project: compose.project.clone(),
            files: compose.files.clone(),
            command: compose.command.clone(),
            cwd: project_directory(&compose.files),
            client_env: client_env.clone(),
        }
    }

    fn argv<'a>(&self, arguments: impl IntoIterator<Item = &'a str>) -> Vec<String> {
        let mut argv = self.command.clone();
        argv.push("-p".to_owned());
        argv.push(self.project.clone());
        for file in &self.files {
            argv.push("-f".to_owned());
            argv.push(file.clone());
        }
        argv.extend(arguments.into_iter().map(str::to_owned));
        argv
    }

    fn command(
        &self,
        arguments: Vec<&str>,
        env: &BTreeMap<String, String>,
    ) -> Result<LaunchCommand, DriverError> {
        if self.command.is_empty() {
            return Err(DriverError("the Compose command is empty".to_owned()));
        }
        Ok(LaunchCommand {
            argv: self.argv(arguments),
            cwd: self.cwd.clone(),
            env: env.clone(),
        })
    }
}

fn project_directory(files: &[String]) -> PathBuf {
    files
        .first()
        .and_then(|file| Path::new(file).parent())
        .filter(|parent| !parent.as_os_str().is_empty())
        .map_or_else(|| PathBuf::from(TEARDOWN_DIR), Path::to_path_buf)
}

fn compose_service<'a>(name: &str, service: &'a ResolvedService) -> Result<&'a str, DriverError> {
    match &service.driver {
        Driver::Compose { service } => Ok(service),
        Driver::Run { .. } => Err(DriverError(format!(
            "service `{name}` is not a `compose` service"
        ))),
    }
}

fn whole_seconds(timeout: Duration) -> u64 {
    timeout.as_millis().div_ceil(1000).max(1) as u64
}

impl ServiceDriver for ComposeDriver {
    fn name(&self) -> &'static str {
        "compose"
    }

    fn prepare(
        &self,
        services: &[(&str, &ResolvedService)],
    ) -> Result<Vec<LaunchCommand>, DriverError> {
        let mut targets: Vec<&str> = Vec::new();
        for (name, service) in services {
            let target = compose_service(name, service)?;
            if !targets.contains(&target) {
                targets.push(target);
            }
        }
        if targets.is_empty() {
            return Ok(Vec::new());
        }
        let mut arguments = vec!["create"];
        arguments.extend(targets);
        Ok(vec![self.command(arguments, &self.client_env)?])
    }

    fn launch(&self, name: &str, service: &ResolvedService) -> Result<LaunchCommand, DriverError> {
        let target = compose_service(name, service)?;
        self.command(
            vec![
                "up",
                "--no-deps",
                "--no-log-prefix",
                "--no-color",
                "--exit-code-from",
                target,
                target,
            ],
            &service.env,
        )
    }

    fn stop(&self, name: &str, service: &ResolvedService) -> StopAction {
        let seconds = whole_seconds(service.stop.timeout()).to_string();
        match compose_service(name, service)
            .and_then(|target| self.command(vec!["stop", "-t", &seconds, target], &service.env))
        {
            Ok(command) => StopAction::Command(command),
            Err(_) => StopAction::Signal(service.stop.signal),
        }
    }
}

pub(crate) fn teardown_command(entry: &StackEntry) -> Option<Command> {
    let uses_compose = entry.compose_command.is_some() || !entry.compose_files.is_empty();
    if entry.compose_project.is_empty() || !uses_compose {
        return None;
    }
    let compose = match &entry.compose_command {
        Some(command) if !command.is_empty() => command.clone(),
        _ => DEFAULT_COMPOSE_COMMAND.map(str::to_owned).to_vec(),
    };
    let mut command = Command::new(&compose[0]);
    command
        .args(&compose[1..])
        .args([
            "-p",
            &entry.compose_project,
            "down",
            "-v",
            "--remove-orphans",
        ])
        .current_dir(TEARDOWN_DIR)
        .stdin(Stdio::null());
    for (key, _) in std::env::vars_os() {
        if key
            .to_str()
            .is_some_and(|key| key.starts_with(COMPOSE_VARIABLE_PREFIX))
        {
            command.env_remove(key);
        }
    }
    Some(command)
}

pub fn remove_compose_project(entry: &StackEntry) -> Result<(), Error> {
    let Some(mut command) = teardown_command(entry) else {
        return Ok(());
    };
    let project = entry.compose_project.clone();
    let expected = StackEntry::compose_project_for(&entry.id);
    if project != expected {
        return Err(Error::Compose {
            project,
            message: format!(
                "refusing to remove it, because stack {} owns only the project `{expected}`",
                entry.id
            ),
        });
    }
    let shown = std::iter::once(command.get_program())
        .chain(command.get_args())
        .map(|word| word.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(" ");
    let output = command.output().map_err(|error| Error::Compose {
        project: project.clone(),
        message: format!("could not run `{shown}`: {error}"),
    })?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let mut tail: Vec<&str> = stderr
        .lines()
        .rev()
        .filter(|line| !line.trim().is_empty())
        .take(STDERR_TAIL_LINES)
        .collect();
    tail.reverse();
    Err(Error::Compose {
        project,
        message: format!(
            "`{shown}` {}{}{}",
            crate::process::describe_exit(output.status),
            if tail.is_empty() { "" } else { ":\n" },
            tail.join("\n")
        ),
    })
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::ffi::OsStr;
    use std::path::Path;

    use stako_manifest::{Check, Manifest, Platform, ResolvedStack, StackFacts};
    use stako_state::StackEntry;

    use super::*;
    use crate::drivers::Drivers;

    const MANIFEST: &str = r#"
version: 1
name: shop
compose:
  file: [docker/compose.yml, docker/compose.override.yml]
  command: podman compose
env:
  DB_PORT: "{{ db.port }}"
services:
  db:
    compose: postgres
    port: 5432
    env:
      ONLY_DB: "yes"
    stop: { timeout: 1500ms }
    health:
      cmd: docker compose exec -T postgres pg_isready
  cache:
    compose: redis
    port: 6379
  replica:
    compose: postgres
  app:
    run: sleep 100
"#;

    fn resolve(yaml: &str) -> ResolvedStack {
        let manifest = Manifest::parse(yaml, Path::new("/work/shop/stako.yaml")).unwrap();
        let facts = StackFacts {
            name: "shop-a1b2".to_owned(),
            id: "ab12cd34".to_owned(),
            dir: "/state/stacks/ab12cd34".into(),
            manifest_dir: "/work/shop".into(),
            ports: manifest
                .port_requests()
                .iter()
                .enumerate()
                .map(|(index, request)| (request.key(), 20000 + index as u16))
                .collect(),
            platform: Platform::current(),
            artifacts: BTreeMap::new(),
        };
        let selected: BTreeSet<String> = manifest.profile_services(None).unwrap();
        manifest.resolve(&facts, &selected).unwrap()
    }

    fn driver(stack: &ResolvedStack) -> ComposeDriver {
        ComposeDriver::new(stack.compose.as_ref().unwrap(), &stack.client_env)
    }

    fn strings(words: &[&str]) -> Vec<String> {
        words.iter().map(|word| (*word).to_owned()).collect()
    }

    fn base() -> Vec<String> {
        strings(&[
            "podman",
            "compose",
            "-p",
            "stako-ab12cd34",
            "-f",
            "/work/shop/docker/compose.yml",
            "-f",
            "/work/shop/docker/compose.override.yml",
        ])
    }

    fn with_base(words: &[&str]) -> Vec<String> {
        let mut argv = base();
        argv.extend(strings(words));
        argv
    }

    #[test]
    fn prepare_creates_every_compose_service_once_with_the_stack_environment() {
        let stack = resolve(MANIFEST);
        let services: Vec<(&str, &ResolvedService)> = ["cache", "db", "replica"]
            .into_iter()
            .map(|name| (name, &stack.services[name]))
            .collect();
        let commands = driver(&stack).prepare(&services).unwrap();
        assert_eq!(commands.len(), 1);
        let create = &commands[0];
        assert_eq!(create.argv, with_base(&["create", "redis", "postgres"]));
        assert_eq!(create.cwd, Path::new("/work/shop/docker"));
        assert_eq!(create.env, stack.client_env);
        assert_eq!(create.env["DB_PORT"], "20001");
        assert_eq!(create.env["COMPOSE_PROJECT_NAME"], "stako-ab12cd34");
        assert!(!create.env.contains_key("ONLY_DB"));
    }

    #[test]
    fn prepare_with_no_services_runs_nothing() {
        let stack = resolve(MANIFEST);
        assert!(driver(&stack).prepare(&[]).unwrap().is_empty());
    }

    #[test]
    fn prepare_rejects_a_run_service() {
        let stack = resolve(MANIFEST);
        let error = driver(&stack)
            .prepare(&[("app", &stack.services["app"])])
            .unwrap_err();
        assert!(
            error.0.contains("`app` is not a `compose` service"),
            "{error}"
        );
    }

    #[test]
    fn launch_runs_the_service_attached_with_its_own_environment() {
        let stack = resolve(MANIFEST);
        let service = &stack.services["db"];
        let launch = driver(&stack).launch("db", service).unwrap();
        assert_eq!(
            launch.argv,
            with_base(&[
                "up",
                "--no-deps",
                "--no-log-prefix",
                "--no-color",
                "--exit-code-from",
                "postgres",
                "postgres",
            ])
        );
        assert_eq!(launch.cwd, Path::new("/work/shop/docker"));
        assert_eq!(launch.env, service.env);
        assert_eq!(launch.env["ONLY_DB"], "yes");
        assert_eq!(launch.env["DB_PORT"], "20001");
    }

    #[test]
    fn launch_rejects_a_run_service() {
        let stack = resolve(MANIFEST);
        assert!(
            driver(&stack)
                .launch("app", &stack.services["app"])
                .is_err()
        );
    }

    #[test]
    fn stop_runs_compose_stop_with_the_timeout_rounded_up_to_seconds() {
        let stack = resolve(MANIFEST);
        let compose = driver(&stack);
        let service = &stack.services["db"];
        let StopAction::Command(stop) = compose.stop("db", service) else {
            panic!("expected a stop command");
        };
        assert_eq!(stop.argv, with_base(&["stop", "-t", "2", "postgres"]));
        assert_eq!(stop.cwd, Path::new("/work/shop/docker"));
        assert_eq!(stop.env, service.env);

        let StopAction::Command(stop) = compose.stop("cache", &stack.services["cache"]) else {
            panic!("expected a stop command");
        };
        assert_eq!(stop.argv, with_base(&["stop", "-t", "10", "redis"]));
    }

    #[test]
    fn whole_seconds_never_rounds_down() {
        assert_eq!(whole_seconds(Duration::from_millis(1)), 1);
        assert_eq!(whole_seconds(Duration::from_millis(1000)), 1);
        assert_eq!(whole_seconds(Duration::from_millis(1001)), 2);
        assert_eq!(whole_seconds(Duration::from_secs(10)), 10);
    }

    #[test]
    fn the_default_command_is_docker_compose() {
        let stack = resolve(&MANIFEST.replace("  command: podman compose\n", ""));
        let launch = driver(&stack)
            .launch("cache", &stack.services["cache"])
            .unwrap();
        assert_eq!(
            launch.argv[..4],
            strings(&["docker", "compose", "-p", "stako-ab12cd34"])
        );
    }

    #[test]
    fn drivers_use_the_compose_driver_for_compose_services() {
        let stack = resolve(MANIFEST);
        let drivers = Drivers::for_stack(&stack);
        let db = drivers.for_service(&stack.services["db"]);
        assert_eq!(db.name(), "compose");
        assert_eq!(
            db.launch("db", &stack.services["db"]).unwrap().argv[0],
            "podman"
        );
        assert_eq!(drivers.for_service(&stack.services["app"]).name(), "run");
    }

    #[test]
    fn health_checks_and_services_get_the_compose_project_and_files() {
        let stack = resolve(MANIFEST);
        for name in ["db", "cache", "app"] {
            let env = &stack.services[name].env;
            assert_eq!(env["COMPOSE_PROJECT_NAME"], "stako-ab12cd34", "{name}");
            assert_eq!(
                env["COMPOSE_FILE"],
                "/work/shop/docker/compose.yml:/work/shop/docker/compose.override.yml",
                "{name}"
            );
        }
        let health = stack.services["db"].health.as_ref().unwrap();
        let Check::Cmd { argv, cwd } = &health.check else {
            panic!("expected a cmd check");
        };
        assert_eq!(argv[..3], strings(&["docker", "compose", "exec"]));
        assert_eq!(cwd, "/work/shop");
    }

    fn entry(source_dir: &str, files: Vec<String>, command: Option<Vec<String>>) -> StackEntry {
        StackEntry {
            id: "ab12cd34".to_owned(),
            name: "shop-a1b2".to_owned(),
            manifest_name: "shop".to_owned(),
            manifest_path: format!("{source_dir}/stako.yaml"),
            source_dir: source_dir.to_owned(),
            profile: None,
            ports: Vec::new(),
            default_ports: false,
            compose_project: "stako-ab12cd34".to_owned(),
            compose_files: files,
            compose_command: command,
            owner: "tester".to_owned(),
            labels: BTreeMap::new(),
            created_at: "2026-12-16T12:00:00Z".to_owned(),
        }
    }

    fn arguments(command: &Command) -> Vec<String> {
        std::iter::once(command.get_program())
            .chain(command.get_args())
            .map(|word| word.to_string_lossy().into_owned())
            .collect()
    }

    fn assert_teardown(command: &Command, compose: &[&str]) {
        let mut expected = strings(compose);
        expected.extend(strings(&[
            "-p",
            "stako-ab12cd34",
            "down",
            "-v",
            "--remove-orphans",
        ]));
        assert_eq!(arguments(command), expected);
        assert_eq!(command.get_current_dir(), Some(Path::new(TEARDOWN_DIR)));
        assert!(Path::new(TEARDOWN_DIR).is_dir());
    }

    #[test]
    fn teardown_runs_down_by_project_name_from_a_directory_that_exists() {
        let source = tempfile::tempdir().unwrap();
        let file = source.path().join("docker-compose.yml");
        std::fs::write(&file, "services: {}\n").unwrap();
        let present = entry(
            source.path().to_str().unwrap(),
            vec![file.to_string_lossy().into_owned()],
            Some(strings(&["podman", "compose"])),
        );
        let command = teardown_command(&present).unwrap();
        assert_teardown(&command, &["podman", "compose"]);
        assert!(!arguments(&command).contains(&"-f".to_owned()));

        let gone = entry(
            "/no/such/source",
            vec!["/no/such/source/docker-compose.yml".to_owned()],
            Some(strings(&["podman", "compose"])),
        );
        assert_teardown(&teardown_command(&gone).unwrap(), &["podman", "compose"]);
    }

    #[test]
    fn teardown_ignores_inherited_compose_variables() {
        let command = teardown_command(&entry(
            "/no/such/source",
            Vec::new(),
            Some(strings(&["docker", "compose"])),
        ))
        .unwrap();
        let removed: Vec<&OsStr> = command
            .get_envs()
            .filter(|(_, value)| value.is_none())
            .map(|(key, _)| key)
            .collect();
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with("COMPOSE_") {
                assert!(removed.contains(&key.as_os_str()), "{key:?} is inherited");
            }
        }
        assert!(command.get_envs().all(|(_, value)| value.is_none()));
    }

    #[test]
    fn teardown_defaults_to_docker_compose_when_only_files_were_recorded() {
        let command = teardown_command(&entry(
            "/no/such/source",
            vec!["/no/such/source/docker-compose.yml".to_owned()],
            None,
        ))
        .unwrap();
        assert_teardown(&command, &["docker", "compose"]);
    }

    #[test]
    fn a_stack_without_compose_has_nothing_to_tear_down() {
        let plain = entry("/no/such/source", Vec::new(), None);
        assert!(teardown_command(&plain).is_none());
        assert!(remove_compose_project(&plain).is_ok());
    }

    #[test]
    fn teardown_refuses_a_project_the_stack_does_not_own() {
        let mut foreign = entry("/no/such/source", Vec::new(), Some(strings(&["true"])));
        foreign.compose_project = "someone-else".to_owned();
        let error = remove_compose_project(&foreign).unwrap_err().to_string();
        assert!(error.contains("refusing"), "{error}");
    }

    #[test]
    fn teardown_reports_a_failing_command_with_its_output() {
        let failing = entry(
            "/no/such/source",
            Vec::new(),
            Some(strings(&[
                "sh",
                "-c",
                "echo 'daemon not running' >&2; exit 3",
                "sh",
            ])),
        );
        let error = remove_compose_project(&failing).unwrap_err().to_string();
        assert!(error.contains("exited with status 3"), "{error}");
        assert!(error.contains("daemon not running"), "{error}");
        assert!(error.contains("stako-ab12cd34"), "{error}");
    }

    #[test]
    fn teardown_reports_a_missing_compose_command() {
        let missing = entry(
            "/no/such/source",
            Vec::new(),
            Some(strings(&["stako-no-such-compose-command"])),
        );
        let error = remove_compose_project(&missing).unwrap_err().to_string();
        assert!(error.contains("could not run"), "{error}");
    }

    #[test]
    fn teardown_succeeds_when_the_command_does() {
        let succeeding = entry("/no/such/source", Vec::new(), Some(strings(&["true"])));
        remove_compose_project(&succeeding).unwrap();
    }
}
