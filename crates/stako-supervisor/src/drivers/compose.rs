use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use stako_manifest::{Driver, ResolvedCompose, ResolvedService};
use stako_state::StackEntry;

use super::{DriverError, LaunchCommand, ServiceDriver, StopAction};
use crate::error::Error;

pub const DEFAULT_COMPOSE_COMMAND: [&str; 2] = ["docker", "compose"];
pub const TEARDOWN_DIR: &str = "/";
pub const COMPOSE_VARIABLE_PREFIX: &str = "COMPOSE_";
const OUTPUT_TAIL_LINES: usize = 10;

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

    fn command(&self, arguments: &[&str]) -> Result<LaunchCommand, DriverError> {
        if self.command.is_empty() {
            return Err(DriverError("the Compose command is empty".to_owned()));
        }
        if self.project.is_empty() {
            return Err(DriverError("the Compose project name is empty".to_owned()));
        }
        if self.files.is_empty() || self.files.iter().any(String::is_empty) {
            return Err(DriverError(
                "the stack names no Compose file, or an empty one".to_owned(),
            ));
        }
        let mut argv = self.command.clone();
        argv.push("-p".to_owned());
        argv.push(self.project.clone());
        for file in &self.files {
            argv.push("-f".to_owned());
            argv.push(file.clone());
        }
        argv.extend(arguments.iter().map(|word| (*word).to_owned()));
        Ok(LaunchCommand {
            argv,
            cwd: self.cwd.clone(),
            env: self.client_env.clone(),
            env_remove: Vec::new(),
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

pub(crate) fn compose_variables(keys: impl IntoIterator<Item = OsString>) -> Vec<String> {
    let mut names: Vec<String> = keys
        .into_iter()
        .filter_map(|key| key.into_string().ok())
        .filter(|key| key.starts_with(COMPOSE_VARIABLE_PREFIX))
        .collect();
    names.sort();
    names.dedup();
    names
}

pub(crate) fn inherited_compose_variables() -> Vec<String> {
    compose_variables(std::env::vars_os().map(|(key, _)| key))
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
        let mut arguments = vec!["up", "--no-start", "--no-deps"];
        arguments.extend(targets);
        Ok(vec![self.command(&arguments)?])
    }

    fn launch(&self, name: &str, service: &ResolvedService) -> Result<LaunchCommand, DriverError> {
        let target = compose_service(name, service)?;
        self.command(&[
            "up",
            "--no-deps",
            "--no-log-prefix",
            "--no-color",
            "--exit-code-from",
            target,
            target,
        ])
    }

    fn stop(&self, name: &str, service: &ResolvedService) -> StopAction {
        let seconds = whole_seconds(service.stop.timeout()).to_string();
        match compose_service(name, service)
            .and_then(|target| self.command(&["stop", "-t", &seconds, target]))
        {
            Ok(command) => StopAction::Command(command),
            Err(_) => StopAction::Signal(service.stop.signal),
        }
    }
}

pub(crate) fn output_tail(output: &Output) -> String {
    let pick = |bytes: &[u8]| {
        let text = String::from_utf8_lossy(bytes);
        let mut tail: Vec<String> = text
            .lines()
            .rev()
            .filter(|line| !line.trim().is_empty())
            .take(OUTPUT_TAIL_LINES)
            .map(str::to_owned)
            .collect();
        tail.reverse();
        tail
    };
    let stderr = pick(&output.stderr);
    if stderr.is_empty() {
        pick(&output.stdout).join("\n")
    } else {
        stderr.join("\n")
    }
}

fn uses_compose(entry: &StackEntry) -> bool {
    entry.compose_command.is_some() || !entry.compose_files.is_empty()
}

fn teardown_error(entry: &StackEntry, message: impl Into<String>) -> Error {
    Error::Compose {
        project: entry.compose_project.clone(),
        message: message.into(),
    }
}

pub(crate) fn teardown_command(
    entry: &StackEntry,
    inherited: impl IntoIterator<Item = OsString>,
) -> Result<Command, Error> {
    if !stako_state::is_valid_stack_id(&entry.id) {
        return Err(teardown_error(
            entry,
            format!(
                "refusing to remove it: `{}` is not a valid stack id",
                entry.id
            ),
        ));
    }
    let expected = StackEntry::compose_project_for(&entry.id);
    if entry.compose_project != expected {
        return Err(teardown_error(
            entry,
            format!(
                "refusing to remove it, because stack {} owns only the project `{expected}`",
                entry.id
            ),
        ));
    }
    let compose = match &entry.compose_command {
        Some(command) if command.is_empty() || command[0].is_empty() => {
            return Err(teardown_error(
                entry,
                "the recorded Compose command is empty",
            ));
        }
        Some(command) => command.clone(),
        None => DEFAULT_COMPOSE_COMMAND.map(str::to_owned).to_vec(),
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
    for key in compose_variables(inherited) {
        command.env_remove(key);
    }
    Ok(command)
}

pub fn remove_compose_project(entry: &StackEntry) -> Result<(), Error> {
    if !uses_compose(entry) {
        return Ok(());
    }
    let mut command = teardown_command(entry, std::env::vars_os().map(|(key, _)| key))?;
    let shown = std::iter::once(command.get_program())
        .chain(command.get_args())
        .map(|word| word.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(" ");
    let output = command
        .output()
        .map_err(|error| teardown_error(entry, format!("could not run `{shown}`: {error}")))?;
    if output.status.success() {
        return Ok(());
    }
    let tail = output_tail(&output);
    Err(teardown_error(
        entry,
        format!(
            "`{shown}` {}{}{tail}",
            crate::process::describe_exit(output.status),
            if tail.is_empty() { "" } else { ":\n" },
        ),
    ))
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::ffi::{OsStr, OsString};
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
  command: compose-wrapper --context dev
env:
  DB_PORT: "{{ db.port }}"
services:
  db:
    compose: postgres
    port: 5432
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
    env:
      ONLY_APP: "yes"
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

    fn with_base(words: &[&str]) -> Vec<String> {
        let mut argv = strings(&[
            "compose-wrapper",
            "--context",
            "dev",
            "-p",
            "stako-ab12cd34",
            "-f",
            "/work/shop/docker/compose.yml",
            "-f",
            "/work/shop/docker/compose.override.yml",
        ]);
        argv.extend(strings(words));
        argv
    }

    fn assert_stack_command(command: &LaunchCommand, stack: &ResolvedStack) {
        assert_eq!(command.cwd, Path::new("/work/shop/docker"));
        assert_eq!(command.env, stack.client_env);
        assert_eq!(command.env["DB_PORT"], "20001");
        assert_eq!(command.env["COMPOSE_PROJECT_NAME"], "stako-ab12cd34");
        assert_eq!(
            command.env["COMPOSE_FILE"],
            "/work/shop/docker/compose.yml:/work/shop/docker/compose.override.yml"
        );
        assert!(!command.env.contains_key("ONLY_APP"));
    }

    #[test]
    fn prepare_creates_only_the_given_compose_services_once_each() {
        let stack = resolve(MANIFEST);
        let services: Vec<(&str, &ResolvedService)> = ["cache", "db", "replica"]
            .into_iter()
            .map(|name| (name, &stack.services[name]))
            .collect();
        let commands = driver(&stack).prepare(&services).unwrap();
        assert_eq!(commands.len(), 1);
        assert_eq!(
            commands[0].argv,
            with_base(&["up", "--no-start", "--no-deps", "redis", "postgres"])
        );
        assert_stack_command(&commands[0], &stack);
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
    fn launch_runs_the_service_attached_with_the_stack_environment() {
        let stack = resolve(MANIFEST);
        let launch = driver(&stack).launch("db", &stack.services["db"]).unwrap();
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
        assert_stack_command(&launch, &stack);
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
        let StopAction::Command(stop) = compose.stop("db", &stack.services["db"]) else {
            panic!("expected a stop command");
        };
        assert_eq!(stop.argv, with_base(&["stop", "-t", "2", "postgres"]));
        assert_stack_command(&stop, &stack);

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
        let stack = resolve(&MANIFEST.replace("  command: compose-wrapper --context dev\n", ""));
        let launch = driver(&stack)
            .launch("cache", &stack.services["cache"])
            .unwrap();
        assert_eq!(
            launch.argv[..4],
            strings(&["docker", "compose", "-p", "stako-ab12cd34"])
        );
    }

    #[test]
    fn commands_are_refused_without_a_command_project_or_file() {
        let stack = resolve(MANIFEST);
        let compose = stack.compose.clone().unwrap();
        let broken = [
            ResolvedCompose {
                command: Vec::new(),
                ..compose.clone()
            },
            ResolvedCompose {
                project: String::new(),
                ..compose.clone()
            },
            ResolvedCompose {
                files: Vec::new(),
                ..compose.clone()
            },
            ResolvedCompose {
                files: vec![String::new()],
                ..compose
            },
        ];
        for compose in broken {
            let driver = ComposeDriver::new(&compose, &stack.client_env);
            let db = &stack.services["db"];
            assert!(driver.launch("db", db).is_err(), "{compose:?}");
            assert!(driver.prepare(&[("db", db)]).is_err(), "{compose:?}");
            assert_eq!(
                driver.stop("db", db),
                StopAction::Signal(db.stop.signal),
                "{compose:?}"
            );
        }
    }

    #[test]
    fn drivers_use_the_compose_driver_for_compose_services() {
        let stack = resolve(MANIFEST);
        let drivers = Drivers::for_stack(&stack);
        let db = drivers.for_service(&stack.services["db"]);
        assert_eq!(db.name(), "compose");
        assert_eq!(
            db.launch("db", &stack.services["db"]).unwrap().argv[0],
            "compose-wrapper"
        );
        assert_eq!(drivers.for_service(&stack.services["app"]).name(), "run");
    }

    #[test]
    fn health_checks_of_compose_services_reach_the_stack_project() {
        let stack = resolve(MANIFEST);
        let db = &stack.services["db"];
        let launch = driver(&stack).launch("db", db).unwrap();
        assert_eq!(launch.env["COMPOSE_PROJECT_NAME"], "stako-ab12cd34");
        assert_eq!(
            launch.env["COMPOSE_FILE"],
            "/work/shop/docker/compose.yml:/work/shop/docker/compose.override.yml"
        );
        let Check::Cmd { argv, cwd } = &db.health.as_ref().unwrap().check else {
            panic!("expected a cmd check");
        };
        assert_eq!(argv[..3], strings(&["docker", "compose", "exec"]));
        assert_eq!(cwd, "/work/shop");
        let app = &stack.services["app"].env;
        assert_eq!(app["COMPOSE_PROJECT_NAME"], "stako-ab12cd34");
        assert_eq!(app["COMPOSE_FILE"], launch.env["COMPOSE_FILE"]);
    }

    #[test]
    fn only_compose_variables_are_picked_from_the_inherited_environment() {
        let keys = [
            "COMPOSE_PROFILES",
            "PATH",
            "COMPOSE_ENV_FILES",
            "DOCKER_HOST",
            "COMPOSE_PATH_SEPARATOR",
            "COMPOSE_PROFILES",
            "MY_COMPOSE_FILE",
        ]
        .map(OsString::from);
        assert_eq!(
            compose_variables(keys),
            [
                "COMPOSE_ENV_FILES",
                "COMPOSE_PATH_SEPARATOR",
                "COMPOSE_PROFILES"
            ]
        );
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

    fn teardown(entry: &StackEntry) -> Command {
        teardown_command(entry, Vec::new()).unwrap()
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

    fn wrapper() -> Option<Vec<String>> {
        Some(strings(&["compose-wrapper", "--context", "dev"]))
    }

    #[test]
    fn teardown_runs_down_by_project_name_from_a_directory_that_exists() {
        let source = tempfile::tempdir().unwrap();
        let file = source.path().join("docker-compose.yml");
        std::fs::write(&file, "services: {}\n").unwrap();
        let present = entry(
            source.path().to_str().unwrap(),
            vec![file.to_string_lossy().into_owned()],
            wrapper(),
        );
        let command = teardown(&present);
        assert_teardown(&command, &["compose-wrapper", "--context", "dev"]);
        assert!(!arguments(&command).contains(&"-f".to_owned()));

        let gone = entry(
            "/no/such/source",
            vec!["/no/such/source/docker-compose.yml".to_owned()],
            wrapper(),
        );
        assert_teardown(&teardown(&gone), &["compose-wrapper", "--context", "dev"]);
    }

    #[test]
    fn teardown_drops_inherited_compose_variables() {
        let inherited = [
            "COMPOSE_FILE",
            "COMPOSE_PROJECT_NAME",
            "COMPOSE_PROFILES",
            "COMPOSE_ENV_FILES",
            "PATH",
            "DOCKER_HOST",
        ]
        .map(OsString::from);
        let command =
            teardown_command(&entry("/no/such/source", Vec::new(), wrapper()), inherited).unwrap();
        let mut removed: Vec<&OsStr> = command
            .get_envs()
            .filter(|(_, value)| value.is_none())
            .map(|(key, _)| key)
            .collect();
        removed.sort();
        assert_eq!(
            removed,
            [
                "COMPOSE_ENV_FILES",
                "COMPOSE_FILE",
                "COMPOSE_PROFILES",
                "COMPOSE_PROJECT_NAME"
            ]
            .map(OsStr::new)
        );
        assert!(command.get_envs().all(|(_, value)| value.is_none()));
    }

    #[test]
    fn teardown_defaults_to_docker_compose_when_only_files_were_recorded() {
        let command = teardown(&entry(
            "/no/such/source",
            vec!["/no/such/source/docker-compose.yml".to_owned()],
            None,
        ));
        assert_teardown(&command, &["docker", "compose"]);
    }

    #[test]
    fn a_stack_without_compose_has_nothing_to_tear_down() {
        let mut plain = entry("/no/such/source", Vec::new(), None);
        remove_compose_project(&plain).unwrap();
        plain.compose_project = String::new();
        remove_compose_project(&plain).unwrap();
    }

    fn refused(entry: &StackEntry, fragment: &str) {
        let error = remove_compose_project(entry).unwrap_err().to_string();
        assert!(error.contains(fragment), "{error}");
    }

    #[test]
    fn teardown_refuses_a_project_the_stack_does_not_own() {
        let mut foreign = entry("/no/such/source", Vec::new(), Some(strings(&["true"])));
        foreign.compose_project = "someone-else".to_owned();
        refused(&foreign, "owns only the project `stako-ab12cd34`");
    }

    #[test]
    fn teardown_refuses_an_empty_project_of_a_compose_stack() {
        let mut empty = entry("/no/such/source", Vec::new(), Some(strings(&["true"])));
        empty.compose_project = String::new();
        refused(&empty, "owns only the project");
    }

    #[test]
    fn teardown_refuses_an_invalid_stack_id() {
        let mut invalid = entry("/no/such/source", Vec::new(), Some(strings(&["true"])));
        invalid.id = String::new();
        invalid.compose_project = "stako-".to_owned();
        refused(&invalid, "not a valid stack id");
    }

    #[test]
    fn teardown_refuses_an_empty_compose_command() {
        for command in [Vec::new(), strings(&[""])] {
            let empty = entry("/no/such/source", Vec::new(), Some(command));
            refused(&empty, "the recorded Compose command is empty");
        }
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
    fn teardown_reports_stdout_when_stderr_is_empty() {
        let failing = entry(
            "/no/such/source",
            Vec::new(),
            Some(strings(&[
                "sh",
                "-c",
                "echo 'told on stdout'; exit 4",
                "sh",
            ])),
        );
        let error = remove_compose_project(&failing).unwrap_err().to_string();
        assert!(error.contains("exited with status 4"), "{error}");
        assert!(error.contains("told on stdout"), "{error}");
    }

    #[test]
    fn teardown_reports_a_missing_compose_command() {
        let missing = entry(
            "/no/such/source",
            Vec::new(),
            Some(strings(&["stako-no-such-compose-command"])),
        );
        refused(&missing, "could not run");
    }

    #[test]
    fn teardown_succeeds_when_the_command_does() {
        let succeeding = entry("/no/such/source", Vec::new(), Some(strings(&["true"])));
        remove_compose_project(&succeeding).unwrap();
    }
}
