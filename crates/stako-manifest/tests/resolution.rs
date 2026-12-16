mod support;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use stako_manifest::{
    Check, Condition, Driver, Expect, Kind, Platform, PortKey, PortRequest, ResolveError, Restart,
    Signal,
};
use support::{facts, manifest_with, resolve, service, valid};

fn argv(stack: &stako_manifest::ResolvedStack, name: &str) -> Vec<String> {
    match &service(stack, name).driver {
        Driver::Run { argv, .. } => argv.clone(),
        other => panic!("`{name}` is not a run service: {other:?}"),
    }
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

#[test]
fn port_shorthand_is_the_main_port() {
    let manifest = valid(&manifest_with(
        "  web:\n    run: x\n    ports:\n      http: 8081\n      admin: 9000\n  api:\n    run: x\n    port: 4000\n",
    ));
    assert_eq!(
        manifest.port_requests(),
        vec![
            PortRequest {
                service: "api".into(),
                name: "main".into(),
                default: 4000
            },
            PortRequest {
                service: "web".into(),
                name: "admin".into(),
                default: 9000
            },
            PortRequest {
                service: "web".into(),
                name: "http".into(),
                default: 8081
            },
        ]
    );
}

#[test]
fn port_requests_are_sorted_by_service_then_port_name() {
    let manifest = valid(&manifest_with(
        "  zeta:\n    run: x\n    port: 1\n  alpha:\n    run: x\n    ports:\n      zz: 2\n      aa: 3\n  mid:\n    run: x\n",
    ));
    let keys: Vec<(String, String)> = manifest
        .port_requests()
        .into_iter()
        .map(|request| (request.service, request.name))
        .collect();
    assert_eq!(
        keys,
        vec![
            ("alpha".into(), "aa".into()),
            ("alpha".into(), "zz".into()),
            ("zeta".into(), "main".into()),
        ]
    );
}

#[test]
fn references_resolve_to_stack_facts() {
    let manifest = valid(
        "version: 1\nname: x\nenv:\n  SHARED: shared\nservices:\n  db:\n    run: x\n    port: 5432\n  web:\n    run: x\n    ports:\n      http: 8081\n      admin: 9000\n    url: \"http://127.0.0.1:{{ self.ports.http }}\"\n  api:\n    build: make\n    artifact: out/api\n    run: \"{{ self.artifact }}\"\n    port: 4000\n    url: \"http://127.0.0.1:{{ self.port }}\"\n    env:\n      SELF_PORT: \"{{ self.port }}\"\n      SELF_URL: \"{{ self.url }}\"\n      SELF_ARTIFACT: \"{{ self.artifact }}\"\n      DB_PORT: \"{{ db.port }}\"\n      WEB_ADMIN: \"{{ web.ports.admin }}\"\n      WEB_URL: \"{{ web.url }}\"\n      FROM_ENV: \"{{ env.SHARED }}\"\n      NAME: \"{{ stack.name }}\"\n      ID: \"{{ stack.id }}\"\n      DIR: \"{{ stack.dir }}\"\n      MANIFEST: \"{{ manifest.dir }}\"\n",
    );
    let mut facts = facts(&manifest, Platform::Linux);
    facts.ports = BTreeMap::from([
        (PortKey::new("api", "main"), 21000),
        (PortKey::new("db", "main"), 21001),
        (PortKey::new("web", "admin"), 21002),
        (PortKey::new("web", "http"), 21003),
    ]);
    facts.artifacts.insert(
        "api".into(),
        PathBuf::from("/state/stacks/ab12cd34/artifacts/api.1"),
    );
    let stack = manifest
        .resolve(&facts, &support::all_services(&manifest))
        .unwrap();
    let env = &service(&stack, "api").env;
    let expected = [
        ("SELF_PORT", "21000"),
        ("SELF_URL", "http://127.0.0.1:21000"),
        ("SELF_ARTIFACT", "/state/stacks/ab12cd34/artifacts/api.1"),
        ("DB_PORT", "21001"),
        ("WEB_ADMIN", "21002"),
        ("WEB_URL", "http://127.0.0.1:21003"),
        ("FROM_ENV", "shared"),
        ("NAME", "test-stack"),
        ("ID", "ab12cd34"),
        ("DIR", "/state/stacks/ab12cd34"),
        ("MANIFEST", "/work/project"),
    ];
    for (name, value) in expected {
        assert_eq!(env.get(name).map(String::as_str), Some(value), "{name}");
    }
    assert_eq!(
        argv(&stack, "api"),
        strings(&["/state/stacks/ab12cd34/artifacts/api.1"])
    );
    assert_eq!(
        service(&stack, "api").artifact,
        Some(String::from("/state/stacks/ab12cd34/artifacts/api.1"))
    );
    assert_eq!(
        service(&stack, "web").ports,
        BTreeMap::from([("admin".into(), 21002), ("http".into(), 21003)])
    );
}

#[test]
fn escaped_braces_stay_literal() {
    let stack = resolve(&manifest_with(
        "  a:\n    run: x\n    port: 4000\n    env:\n      LITERAL: \"\\\\{{ self.port }} is {{ self.port }}\"\n",
    ));
    assert_eq!(
        service(&stack, "a").env["LITERAL"],
        "{{ self.port }} is 20000"
    );
}

#[test]
fn json_bodies_keep_single_braces() {
    let stack = resolve(&manifest_with(
        "  a:\n    run: x\n    port: 4000\n    url: \"http://127.0.0.1:{{ self.port }}\"\n    health:\n      http:\n        path: /graphql\n        method: POST\n        headers:\n          Content-Type: application/json\n        body: '{\"query\":\"{ __typename }\",\"port\":{{self.port}}}'\n        expect: [200, 204]\n",
    ));
    let health = service(&stack, "a").health.clone().unwrap();
    assert_eq!(
        health.check,
        Check::Http {
            url: "http://127.0.0.1:20000/graphql".into(),
            method: "POST".into(),
            headers: BTreeMap::from([("Content-Type".into(), "application/json".into())]),
            body: Some(r#"{"query":"{ __typename }","port":20000}"#.into()),
            expect: Expect::Statuses {
                statuses: vec![200, 204]
            },
        }
    );
}

#[test]
fn http_shorthand_is_a_get_relative_to_the_url() {
    let stack = resolve(&manifest_with(
        "  a:\n    run: x\n    port: 4000\n    url: \"http://127.0.0.1:{{ self.port }}/\"\n    health:\n      http: healthz\n",
    ));
    let health = service(&stack, "a").health.clone().unwrap();
    assert_eq!(
        health.check,
        Check::Http {
            url: "http://127.0.0.1:20000/healthz".into(),
            method: "GET".into(),
            headers: BTreeMap::new(),
            body: None,
            expect: Expect::AnySuccess,
        }
    );
    assert_eq!(health.interval(), Duration::from_secs(1));
    assert_eq!(health.timeout(), Duration::from_secs(60));
}

#[test]
fn http_checks_can_use_a_full_url_and_a_single_status() {
    let stack = resolve(&manifest_with(
        "  a:\n    run: x\n    ports:\n      admin: 9000\n    health:\n      http:\n        url: \"http://127.0.0.1:{{ self.ports.admin }}/ready\"\n        expect: 302\n",
    ));
    match &service(&stack, "a").health.as_ref().unwrap().check {
        Check::Http { url, expect, .. } => {
            assert_eq!(url, "http://127.0.0.1:20000/ready");
            assert_eq!(
                expect,
                &Expect::Statuses {
                    statuses: vec![302]
                }
            );
            assert!(expect.accepts(302));
            assert!(!expect.accepts(200));
        }
        other => panic!("{other:?}"),
    }
    assert!(Expect::AnySuccess.accepts(204));
    assert!(!Expect::AnySuccess.accepts(302));
}

#[test]
fn tcp_takes_an_integer_or_a_template() {
    let stack = resolve(&manifest_with(
        "  a:\n    run: x\n    port: 4000\n    health:\n      tcp: \"{{ self.port }}\"\n  b:\n    run: x\n    health:\n      tcp: 6000\n  c:\n    run: x\n    health:\n      tcp: \"7000\"\n",
    ));
    let port = |name: &str| match &service(&stack, name).health.as_ref().unwrap().check {
        Check::Tcp { port } => *port,
        other => panic!("{other:?}"),
    };
    assert_eq!(port("a"), 20000);
    assert_eq!(port("b"), 6000);
    assert_eq!(port("c"), 7000);
}

#[test]
fn tcp_templates_that_are_not_ports_fail_to_resolve() {
    let manifest = valid(
        "version: 1\nname: x\nenv:\n  HOST: localhost\nservices:\n  a:\n    run: x\n    health:\n      tcp: \"{{ env.HOST }}\"\n",
    );
    let error = manifest
        .resolve(
            &facts(&manifest, Platform::Linux),
            &support::all_services(&manifest),
        )
        .unwrap_err();
    assert!(
        matches!(error, ResolveError::InvalidTcpPort { .. }),
        "{error}"
    );
}

#[test]
fn cmd_and_log_checks_resolve() {
    let stack = resolve(&manifest_with(
        "  a:\n    run: x\n    port: 4000\n    health:\n      cmd: [pg_isready, -p, \"{{ self.port }}\"]\n      interval: 250ms\n      timeout: 2m\n  b:\n    run: x\n    port: 4001\n    health:\n      log: \"listening on {{ self.port }}\"\n",
    ));
    let a = service(&stack, "a").health.clone().unwrap();
    assert_eq!(
        a.check,
        Check::Cmd {
            argv: strings(&["pg_isready", "-p", "20000"]),
            cwd: String::from("/work/project"),
        }
    );
    assert_eq!(a.interval(), Duration::from_millis(250));
    assert_eq!(a.timeout(), Duration::from_secs(120));
    assert_eq!(
        service(&stack, "b").health.as_ref().unwrap().check,
        Check::Log {
            pattern: "listening on 20001".into()
        }
    );
}

#[test]
fn durations_accept_every_unit() {
    let stack = resolve(&manifest_with(
        "  a:\n    run: x\n    health:\n      log: x\n      interval: 500ms\n      timeout: 1h\n    stop:\n      timeout: 30s\n",
    ));
    let a = service(&stack, "a");
    assert_eq!(
        a.health.as_ref().unwrap().interval(),
        Duration::from_millis(500)
    );
    assert_eq!(
        a.health.as_ref().unwrap().timeout(),
        Duration::from_secs(3600)
    );
    assert_eq!(a.stop.timeout(), Duration::from_secs(30));
}

#[test]
fn string_commands_split_like_a_shell_without_one() {
    let stack = resolve(&manifest_with(
        "  a:\n    run: \"server --name 'my api' --greeting \\\"hi there\\\" $HOME *.txt | cat\"\n",
    ));
    assert_eq!(
        argv(&stack, "a"),
        strings(&[
            "server",
            "--name",
            "my api",
            "--greeting",
            "hi there",
            "$HOME",
            "*.txt",
            "|",
            "cat"
        ])
    );
}

#[test]
fn list_commands_are_used_as_is() {
    let stack = resolve(&manifest_with(
        "  a:\n    run: [sh, -c, \"echo 'a b' | cat\"]\n",
    ));
    assert_eq!(
        argv(&stack, "a"),
        strings(&["sh", "-c", "echo 'a b' | cat"])
    );
}

#[test]
fn template_values_stay_one_argument() {
    let manifest = valid(&manifest_with(
        "  a:\n    run: \"tool --dir {{ stack.dir }}/data --name={{ stack.name }}\"\n",
    ));
    let mut facts = facts(&manifest, Platform::Linux);
    facts.dir = PathBuf::from("/state/with space");
    facts.name = "it's".into();
    let stack = manifest
        .resolve(&facts, &support::all_services(&manifest))
        .unwrap();
    assert_eq!(
        argv(&stack, "a"),
        strings(&["tool", "--dir", "/state/with space/data", "--name=it's"])
    );
}

#[test]
fn after_list_waits_for_healthy_services_and_completed_tasks() {
    let stack = resolve(&manifest_with(
        "  db:\n    run: x\n  migrate:\n    kind: task\n    run: x\n  api:\n    run: x\n    after: [db, migrate]\n  web:\n    run: x\n    after:\n      api: started\n      migrate: completed\n",
    ));
    assert_eq!(
        service(&stack, "api").after,
        BTreeMap::from([
            ("db".into(), Condition::Healthy),
            ("migrate".into(), Condition::Completed)
        ])
    );
    assert_eq!(
        service(&stack, "web").after,
        BTreeMap::from([
            ("api".into(), Condition::Started),
            ("migrate".into(), Condition::Completed)
        ])
    );
}

#[test]
fn defaults_depend_on_kind() {
    let stack = resolve(&manifest_with(
        "  db:\n    run: x\n  migrate:\n    kind: task\n    run: x\n  worker:\n    run: x\n    restart: always\n    stop:\n      signal: SIGINT\n",
    ));
    let db = service(&stack, "db");
    assert_eq!(db.kind, Kind::Service);
    assert_eq!(db.restart, Restart::OnFailure);
    assert_eq!(db.stop.signal, Signal::Term);
    assert_eq!(db.stop.timeout(), Duration::from_secs(10));
    let migrate = service(&stack, "migrate");
    assert_eq!(migrate.kind, Kind::Task);
    assert_eq!(migrate.restart, Restart::Never);
    let worker = service(&stack, "worker");
    assert_eq!(worker.restart, Restart::Always);
    assert_eq!(worker.stop.signal, Signal::Int);
}

#[test]
fn cwd_is_relative_to_the_manifest() {
    let stack = resolve(&manifest_with(
        "  a:\n    run: x\n  b:\n    run: x\n    cwd: ./sub/../web\n",
    ));
    let cwd = |name: &str| match &service(&stack, name).driver {
        Driver::Run { cwd, .. } => cwd.clone(),
        other => panic!("{other:?}"),
    };
    assert_eq!(cwd("a"), String::from("/work/project"));
    assert_eq!(cwd("b"), String::from("/work/project/web"));
}

#[test]
fn service_env_is_layered_over_top_level_env() {
    let stack = resolve(
        "version: 1\nname: x\nenv:\n  A: top\n  B: top\nservices:\n  s:\n    run: x\n    env:\n      B: service\n      C: \"{{ env.A }}-c\"\n",
    );
    let env = &service(&stack, "s").env;
    assert_eq!(env["A"], "top");
    assert_eq!(env["B"], "service");
    assert_eq!(env["C"], "top-c");
    assert_eq!(stack.client_env["B"], "top");
    assert!(!stack.client_env.contains_key("C"));
}

#[test]
fn scalar_env_values_are_used_as_written() {
    let stack = resolve(&manifest_with(
        "  a:\n    run: x\n    env:\n      N: 1\n      F: 1.5\n      B: true\n",
    ));
    let env = &service(&stack, "a").env;
    assert_eq!(env["N"], "1");
    assert_eq!(env["F"], "1.5");
    assert_eq!(env["B"], "true");
}

#[test]
fn built_in_variables_are_set_for_services_and_clients() {
    let stack = resolve(&manifest_with("  a:\n    run: x\n"));
    for env in [&service(&stack, "a").env, &stack.client_env] {
        assert_eq!(env["STAKO_STACK"], "test-stack");
        assert_eq!(env["STAKO_STACK_ID"], "ab12cd34");
        assert_eq!(env["STAKO_STACK_DIR"], "/state/stacks/ab12cd34");
        assert!(!env.contains_key("COMPOSE_PROJECT_NAME"));
        assert!(!env.contains_key("COMPOSE_FILE"));
    }
    assert!(stack.compose.is_none());
}

#[test]
fn compose_manifests_get_a_project_per_stack() {
    let stack = resolve(
        "version: 1\nname: x\ncompose:\n  file: [compose.yml, ../shared/extra.yml]\n  command: podman compose\nservices:\n  db:\n    compose: postgres\n",
    );
    let compose = stack.compose.clone().unwrap();
    assert_eq!(compose.project, "stako-ab12cd34");
    assert_eq!(
        compose.files,
        vec![
            String::from("/work/project/compose.yml"),
            String::from("/work/shared/extra.yml")
        ]
    );
    assert_eq!(compose.command, strings(&["podman", "compose"]));
    for env in [&service(&stack, "db").env, &stack.client_env] {
        assert_eq!(env["COMPOSE_PROJECT_NAME"], "stako-ab12cd34");
        assert_eq!(
            env["COMPOSE_FILE"],
            "/work/project/compose.yml:/work/shared/extra.yml"
        );
    }
    assert_eq!(
        service(&stack, "db").driver,
        Driver::Compose {
            service: "postgres".into()
        }
    );
}

#[test]
fn compose_defaults_to_docker_compose() {
    let stack = resolve(
        "version: 1\nname: x\ncompose:\n  file: compose.yml\nservices:\n  db:\n    compose: db\n",
    );
    let compose = stack.compose.unwrap();
    assert_eq!(compose.command, strings(&["docker", "compose"]));
    assert_eq!(
        compose.files,
        vec![String::from("/work/project/compose.yml")]
    );
}

const PLATFORM_MANIFEST: &str = "version: 1\nname: x\nservices:\n  api:\n    run: base\n    cwd: base-dir\n    env:\n      SHARED: base\n      KEEP: kept\n    platform:\n      macos:\n        env:\n          SHARED: mac\n          MAC_ONLY: \"1\"\n      linux:\n        run: [linux-run, \"--flag\"]\n        cwd: linux-dir\n        env:\n          SHARED: linux\n";

#[test]
fn the_current_platform_block_is_merged() {
    let manifest = valid(PLATFORM_MANIFEST);

    let mac = manifest
        .resolve(
            &facts(&manifest, Platform::Macos),
            &support::all_services(&manifest),
        )
        .unwrap();
    let api = service(&mac, "api");
    assert_eq!(
        api.driver,
        Driver::Run {
            argv: strings(&["base"]),
            cwd: String::from("/work/project/base-dir")
        }
    );
    assert_eq!(api.env["SHARED"], "mac");
    assert_eq!(api.env["MAC_ONLY"], "1");
    assert_eq!(api.env["KEEP"], "kept");

    let linux = manifest
        .resolve(
            &facts(&manifest, Platform::Linux),
            &support::all_services(&manifest),
        )
        .unwrap();
    let api = service(&linux, "api");
    assert_eq!(
        api.driver,
        Driver::Run {
            argv: strings(&["linux-run", "--flag"]),
            cwd: String::from("/work/project/linux-dir")
        }
    );
    assert_eq!(api.env["SHARED"], "linux");
    assert_eq!(api.env["KEEP"], "kept");
    assert!(!api.env.contains_key("MAC_ONLY"));
}

#[test]
fn platform_block_references_are_checked_on_every_platform() {
    let problems = support::problems(&manifest_with(
        "  a:\n    run: x\n    platform:\n      macos:\n        env:\n          P: \"{{ ghost.port }}\"\n      linux:\n        run: \"{{ phantom.url }}\"\n",
    ));
    let found = |path: &str, fragment: &str| {
        problems
            .iter()
            .any(|problem| problem.path == path && problem.message.contains(fragment))
    };
    assert!(
        found(
            "services.a.platform.macos.env.P",
            "there is no service `ghost`"
        ),
        "{}",
        support::render(&problems)
    );
    assert!(
        found(
            "services.a.platform.linux.run",
            "there is no service `phantom`"
        ),
        "{}",
        support::render(&problems)
    );
}

#[test]
fn missing_ports_and_artifacts_are_resolve_errors() {
    let manifest = valid(&manifest_with(
        "  a:\n    build: make\n    artifact: out/a\n    run: \"{{ self.artifact }}\"\n    port: 4000\n",
    ));
    let mut without_artifact = facts(&manifest, Platform::Linux);
    assert_eq!(
        manifest
            .resolve(&without_artifact, &support::all_services(&manifest))
            .unwrap_err(),
        ResolveError::MissingArtifact("a".into())
    );
    without_artifact
        .artifacts
        .insert("a".into(), "/pinned/a.1".into());
    without_artifact.ports.clear();
    assert_eq!(
        manifest
            .resolve(&without_artifact, &support::all_services(&manifest))
            .unwrap_err(),
        ResolveError::MissingPort(PortKey::new("a", "main"))
    );
}

#[test]
fn profiles_select_services_and_their_dependencies() {
    let manifest = valid(
        "version: 1\nname: x\nservices:\n  db:\n    run: x\n  cache:\n    run: x\n  migrate:\n    kind: task\n    run: x\n    after: [db]\n  api:\n    run: x\n    after:\n      migrate: completed\n      cache: started\n  web:\n    run: x\nprofiles:\n  test: [migrate]\n  api: [api]\n  empty: []\n",
    );
    let names = |profile: Option<&str>| -> Vec<String> {
        manifest
            .profile_services(profile)
            .unwrap()
            .into_iter()
            .collect()
    };
    assert_eq!(
        names(None),
        strings(&["api", "cache", "db", "migrate", "web"])
    );
    assert_eq!(names(Some("test")), strings(&["db", "migrate"]));
    assert_eq!(
        names(Some("api")),
        strings(&["api", "cache", "db", "migrate"])
    );
    assert!(names(Some("empty")).is_empty());
    let error = manifest.profile_services(Some("nope")).unwrap_err();
    assert_eq!(error.known, strings(&["api", "empty", "test"]));
    assert!(error.to_string().contains("unknown profile `nope`"));
}

#[test]
fn builds_are_listed_once_per_distinct_command() {
    let manifest = valid(&manifest_with(
        "  a:\n    build: cargo build --bins\n    artifact: target/debug/a\n    run: x\n  b:\n    build: [cargo, build, --bins]\n    artifact: ../target/debug/b\n    run: x\n  c:\n    build: make c\n    run: x\n  d:\n    run: x\n",
    ));
    let builds = manifest.builds();
    assert_eq!(builds.len(), 2);
    assert_eq!(builds[0].argv, strings(&["cargo", "build", "--bins"]));
    assert_eq!(builds[0].cwd, PathBuf::from("/work/project"));
    let targets: Vec<(&str, Option<PathBuf>)> = builds[0]
        .targets
        .iter()
        .map(|target| (target.service.as_str(), target.artifact.clone()))
        .collect();
    assert_eq!(
        targets,
        vec![
            ("a", Some(PathBuf::from("/work/project/target/debug/a"))),
            ("b", Some(PathBuf::from("/work/target/debug/b"))),
        ]
    );
    assert_eq!(builds[1].argv, strings(&["make", "c"]));
    assert_eq!(builds[1].targets[0].artifact, None);
}

#[test]
fn resolved_stacks_round_trip_through_json() {
    let stack = resolve(&manifest_with(
        "  a:\n    run: x\n    port: 4000\n    url: \"http://127.0.0.1:{{ self.port }}\"\n    health:\n      http: /healthz\n",
    ));
    let json = arri::json::to_string(&stack).unwrap();
    assert!(json.contains(r#""interval_ms":1000"#), "{json}");
    assert!(json.contains(r#""driver":{"type":"run""#), "{json}");
    assert!(
        json.contains(r#""expect":{"type":"any_success"}"#),
        "{json}"
    );
    let back: stako_manifest::ResolvedStack = arri::json::from_str(&json).unwrap();
    assert_eq!(back, stack);
}

#[test]
fn profiles_only_need_artifacts_for_the_services_they_start() {
    let manifest = valid(
        "version: 1\nname: x\nenv:\n  API: \"{{ api.url }}\"\nservices:\n  db:\n    run: x\n    port: 5432\n  api:\n    build: make\n    artifact: out/api\n    run: \"{{ self.artifact }}\"\n    port: 4000\n    url: \"http://127.0.0.1:{{ self.port }}\"\nprofiles:\n  test: [db]\n",
    );
    let facts = facts(&manifest, Platform::Linux);
    let selected = manifest.profile_services(Some("test")).unwrap();
    let stack = manifest.resolve(&facts, &selected).unwrap();
    assert_eq!(stack.services.keys().collect::<Vec<_>>(), ["db"]);
    assert_eq!(stack.client_env["API"], "http://127.0.0.1:20000");
    assert_eq!(service(&stack, "db").env["API"], "http://127.0.0.1:20000");
    assert_eq!(
        manifest
            .resolve(&facts, &support::all_services(&manifest))
            .unwrap_err(),
        ResolveError::MissingArtifact("api".into())
    );
}

#[test]
fn unselected_services_still_need_ports() {
    let manifest = valid(&manifest_with(
        "  a:\n    run: x\n  b:\n    run: x\n    port: 4000\n",
    ));
    let mut facts = facts(&manifest, Platform::Linux);
    facts.ports.clear();
    let selected = ["a".to_owned()].into();
    assert_eq!(
        manifest.resolve(&facts, &selected).unwrap_err(),
        ResolveError::MissingPort(PortKey::new("b", "main"))
    );
}

#[test]
fn selecting_an_unknown_service_is_an_error() {
    let manifest = valid(&manifest_with("  a:\n    run: x\n"));
    let selected = ["ghost".to_owned()].into();
    assert_eq!(
        manifest
            .resolve(&facts(&manifest, Platform::Linux), &selected)
            .unwrap_err(),
        ResolveError::UnknownService("ghost".into())
    );
}

#[test]
fn text_fields_keep_scalars_as_written() {
    for word in ["y", "yes", "on", "no", "off", "123", "0755", "1.50", "true"] {
        let stack = resolve(&manifest_with(&format!(
            "  a:\n    run: {word}\n    env:\n      C: {word}\n"
        )));
        let a = service(&stack, "a");
        assert_eq!(a.env["C"], word);
        match &a.driver {
            Driver::Run { argv, .. } => assert_eq!(argv, &[word.to_owned()]),
            other => panic!("{other:?}"),
        }
    }
    let stack = resolve(&manifest_with("  a:\n    run: [sleep, 10]\n"));
    match &service(&stack, "a").driver {
        Driver::Run { argv, .. } => assert_eq!(argv, &["sleep", "10"]),
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_documented_escapes_load() {
    let stack = resolve(&manifest_with(
        "  a:\n    run: x\n    env:\n      PLAIN: \\{{ not a template }}\n      SINGLE: 'echo \\{{ not a template }}'\n      DOUBLE: \"echo \\\\{{ not a template }}\"\n",
    ));
    let env = &service(&stack, "a").env;
    assert_eq!(env["PLAIN"], "{{ not a template }}");
    assert_eq!(env["SINGLE"], "echo {{ not a template }}");
    assert_eq!(env["DOUBLE"], "echo {{ not a template }}");
}
