mod support;

use stako_manifest::{LoadError, Manifest};
use support::{assert_problem, manifest_with, problems, render, valid};

#[test]
fn a_minimal_manifest_is_valid() {
    valid(&manifest_with("  api:\n    run: ./api\n"));
}

#[test]
fn required_fields_must_be_present() {
    assert_problem(
        "name: x\nservices:\n  a:\n    run: x\n",
        "",
        "missing required field \"version\"",
    );
    assert_problem(
        "version: 1\nservices:\n  a:\n    run: x\n",
        "",
        "missing required field \"name\"",
    );
    assert_problem(
        "version: 1\nname: x\n",
        "",
        "missing required field \"services\"",
    );
}

#[test]
fn at_least_one_service_is_required() {
    assert_problem(
        "version: 1\nname: x\nservices: {}\n",
        "services",
        "at least one service",
    );
}

#[test]
fn only_version_1_exists() {
    assert_problem(
        "version: 2\nname: x\nservices:\n  a:\n    run: x\n",
        "version",
        "only version 1",
    );
}

#[test]
fn unknown_fields_are_rejected_everywhere() {
    let cases = [
        ("bogus: 1\n", "bogus", "expected one of `version`"),
        (
            "compose:\n  file: c.yml\n  files: x\n",
            "compose.files",
            "expected one of `file`, `command`",
        ),
        (
            "services:\n  a:\n    run: x\n    prot: 1\n",
            "services.a.prot",
            "expected one of `run`",
        ),
        (
            "services:\n  a:\n    run: x\n    health:\n      cmd: x\n      retries: 3\n",
            "services.a.health.retries",
            "expected one of `http`",
        ),
        (
            "services:\n  a:\n    run: x\n    url: http://x\n    health:\n      http:\n        path: /x\n        verb: GET\n",
            "services.a.health.http.verb",
            "expected one of `path`",
        ),
        (
            "services:\n  a:\n    run: x\n    stop:\n      timout: 3s\n",
            "services.a.stop.timout",
            "expected one of `signal`, `timeout`",
        ),
    ];
    for (body, path, fragment) in cases {
        let yaml = if body.starts_with("services") {
            format!("version: 1\nname: x\n{body}")
        } else {
            format!("version: 1\nname: x\n{body}services:\n  a:\n    run: x\n")
        };
        assert_problem(&yaml, path, fragment);
    }
}

#[test]
fn platform_blocks_only_allow_run_cwd_and_env() {
    for platform in ["macos", "linux"] {
        let yaml = manifest_with(&format!(
            "  a:\n    run: x\n    platform:\n      {platform}:\n        env: {{ A: b }}\n        port: 5\n"
        ));
        assert_problem(
            &yaml,
            &format!("services.a.platform.{platform}.port"),
            "a platform block may only set `run`, `cwd` and `env`",
        );
    }
}

#[test]
fn platform_block_typos_are_caught_whatever_the_current_platform() {
    let yaml = manifest_with(
        "  a:\n    run: x\n    platform:\n      macos:\n        enviroment: {}\n      linux:\n        rnu: y\n",
    );
    let problems = problems(&yaml);
    let paths: Vec<&str> = problems
        .iter()
        .map(|problem| problem.path.as_str())
        .collect();
    assert!(
        paths.contains(&"services.a.platform.macos.enviroment"),
        "{}",
        render(&problems)
    );
    assert!(
        paths.contains(&"services.a.platform.linux.rnu"),
        "{}",
        render(&problems)
    );
}

#[test]
fn unknown_platforms_are_rejected() {
    assert_problem(
        &manifest_with("  a:\n    run: x\n    platform:\n      windows: {}\n"),
        "services.a.platform.windows",
        "platforms are `macos` and `linux`",
    );
}

#[test]
fn wrong_types_name_the_field() {
    assert_problem(
        &manifest_with("  a:\n    run: x\n    port: \"abc\"\n"),
        "services.a.port",
        "expected a port number from 1 to 65535",
    );
    assert_problem(
        &manifest_with("  a:\n    run: x\n    port: 0\n"),
        "services.a.port",
        "from 1 to 65535",
    );
    assert_problem(
        &manifest_with("  a:\n    run: x\n    ports:\n      http: 70000\n"),
        "services.a.ports.http",
        "from 1 to 65535",
    );
    assert_problem(
        &manifest_with("  a:\n    run: x\n    kind: daemon\n"),
        "services.a.kind",
        "daemon",
    );
    assert_problem(
        &manifest_with("  a:\n    run: x\n    restart: sometimes\n"),
        "services.a.restart",
        "sometimes",
    );
    assert_problem(
        &manifest_with("  a:\n    run: x\n    stop:\n      signal: SIGFOO\n"),
        "services.a.stop.signal",
        "SIGFOO",
    );
}

#[test]
fn manifest_names_follow_the_naming_rules() {
    for name in ["Shop", "1shop", "shop_front", "-shop", &"a".repeat(41)] {
        assert_problem(
            &format!("version: 1\nname: \"{name}\"\nservices:\n  a:\n    run: x\n"),
            "name",
            "invalid name",
        );
    }
    valid(&format!(
        "version: 1\nname: {}\nservices:\n  a:\n    run: x\n",
        "a".repeat(40)
    ));
    valid("version: 1\nname: shop-2\nservices:\n  a:\n    run: x\n");
}

#[test]
fn service_names_follow_the_naming_rules() {
    assert_problem(
        &manifest_with("  Api:\n    run: x\n"),
        "services.Api",
        "invalid name",
    );
    assert_problem(
        &manifest_with("  my_api:\n    run: x\n"),
        "services.my_api",
        "invalid name",
    );
}

#[test]
fn template_keywords_are_reserved_service_names() {
    for name in ["self", "env", "stack", "manifest"] {
        assert_problem(
            &manifest_with(&format!("  {name}:\n    run: x\n")),
            &format!("services.{name}"),
            "reserved",
        );
    }
}

#[test]
fn port_and_profile_names_follow_the_naming_rules() {
    assert_problem(
        &manifest_with("  a:\n    run: x\n    ports:\n      Admin_Port: 9000\n"),
        "services.a.ports.Admin_Port",
        "invalid name",
    );
    assert_problem(
        "version: 1\nname: x\nservices:\n  a:\n    run: x\nprofiles:\n  Test: [a]\n",
        "profiles.Test",
        "invalid name",
    );
}

#[test]
fn a_service_needs_exactly_one_driver() {
    assert_problem(
        &manifest_with("  a:\n    port: 1000\n"),
        "services.a",
        "no driver",
    );
    assert_problem(
        "version: 1\nname: x\ncompose:\n  file: c.yml\nservices:\n  a:\n    run: x\n    compose: a\n",
        "services.a",
        "both `run` and `compose`",
    );
}

#[test]
fn compose_services_need_a_top_level_compose_section() {
    assert_problem(
        &manifest_with("  db:\n    compose: db\n"),
        "services.db.compose",
        "no top-level `compose` section",
    );
}

#[test]
fn compose_services_cannot_set_host_process_fields() {
    let yaml = "version: 1\nname: x\ncompose:\n  file: c.yml\nservices:\n  db:\n    compose: db\n    build: make\n    artifact: out/db\n    cwd: sub\n    stop:\n      signal: SIGINT\n      timeout: 3s\n";
    let problems = problems(yaml);
    for field in ["build", "artifact", "cwd", "stop.signal"] {
        let path = format!("services.db.{field}");
        assert!(
            problems.iter().any(|problem| problem.path == path
                && problem.message.contains("a `compose:` service can't set")),
            "missing {path} in:\n{}",
            render(&problems)
        );
    }
    assert!(
        !problems
            .iter()
            .any(|problem| problem.path == "services.db.stop.timeout")
    );
}

#[test]
fn compose_services_cannot_set_their_own_env() {
    let yaml = "version: 1\nname: x\ncompose:\n  file: c.yml\nenv:\n  SHARED: one\nservices:\n  db:\n    compose: db\n    env:\n      DB_PORT: \"5432\"\n    platform:\n      macos:\n        env:\n          ONLY_MAC: \"1\"\n";
    for path in ["services.db.env", "services.db.platform.macos.env"] {
        assert_problem(
            yaml,
            path,
            "Compose services take their variables from the top-level `env`",
        );
    }
}

#[test]
fn compose_services_take_the_top_level_env() {
    valid(
        "version: 1\nname: x\ncompose:\n  file: c.yml\nenv:\n  DB_PORT: \"{{ db.port }}\"\nservices:\n  db:\n    compose: db\n    port: 5432\n",
    );
}

#[test]
fn compose_services_may_set_a_stop_timeout() {
    valid(
        "version: 1\nname: x\ncompose:\n  file: c.yml\nservices:\n  db:\n    compose: db\n    stop:\n      timeout: 30s\n",
    );
}

#[test]
fn compose_services_cannot_take_run_or_cwd_from_a_platform_block() {
    let yaml = "version: 1\nname: x\ncompose:\n  file: c.yml\nservices:\n  db:\n    compose: db\n    platform:\n      linux:\n        run: x\n        cwd: y\n";
    assert_problem(
        yaml,
        "services.db.platform.linux.run",
        "only replace `run` on a service that sets `run`",
    );
    assert_problem(yaml, "services.db.platform.linux.cwd", "can't set `cwd`");
}

#[test]
fn compose_files_must_be_usable() {
    assert_problem(
        "version: 1\nname: x\ncompose:\n  file: []\nservices:\n  a:\n    run: x\n",
        "compose.file",
        "at least one Compose file",
    );
    assert_problem(
        "version: 1\nname: x\ncompose:\n  file: \"a:b.yml\"\nservices:\n  a:\n    run: x\n",
        "compose.file",
        "can't contain `:`",
    );
}

#[test]
fn port_and_ports_are_mutually_exclusive() {
    assert_problem(
        &manifest_with("  a:\n    run: x\n    port: 1000\n    ports:\n      admin: 1001\n"),
        "services.a",
        "both `port` and `ports`",
    );
}

#[test]
fn two_ports_cannot_share_a_default() {
    assert_problem(
        &manifest_with(
            "  a:\n    run: x\n    port: 4000\n  b:\n    run: x\n    ports:\n      http: 4000\n",
        ),
        "services.b.ports.http",
        "port 4000 is also the default for `a` port `main`",
    );
    assert_problem(
        &manifest_with("  a:\n    run: x\n    ports:\n      one: 4000\n      two: 4000\n"),
        "services.a.ports.two",
        "two ports can't share a default",
    );
}

fn services_with_ports(count: usize) -> String {
    let ports: String = (0..count)
        .map(|position| format!("      p{position}: {}\n", 10000 + position))
        .collect();
    manifest_with(&format!("  a:\n    run: x\n    ports:\n{ports}"))
}

#[test]
fn at_most_100_ports() {
    valid(&services_with_ports(100));
    assert_problem(
        &services_with_ports(101),
        "services",
        "declares 101 ports; at most 100",
    );
}

#[test]
fn profiles_name_known_services() {
    assert_problem(
        "version: 1\nname: x\nservices:\n  a:\n    run: x\nprofiles:\n  test: [a, ghost]\n",
        "profiles.test[1]",
        "unknown service `ghost`",
    );
}

#[test]
fn after_names_known_services() {
    assert_problem(
        &manifest_with("  a:\n    run: x\n    after: [ghost]\n"),
        "services.a.after[0]",
        "unknown service `ghost`",
    );
    assert_problem(
        &manifest_with("  a:\n    run: x\n    after:\n      ghost: started\n"),
        "services.a.after.ghost",
        "unknown service `ghost`",
    );
}

#[test]
fn tasks_can_only_be_completed() {
    for condition in ["healthy", "started"] {
        assert_problem(
            &manifest_with(&format!(
                "  t:\n    kind: task\n    run: x\n  a:\n    run: x\n    after:\n      t: {condition}\n"
            )),
            "services.a.after.t",
            "is a task, so it can only be waited on as `completed`",
        );
    }
}

#[test]
fn services_cannot_be_completed() {
    assert_problem(
        &manifest_with("  s:\n    run: x\n  a:\n    run: x\n    after:\n      s: completed\n"),
        "services.a.after.s",
        "is a service, so it can't be `completed`",
    );
}

#[test]
fn unknown_conditions_are_rejected() {
    assert_problem(
        &manifest_with("  s:\n    run: x\n  a:\n    run: x\n    after:\n      s: ready\n"),
        "services.a.after.s",
        "ready",
    );
}

#[test]
fn after_cycles_are_rejected() {
    assert_problem(
        &manifest_with(
            "  a:\n    run: x\n    after: [b]\n  b:\n    run: x\n    after: [c]\n  c:\n    run: x\n    after: [a]\n",
        ),
        "services.a.after",
        "`after` forms a cycle: a → b → c → a",
    );
    assert_problem(
        &manifest_with("  a:\n    run: x\n    after: [a]\n"),
        "services.a.after",
        "a → a",
    );
}

#[test]
fn after_lists_cannot_repeat_a_service() {
    assert_problem(
        &manifest_with("  a:\n    run: x\n  b:\n    run: x\n    after: [a, a]\n"),
        "services.b.after[1]",
        "listed twice",
    );
}

#[test]
fn tasks_cannot_have_health_checks() {
    assert_problem(
        &manifest_with("  t:\n    kind: task\n    run: x\n    health:\n      log: done\n"),
        "services.t.health",
        "a task can't have a health check",
    );
}

#[test]
fn health_needs_exactly_one_check_type() {
    assert_problem(
        &manifest_with("  a:\n    run: x\n    health:\n      interval: 1s\n"),
        "services.a.health",
        "set exactly one check type",
    );
    assert_problem(
        &manifest_with("  a:\n    run: x\n    health:\n      tcp: 4000\n      log: ready\n"),
        "services.a.health",
        "set only one check type",
    );
}

#[test]
fn health_timing_must_be_positive() {
    assert_problem(
        &manifest_with("  a:\n    run: x\n    health:\n      log: x\n      interval: 0s\n"),
        "services.a.health.interval",
        "longer than zero",
    );
    assert_problem(
        &manifest_with("  a:\n    run: x\n    health:\n      log: x\n      timeout: 0ms\n"),
        "services.a.health.timeout",
        "longer than zero",
    );
}

#[test]
fn http_paths_need_a_service_url() {
    assert_problem(
        &manifest_with("  a:\n    run: x\n    health:\n      http: /healthz\n"),
        "services.a.health.http",
        "has no `url`",
    );
    assert_problem(
        &manifest_with("  a:\n    run: x\n    health:\n      http:\n        path: /healthz\n"),
        "services.a.health.http.path",
        "has no `url`",
    );
}

#[test]
fn http_checks_set_exactly_one_of_path_and_url() {
    assert_problem(
        &manifest_with(
            "  a:\n    run: x\n    url: http://x\n    health:\n      http:\n        path: /a\n        url: http://y/a\n",
        ),
        "services.a.health.http",
        "only one of `path` and `url`",
    );
    assert_problem(
        &manifest_with("  a:\n    run: x\n    health:\n      http:\n        method: GET\n"),
        "services.a.health.http",
        "set one of `path` and `url`",
    );
    valid(&manifest_with(
        "  a:\n    run: x\n    health:\n      http:\n        url: http://127.0.0.1:9/x\n",
    ));
}

#[test]
fn http_checks_validate_methods_headers_and_statuses() {
    assert_problem(
        &manifest_with(
            "  a:\n    run: x\n    health:\n      http:\n        url: http://x\n        method: \"GE T\"\n",
        ),
        "services.a.health.http.method",
        "not an HTTP method",
    );
    assert_problem(
        &manifest_with(
            "  a:\n    run: x\n    health:\n      http:\n        url: http://x\n        headers:\n          \"Bad Header\": x\n",
        ),
        "services.a.health.http.headers.Bad Header",
        "not a valid header name",
    );
    assert_problem(
        &manifest_with(
            "  a:\n    run: x\n    health:\n      http:\n        url: http://x\n        expect: 700\n",
        ),
        "services.a.health.http.expect",
        "from 100 to 599",
    );
    assert_problem(
        &manifest_with(
            "  a:\n    run: x\n    health:\n      http:\n        url: http://x\n        expect: []\n",
        ),
        "services.a.health.http.expect",
        "at least one status",
    );
}

#[test]
fn tcp_checks_need_a_port() {
    assert_problem(
        &manifest_with("  a:\n    run: x\n    health:\n      tcp: localhost\n"),
        "services.a.health.tcp",
        "is not a port",
    );
    assert_problem(
        &manifest_with("  a:\n    run: x\n    health:\n      tcp: 0\n"),
        "services.a.health.tcp",
        "from 1 to 65535",
    );
}

#[test]
fn log_checks_need_a_valid_regular_expression() {
    assert_problem(
        &manifest_with("  a:\n    run: x\n    health:\n      log: \"ready (\"\n"),
        "services.a.health.log",
        "invalid regular expression",
    );
}

#[test]
fn artifact_needs_build() {
    assert_problem(
        &manifest_with("  a:\n    run: x\n    artifact: target/a\n"),
        "services.a.artifact",
        "needs a `build`",
    );
}

#[test]
fn artifact_cannot_be_the_manifest_directory_or_contain_it() {
    for artifact in [
        ".",
        "..",
        "./",
        "../x/..",
        "sub/../..",
        "../project",
        "../../work",
    ] {
        assert_problem(
            &manifest_with(&format!(
                "  a:\n    run: x\n    build: make\n    artifact: \"{artifact}\"\n"
            )),
            "services.a.artifact",
            "the manifest's directory or one that contains it",
        );
    }
    for artifact in [
        "dist",
        "../sibling",
        "../../target/debug/api",
        "../project-two",
    ] {
        valid(&manifest_with(&format!(
            "  a:\n    run: x\n    build: make\n    artifact: \"{artifact}\"\n"
        )));
    }
}

#[test]
fn artifact_must_be_relative() {
    for artifact in ["/", "/work", "/work/project", "/opt/site"] {
        assert_problem(
            &manifest_with(&format!(
                "  a:\n    run: x\n    build: make\n    artifact: \"{artifact}\"\n"
            )),
            "services.a.artifact",
            "must be relative to the manifest's directory",
        );
    }
}

#[test]
fn self_artifact_needs_artifact() {
    assert_problem(
        &manifest_with("  a:\n    run: \"{{ self.artifact }}\"\n"),
        "services.a.run",
        "service `a` has no `artifact`",
    );
}

#[test]
fn templates_are_rejected_where_not_allowed() {
    let cases = [
        (
            "    build: make {{ stack.id }}\n",
            "services.a.build",
            "`build`",
        ),
        (
            "    build: [make, \"{{ stack.id }}\"]\n",
            "services.a.build[1]",
            "`build`",
        ),
        (
            "    build: make\n    artifact: \"out/{{ stack.id }}\"\n",
            "services.a.artifact",
            "`artifact`",
        ),
        ("    cwd: \"{{ stack.dir }}\"\n", "services.a.cwd", "`cwd`"),
    ];
    for (fields, path, field) in cases {
        assert_problem(
            &manifest_with(&format!("  a:\n    run: x\n{fields}")),
            path,
            &format!("templates are not allowed in {field}"),
        );
    }
    assert_problem(
        "version: 1\nname: x\ncompose:\n  file: \"{{ stack.id }}.yml\"\nservices:\n  a:\n    run: x\n",
        "compose.file",
        "templates are not allowed",
    );
}

#[test]
fn unknown_references_are_rejected() {
    let cases = [
        ("{{ ghost.port }}", "there is no service `ghost`"),
        ("{{ b.ports.admin }}", "service `b` has no port `admin`"),
        ("{{ b.url }}", "service `b` has no `url`"),
        ("{{ a.port }}", "service `a` has no `port`"),
        ("{{ env.MISSING }}", "the top-level `env` has no `MISSING`"),
        ("{{ stack.host }}", "unknown reference"),
        ("{{ b.artifact }}", "can only reference its own artifact"),
    ];
    for (template, fragment) in cases {
        assert_problem(
            &manifest_with(&format!(
                "  a:\n    run: x\n    env:\n      X: \"{template}\"\n  b:\n    run: x\n    port: 5000\n"
            )),
            "services.a.env.X",
            fragment,
        );
    }
}

#[test]
fn self_is_only_available_inside_a_service() {
    assert_problem(
        "version: 1\nname: x\nenv:\n  P: \"{{ self.port }}\"\nservices:\n  a:\n    run: x\n    port: 5000\n",
        "env.P",
        "`self` can only be used inside a service",
    );
}

#[test]
fn unclosed_templates_are_rejected() {
    assert_problem(
        &manifest_with(
            "  a:\n    run: x\n    url: \"http://127.0.0.1:{{ self.port\"\n    port: 5000\n",
        ),
        "services.a.url",
        "never closed",
    );
}

#[test]
fn url_reference_cycles_are_rejected() {
    assert_problem(
        &manifest_with(
            "  a:\n    run: x\n    url: \"{{ b.url }}/a\"\n  b:\n    run: x\n    url: \"{{ a.url }}/b\"\n",
        ),
        "services.a.url",
        "references form a cycle: {{ a.url }} → {{ b.url }} → {{ a.url }}",
    );
    assert_problem(
        &manifest_with("  a:\n    run: x\n    url: \"{{ self.url }}\"\n"),
        "services.a.url",
        "{{ a.url }} → {{ a.url }}",
    );
}

#[test]
fn env_reference_cycles_are_rejected() {
    assert_problem(
        "version: 1\nname: x\nenv:\n  A: \"{{ env.B }}\"\n  B: \"{{ env.A }}\"\nservices:\n  a:\n    run: x\n",
        "env.A",
        "{{ env.A }} → {{ env.B }} → {{ env.A }}",
    );
    assert_problem(
        "version: 1\nname: x\nenv:\n  A: \"{{ a.url }}\"\nservices:\n  a:\n    run: x\n    url: \"http://{{ env.A }}\"\n",
        "env.A",
        "{{ env.A }} → {{ a.url }} → {{ env.A }}",
    );
}

#[test]
fn service_env_can_reference_top_level_env_without_a_cycle() {
    valid(
        "version: 1\nname: x\nenv:\n  A: one\nservices:\n  a:\n    run: x\n    env:\n      A: \"{{ env.A }}-two\"\n",
    );
}

#[test]
fn env_names_must_be_valid_and_not_built_in() {
    assert_problem(
        &manifest_with("  a:\n    run: x\n    env:\n      1BAD: x\n"),
        "services.a.env.1BAD",
        "invalid variable name",
    );
    for name in [
        "STAKO_STACK",
        "STAKO_STACK_ID",
        "STAKO_STACK_DIR",
        "COMPOSE_PROJECT_NAME",
        "COMPOSE_FILE",
    ] {
        assert_problem(
            &format!("version: 1\nname: x\nenv:\n  {name}: x\nservices:\n  a:\n    run: x\n"),
            &format!("env.{name}"),
            "set by stako itself",
        );
    }
}

#[test]
fn commands_must_split_and_not_be_empty() {
    assert_problem(
        &manifest_with("  a:\n    run: \"echo 'oops\"\n"),
        "services.a.run",
        "never closed",
    );
    assert_problem(
        &manifest_with("  a:\n    run: \"  \"\n"),
        "services.a.run",
        "the command is empty",
    );
    assert_problem(
        &manifest_with("  a:\n    run: []\n"),
        "services.a.run",
        "the command is empty",
    );
    assert_problem(
        &manifest_with("  a:\n    run: x\n    build: \"make 'x\"\n"),
        "services.a.build",
        "never closed",
    );
    assert_problem(
        &manifest_with("  a:\n    run: x\n    health:\n      cmd: \"\"\n"),
        "services.a.health.cmd",
        "the command is empty",
    );
}

#[test]
fn durations_must_have_a_unit() {
    for duration in ["5", "1.5s", "s", "5 s", "10d"] {
        assert_problem(
            &manifest_with(&format!(
                "  a:\n    run: x\n    health:\n      log: x\n      interval: \"{duration}\"\n"
            )),
            "services.a.health.interval",
            "invalid duration",
        );
    }
}

#[test]
fn every_problem_is_reported_at_once() {
    let yaml = "version: 1\nname: Bad\nbogus: 1\nservices:\n  a:\n    run: x\n    typo: 1\n    after: [ghost]\n  b:\n    port: 4000\n  c:\n    run: x\n    port: 4000\n    health:\n      http: /x\nprofiles:\n  p: [nobody]\n";
    let problems = problems(yaml);
    let paths: Vec<&str> = problems
        .iter()
        .map(|problem| problem.path.as_str())
        .collect();
    for expected in [
        "name",
        "bogus",
        "services.a.typo",
        "services.a.after[0]",
        "services.b",
        "services.c.port",
        "services.c.health.http",
        "profiles.p[0]",
    ] {
        assert!(
            paths.contains(&expected),
            "missing {expected} in:\n{}",
            render(&problems)
        );
    }
}

#[test]
fn problems_carry_line_numbers() {
    let yaml = "version: 1\nname: x\nservices:\n  a:\n    run: x\n    after:\n      - ghost\n    bogus: 1\n";
    let problems = problems(yaml);
    let line_of = |path: &str| {
        problems
            .iter()
            .find(|problem| problem.path == path)
            .and_then(|problem| problem.line)
    };
    assert_eq!(
        line_of("services.a.after[0]"),
        Some(7),
        "{}",
        render(&problems)
    );
    assert_eq!(
        line_of("services.a.bogus"),
        Some(8),
        "{}",
        render(&problems)
    );
}

#[test]
fn type_errors_carry_line_numbers() {
    let problems = problems("version: 1\nname: x\nservices:\n  a:\n    run: x\n    port: nope\n");
    assert_eq!(problems.len(), 1);
    assert_eq!(problems[0].line, Some(6));
    assert_eq!(problems[0].path, "services.a.port");
}

#[test]
fn yaml_syntax_errors_carry_line_numbers() {
    let problems = problems("version: 1\nname: x\nservices:\n  a: [\n");
    assert_eq!(problems.len(), 1);
    assert!(problems[0].line.is_some());
}

#[test]
fn duplicate_keys_are_rejected() {
    let problems = problems("version: 1\nname: x\nname: y\nservices:\n  a:\n    run: x\n");
    assert!(
        problems[0].message.contains("duplicate"),
        "{}",
        render(&problems)
    );
}

#[test]
fn errors_name_the_file_the_line_the_field_and_the_reason() {
    let error = Manifest::parse(
        "version: 1\nname: x\nservices:\n  a:\n    run: x\n    after: [ghost]\n",
        &support::manifest_path(),
    )
    .unwrap_err();
    assert!(matches!(error, LoadError::Invalid { .. }));
    let text = error.to_string();
    assert!(
        text.contains(
            "/work/project/stako.yaml:6: services.a.after[0]: `after` names unknown service `ghost`"
        ),
        "{text}"
    );
}

#[test]
fn broken_templates_are_rejected_where_templates_are_forbidden() {
    let broken = ["{{ stack.host }}", "{{ stack.dir", "{{ }}"];
    for template in broken {
        let quoted = format!("\"x{template}\"");
        let service_cases = [
            (
                format!("    build: {quoted}\n"),
                "services.a.build",
                "`build`",
            ),
            (
                format!("    build: make\n    artifact: {quoted}\n"),
                "services.a.artifact",
                "`artifact`",
            ),
            (format!("    cwd: {quoted}\n"), "services.a.cwd", "`cwd`"),
            (
                format!("    platform:\n      linux:\n        cwd: {quoted}\n"),
                "services.a.platform.linux.cwd",
                "`cwd`",
            ),
        ];
        for (fields, path, field) in service_cases {
            assert_problem(
                &manifest_with(&format!("  a:\n    run: x\n{fields}")),
                path,
                &format!("templates are not allowed in {field}"),
            );
        }
        let compose_cases = [
            (
                format!("compose:\n  file: {quoted}\n"),
                "compose.file",
                "`compose.file`",
            ),
            (
                format!("compose:\n  file: c.yml\n  command: {quoted}\n"),
                "compose.command",
                "`compose.command`",
            ),
        ];
        for (section, path, field) in compose_cases {
            assert_problem(
                &format!("version: 1\nname: x\n{section}services:\n  a:\n    run: x\n"),
                path,
                &format!("templates are not allowed in {field}"),
            );
        }
        assert_problem(
            &format!(
                "version: 1\nname: x\ncompose:\n  file: c.yml\nservices:\n  db:\n    compose: {quoted}\n"
            ),
            "services.db.compose",
            "templates are not allowed in `compose`",
        );
    }
}

#[test]
fn stop_timeout_must_be_positive() {
    assert_problem(
        &manifest_with("  a:\n    run: x\n    stop:\n      timeout: 0s\n"),
        "services.a.stop.timeout",
        "longer than zero",
    );
}

fn only_problem(yaml: &str) -> stako_manifest::Problem {
    let problems = problems(yaml);
    assert_eq!(problems.len(), 1, "{}", render(&problems));
    problems.into_iter().next().unwrap()
}

#[test]
fn template_errors_cause_no_follow_on_errors() {
    let cases = [
        ("    run: \"echo {{ self.port\"\n", "services.a.run"),
        (
            "    health:\n      tcp: \"{{ self.port\"\n",
            "services.a.health.tcp",
        ),
        (
            "    health:\n      log: \"{{ x\"\n",
            "services.a.health.log",
        ),
        (
            "    health:\n      http:\n        url: http://x\n        method: \"{{ bad }}\"\n",
            "services.a.health.http.method",
        ),
    ];
    for (fields, path) in cases {
        let problem = only_problem(&manifest_with(
            &format!("  a:\n    run: x\n{fields}").replace("    run: x\n    run:", "    run:"),
        ));
        assert_eq!(problem.path, path);
    }
}

#[test]
fn an_unclosed_template_before_a_later_one_is_reported_as_unclosed() {
    assert_problem(
        &manifest_with(
            "  a:\n    run: x\n    port: 1\n    env:\n      X: \"{{ a.port {{ a.port }}\"\n",
        ),
        "services.a.env.X",
        "never closed",
    );
}

#[test]
fn statuses_in_a_list_are_checked() {
    for status in ["-1", "700", "abc"] {
        assert_problem(
            &manifest_with(&format!(
                "  a:\n    run: x\n    health:\n      http:\n        url: http://x\n        expect: [200, {status}]\n"
            )),
            "services.a.health.http.expect[1]",
            "an HTTP status from 100 to 599",
        );
    }
}

#[test]
fn ports_are_still_checked_when_port_is_also_set() {
    assert_problem(
        &manifest_with("  a:\n    run: x\n    port: 4000\n    ports:\n      admin: 4000\n"),
        "services.a.ports.admin",
        "two ports can't share a default",
    );
}

#[test]
fn empty_values_are_not_text() {
    let problem = only_problem(&manifest_with("  a:\n    run: x\n    env:\n      X:\n"));
    assert_eq!(problem.path, "services.a.env.X");
    assert_eq!(problem.message, "expected text but found an empty value");
    let problem = only_problem(&manifest_with("  a:\n    run: ~\n"));
    assert_eq!(problem.path, "services.a.run");
    assert_eq!(
        problem.message,
        "expected text or a list of text but found an empty value"
    );
}

#[test]
fn unknown_keys_containing_dots_keep_their_name() {
    let problem = only_problem("version: 1\nname: x\nfoo.bar: 1\nservices:\n  a:\n    run: x\n");
    assert_eq!(problem.path, "\"foo.bar\"");
    assert!(
        problem
            .message
            .starts_with("unknown field `foo.bar`, expected one of `version`"),
        "{}",
        problem.message
    );
}

#[test]
fn nested_duplicate_keys_report_their_path_and_line() {
    let problem = only_problem(&manifest_with(
        "  a:\n    run: x\n    port: 1\n    port: 2\n",
    ));
    assert_eq!(problem.path, "services.a.port");
    assert_eq!(problem.line, Some(7));
    assert!(problem.message.contains("duplicate key `port`"));
}

#[test]
fn a_manifest_is_one_document() {
    let problem =
        only_problem("version: 1\nname: x\nservices:\n  a:\n    run: x\n---\nversion: 1\n");
    assert!(problem.message.contains("more than one"));
}
