use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::error::Problem;
use crate::graph::find_cycles;
use crate::spec::{
    AfterSpec, Condition, HealthSpec, HttpSpec, Kind, ManifestSpec, ServiceSpec, StringOrList,
    TcpSpec,
};
use crate::template::{self, Reference, Segment, Subject};

const COMPOSE_ENV_PROBLEM: &str = "a `compose:` service can't set `env`: Compose services take their variables from the top-level `env`, which every Compose command gets";

pub(crate) const MAX_NAME_LENGTH: usize = 40;
pub(crate) const MAX_PORTS: usize = 100;
pub(crate) const RESERVED_SERVICE_NAMES: &[&str] = &["self", "env", "stack", "manifest"];
pub(crate) const BUILT_IN_VARIABLES: &[&str] = &[
    "STAKO_STACK",
    "STAKO_STACK_ID",
    "STAKO_STACK_DIR",
    "COMPOSE_PROJECT_NAME",
    "COMPOSE_FILE",
];

pub(crate) fn validate(spec: &ManifestSpec, manifest_dir: &Path) -> Vec<Problem> {
    let mut checker = Checker {
        spec,
        manifest_dir,
        problems: Vec::new(),
        template_edges: BTreeMap::new(),
    };
    checker.check();
    checker.problems
}

struct Checker<'a> {
    spec: &'a ManifestSpec,
    manifest_dir: &'a Path,
    problems: Vec<Problem>,
    template_edges: BTreeMap<TemplateNode, BTreeSet<TemplateNode>>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum TemplateNode {
    Env(String),
    Url(String),
}

impl TemplateNode {
    fn path(&self) -> String {
        match self {
            TemplateNode::Env(name) => format!("env.{name}"),
            TemplateNode::Url(service) => format!("services.{service}.url"),
        }
    }

    fn reference(&self) -> String {
        match self {
            TemplateNode::Env(name) => Reference::Env(name.clone()).to_string(),
            TemplateNode::Url(service) => {
                Reference::Url(Subject::Service(service.clone())).to_string()
            }
        }
    }
}

#[derive(Clone, Copy)]
enum Templates {
    Allowed,
    Forbidden,
}

struct Scope<'a> {
    service: Option<&'a str>,
    node: Option<TemplateNode>,
}

impl<'a> Checker<'a> {
    fn problem(&mut self, path: impl Into<String>, message: impl Into<String>) {
        self.problems.push(Problem::new(path, message));
    }

    fn check(&mut self) {
        let spec = self.spec;
        if spec.version != 1 {
            self.problem(
                "version",
                format!(
                    "unsupported version {}: only version 1 exists",
                    spec.version
                ),
            );
        }
        self.check_name("name", &spec.name, "the manifest name");
        if spec.services.is_empty() {
            self.problem("services", "declare at least one service");
        }
        if let Some(compose) = &spec.compose {
            self.check_compose_files(&compose.file);
            if let Some(command) = &compose.command {
                self.check_command(
                    "compose.command",
                    "compose.command",
                    command,
                    Templates::Forbidden,
                    None,
                );
            }
        }
        for (name, value) in spec.env() {
            let path = format!("env.{name}");
            self.check_env_name(&path, name);
            let scope = Scope {
                service: None,
                node: Some(TemplateNode::Env(name.clone())),
            };
            self.check_template(&path, value, &scope);
        }
        for (name, service) in &spec.services {
            self.check_service(name, service);
        }
        self.check_ports();
        self.check_after_cycles();
        self.check_template_cycles();
        self.check_profiles();
    }

    fn check_name(&mut self, path: &str, name: &str, what: &str) {
        let valid_chars = name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        let starts_with_letter = name.chars().next().is_some_and(|c| c.is_ascii_lowercase());
        if !valid_chars || !starts_with_letter || name.len() > MAX_NAME_LENGTH {
            self.problem(
                path,
                format!(
                    "invalid name `{name}`: {what} must use lowercase letters, digits and `-`, start with a letter, and be at most {MAX_NAME_LENGTH} characters"
                ),
            );
        }
    }

    fn check_env_name(&mut self, path: &str, name: &str) {
        let valid = name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        if !valid {
            self.problem(
                path,
                format!(
                    "invalid variable name `{name}`: use letters, digits and `_`, not starting with a digit"
                ),
            );
        } else if BUILT_IN_VARIABLES.contains(&name) {
            self.problem(
                path,
                format!("`{name}` is set by stako itself and can't be declared in `env`"),
            );
        }
    }

    fn check_compose_files(&mut self, files: &StringOrList) {
        let files: Vec<(String, &String)> = match files {
            StringOrList::String(file) => vec![("compose.file".to_owned(), file)],
            StringOrList::List(list) if list.is_empty() => {
                self.problem("compose.file", "list at least one Compose file");
                Vec::new()
            }
            StringOrList::List(list) => list
                .iter()
                .enumerate()
                .map(|(position, file)| (format!("compose.file[{position}]"), file))
                .collect(),
        };
        for (path, file) in files {
            if file.trim().is_empty() {
                self.problem(&path, "the Compose file path is empty");
            } else if file.contains(':') {
                self.problem(
                    &path,
                    "a Compose file path can't contain `:`, because `COMPOSE_FILE` separates files with it",
                );
            }
            self.forbid_templates(&path, file, "compose.file");
        }
    }

    fn forbid_templates(&mut self, path: &str, value: &str, field: &str) {
        let has_template = match template::parse(value) {
            Ok(segments) => template::has_references(&segments),
            Err(_) => true,
        };
        if has_template {
            self.problem(
                path,
                format!(
                    "templates are not allowed in `{field}`; they are allowed in `run`, `url`, `env` values and `health` fields"
                ),
            );
        }
    }

    fn check_template(
        &mut self,
        path: &str,
        value: &str,
        scope: &Scope<'_>,
    ) -> Option<Vec<Segment>> {
        match template::parse(value) {
            Ok(segments) => {
                for segment in &segments {
                    if let Segment::Ref(reference) = segment {
                        self.check_reference(path, reference, scope);
                    }
                }
                Some(segments)
            }
            Err(message) => {
                self.problem(path, message);
                None
            }
        }
    }

    fn check_reference(&mut self, path: &str, reference: &Reference, scope: &Scope<'_>) {
        let subject_name = |subject: &Subject| match subject {
            Subject::This => scope.service.map(str::to_owned),
            Subject::Service(name) => Some(name.clone()),
        };
        let uses_self = matches!(
            reference,
            Reference::Port {
                subject: Subject::This,
                ..
            } | Reference::Url(Subject::This)
                | Reference::Artifact
        );
        if uses_self && scope.service.is_none() {
            self.problem(
                path,
                format!(
                    "unknown reference `{reference}`: `self` can only be used inside a service"
                ),
            );
            return;
        }
        match reference {
            Reference::Port { subject, port } => {
                let Some(service) = subject_name(subject) else {
                    return;
                };
                let Some(target) = self.spec.services.get(&service) else {
                    self.problem(
                        path,
                        format!("unknown reference `{reference}`: there is no service `{service}`"),
                    );
                    return;
                };
                if !declared_ports(target).contains_key(port) {
                    let message = if port == template::MAIN_PORT {
                        format!(
                            "unknown reference `{reference}`: service `{service}` has no `port` (or `ports.main`)"
                        )
                    } else {
                        format!(
                            "unknown reference `{reference}`: service `{service}` has no port `{port}`"
                        )
                    };
                    self.problem(path, message);
                }
            }
            Reference::Url(subject) => {
                let Some(service) = subject_name(subject) else {
                    return;
                };
                match self.spec.services.get(&service) {
                    None => self.problem(
                        path,
                        format!("unknown reference `{reference}`: there is no service `{service}`"),
                    ),
                    Some(target) if target.url.is_none() => self.problem(
                        path,
                        format!(
                            "unknown reference `{reference}`: service `{service}` has no `url`"
                        ),
                    ),
                    Some(_) => self.add_edge(scope, TemplateNode::Url(service)),
                }
            }
            Reference::Artifact => {
                let service = scope.service.unwrap_or_default();
                let has_artifact = self
                    .spec
                    .services
                    .get(service)
                    .is_some_and(|target| target.artifact.is_some());
                if !has_artifact {
                    self.problem(
                        path,
                        format!(
                            "unknown reference `{reference}`: service `{service}` has no `artifact`"
                        ),
                    );
                }
            }
            Reference::Env(name) => {
                if self.spec.env().contains_key(name) {
                    self.add_edge(scope, TemplateNode::Env(name.clone()));
                } else {
                    self.problem(
                        path,
                        format!(
                            "unknown reference `{reference}`: the top-level `env` has no `{name}`"
                        ),
                    );
                }
            }
            Reference::StackName
            | Reference::StackId
            | Reference::StackDir
            | Reference::ManifestDir => {}
        }
    }

    fn add_edge(&mut self, scope: &Scope<'_>, target: TemplateNode) {
        if let Some(node) = &scope.node {
            self.template_edges
                .entry(node.clone())
                .or_default()
                .insert(target);
        }
    }

    fn check_command(
        &mut self,
        path: &str,
        field: &str,
        command: &StringOrList,
        templates: Templates,
        scope: Option<&Scope<'_>>,
    ) {
        let check_text = |checker: &mut Self, item_path: &str, text: &str| match (templates, scope)
        {
            (Templates::Allowed, Some(scope)) => checker.check_template(item_path, text, scope),
            _ => {
                checker.forbid_templates(item_path, text, field);
                Some(vec![Segment::Text(text.to_owned())])
            }
        };
        match command {
            StringOrList::String(line) => {
                if let Some(segments) = check_text(self, path, line)
                    && let Err(message) = template::split_command_line(&segments)
                {
                    self.problem(path, format!("the command {message}"));
                }
            }
            StringOrList::List(items) => {
                if items.is_empty() {
                    self.problem(path, "the command is empty");
                }
                for (position, item) in items.iter().enumerate() {
                    check_text(self, &format!("{path}[{position}]"), item);
                }
            }
        }
    }

    fn check_service(&mut self, name: &'a str, service: &'a ServiceSpec) {
        let base = format!("services.{name}");
        self.check_name(&base, name, "a service name");
        if RESERVED_SERVICE_NAMES.contains(&name) {
            self.problem(
                &base,
                format!("`{name}` is reserved for templates and can't be a service name"),
            );
        }
        let scope = Scope {
            service: Some(name),
            node: None,
        };
        let kind = service.kind();

        match (&service.run, &service.compose) {
            (None, None) => {
                self.problem(&base, "the service has no driver: set `run` or `compose`")
            }
            (Some(_), Some(_)) => self.problem(
                &base,
                "the service sets both `run` and `compose`: a service has exactly one driver",
            ),
            _ => {}
        }

        if let Some(run) = &service.run {
            self.check_command(
                &format!("{base}.run"),
                "run",
                run,
                Templates::Allowed,
                Some(&scope),
            );
        }
        if let Some(compose) = &service.compose {
            self.check_compose_service(&base, name, service, compose);
        }
        if let Some(cwd) = &service.cwd {
            self.check_path(&format!("{base}.cwd"), cwd, "cwd");
        }
        if let Some(build) = &service.build {
            self.check_command(
                &format!("{base}.build"),
                "build",
                build,
                Templates::Forbidden,
                None,
            );
        }
        if let Some(artifact) = &service.artifact {
            let path = format!("{base}.artifact");
            self.check_path(&path, artifact, "artifact");
            if Path::new(artifact).is_absolute() {
                self.problem(
                    &path,
                    "`artifact` must be relative to the manifest's directory, so the manifest works in every checkout",
                );
            } else if !artifact.trim().is_empty()
                && contains_manifest_dir(self.manifest_dir, artifact)
            {
                self.problem(
                    &path,
                    "`artifact` names the manifest's directory or one that contains it; name the file or directory the build produces",
                );
            }
            if service.build.is_none() {
                self.problem(&path, "`artifact` needs a `build` that produces it");
            }
        }

        self.check_service_ports(&base, service);

        if let Some(timeout) = service.stop.as_ref().and_then(|stop| stop.timeout)
            && timeout.0.is_zero()
        {
            self.problem(
                format!("{base}.stop.timeout"),
                "`timeout` must be longer than zero",
            );
        }

        if let Some(url) = &service.url {
            let url_scope = Scope {
                service: Some(name),
                node: Some(TemplateNode::Url(name.to_owned())),
            };
            self.check_template(&format!("{base}.url"), url, &url_scope);
        }
        self.check_env_map(&format!("{base}.env"), service.env(), &scope);

        if let Some(after) = &service.after {
            self.check_after(&base, after);
        }
        if let Some(health) = &service.health {
            if kind == Kind::Task {
                self.problem(
                    format!("{base}.health"),
                    "a task can't have a health check: it is ready when it completes",
                );
            }
            self.check_health(&base, name, service, health, &scope);
        }
        if let Some(platform) = &service.platform {
            for (platform_name, block) in [("macos", &platform.macos), ("linux", &platform.linux)] {
                let Some(block) = block else { continue };
                let path = format!("{base}.platform.{platform_name}");
                if let Some(run) = &block.run {
                    let run_path = format!("{path}.run");
                    if service.run.is_none() {
                        self.problem(
                            &run_path,
                            "a platform block can only replace `run` on a service that sets `run`",
                        );
                    }
                    self.check_command(&run_path, "run", run, Templates::Allowed, Some(&scope));
                }
                if let Some(cwd) = &block.cwd {
                    let cwd_path = format!("{path}.cwd");
                    if service.compose.is_some() {
                        self.problem(&cwd_path, "a `compose:` service can't set `cwd`");
                    }
                    self.check_path(&cwd_path, cwd, "cwd");
                }
                let env_path = format!("{path}.env");
                if service.compose.is_some() && !block.env().is_empty() {
                    self.problem(&env_path, COMPOSE_ENV_PROBLEM);
                }
                self.check_env_map(&env_path, block.env(), &scope);
            }
        }
    }

    fn check_compose_service(
        &mut self,
        base: &str,
        name: &str,
        service: &ServiceSpec,
        compose: &str,
    ) {
        let path = format!("{base}.compose");
        if self.spec.compose.is_none() {
            self.problem(
                &path,
                format!(
                    "service `{name}` uses `compose:` but the manifest has no top-level `compose` section"
                ),
            );
        }
        if compose.trim().is_empty() {
            self.problem(&path, "name the Compose service to run");
        }
        self.forbid_templates(&path, compose, "compose");
        let forbidden = [
            ("build", service.build.is_some()),
            ("artifact", service.artifact.is_some()),
            ("cwd", service.cwd.is_some()),
            (
                "stop.signal",
                service
                    .stop
                    .as_ref()
                    .is_some_and(|stop| stop.signal.is_some()),
            ),
        ];
        for (field, set) in forbidden {
            if set {
                self.problem(
                    format!("{base}.{field}"),
                    format!("a `compose:` service can't set `{field}`"),
                );
            }
        }
        if !service.env().is_empty() {
            self.problem(format!("{base}.env"), COMPOSE_ENV_PROBLEM);
        }
    }

    fn check_path(&mut self, path: &str, value: &str, field: &str) {
        if value.trim().is_empty() {
            self.problem(path, format!("`{field}` is empty"));
        }
        self.forbid_templates(path, value, field);
    }

    fn check_env_map(&mut self, path: &str, env: &BTreeMap<String, String>, scope: &Scope<'_>) {
        for (key, value) in env {
            let entry = format!("{path}.{key}");
            self.check_env_name(&entry, key);
            self.check_template(&entry, value, scope);
        }
    }

    fn check_service_ports(&mut self, base: &str, service: &ServiceSpec) {
        if service.port.is_some() && service.ports.is_some() {
            self.problem(
                base,
                "the service sets both `port` and `ports`: use `ports` with a `main` entry instead of `port`",
            );
        }
        for port_name in service.ports.iter().flatten().map(|(name, _)| name) {
            self.check_name(
                &format!("{base}.ports.{port_name}"),
                port_name,
                "a port name",
            );
        }
    }

    fn check_after(&mut self, base: &str, after: &AfterSpec) {
        let entries: Vec<(String, &String, Option<Condition>)> = match after {
            AfterSpec::List(names) => {
                let mut seen = BTreeSet::new();
                let mut entries = Vec::new();
                for (position, name) in names.iter().enumerate() {
                    let path = format!("{base}.after[{position}]");
                    if !seen.insert(name) {
                        self.problem(&path, format!("`{name}` is listed twice"));
                    }
                    entries.push((path, name, None));
                }
                entries
            }
            AfterSpec::Map(map) => map
                .iter()
                .map(|(name, condition)| (format!("{base}.after.{name}"), name, Some(*condition)))
                .collect(),
        };
        for (path, name, condition) in entries {
            let Some(target) = self.spec.services.get(name) else {
                self.problem(&path, format!("`after` names unknown service `{name}`"));
                continue;
            };
            let target_kind = target.kind();
            match (target_kind, condition) {
                (Kind::Task, Some(condition @ (Condition::Healthy | Condition::Started))) => {
                    self.problem(
                        &path,
                        format!(
                            "`{name}` is a task, so it can only be waited on as `completed`, not `{}`",
                            condition.name()
                        ),
                    );
                }
                (Kind::Service, Some(Condition::Completed)) => self.problem(
                    &path,
                    format!(
                        "`{name}` is a service, so it can't be `completed`: wait for `healthy` or `started`"
                    ),
                ),
                _ => {}
            }
        }
    }

    fn check_health(
        &mut self,
        base: &str,
        name: &str,
        service: &ServiceSpec,
        health: &HealthSpec,
        scope: &Scope<'_>,
    ) {
        let path = format!("{base}.health");
        let types = [
            health.http.is_some(),
            health.tcp.is_some(),
            health.cmd.is_some(),
            health.log.is_some(),
        ];
        match types.iter().filter(|set| **set).count() {
            0 => self.problem(
                &path,
                "set exactly one check type: `http`, `tcp`, `cmd` or `log`",
            ),
            1 => {}
            _ => self.problem(
                &path,
                "set only one check type: `http`, `tcp`, `cmd` or `log`",
            ),
        }
        for (field, duration) in [("interval", health.interval), ("timeout", health.timeout)] {
            if duration.is_some_and(|duration| duration.0.is_zero()) {
                self.problem(
                    format!("{path}.{field}"),
                    format!("`{field}` must be longer than zero"),
                );
            }
        }
        if let Some(http) = &health.http {
            self.check_http(&path, name, service, http, scope);
        }
        if let Some(TcpSpec::Template(text)) = &health.tcp {
            let tcp_path = format!("{path}.tcp");
            if let Some(segments) = self.check_template(&tcp_path, text, scope)
                && !template::has_references(&segments)
                && !is_port_number(text)
            {
                self.problem(
                    &tcp_path,
                    format!(
                        "`{text}` is not a port: use a number from 1 to 65535, or a template such as \"{{{{ self.port }}}}\""
                    ),
                );
            }
        }
        if let Some(cmd) = &health.cmd {
            self.check_command(
                &format!("{path}.cmd"),
                "health.cmd",
                cmd,
                Templates::Allowed,
                Some(scope),
            );
        }
        if let Some(pattern) = &health.log {
            let log_path = format!("{path}.log");
            if let Some(segments) = self.check_template(&log_path, pattern, scope)
                && !template::has_references(&segments)
                && let Err(error) = regex::Regex::new(&render_text(&segments))
            {
                self.problem(&log_path, format!("invalid regular expression: {error}"));
            }
        }
    }

    fn check_http(
        &mut self,
        path: &str,
        name: &str,
        service: &ServiceSpec,
        http: &HttpSpec,
        scope: &Scope<'_>,
    ) {
        let http_path = format!("{path}.http");
        let needs_url = |checker: &mut Self, at: &str| {
            if service.url.is_none() {
                checker.problem(
                    at,
                    format!(
                        "an `http` check with a path is relative to the service's `url`, but `{name}` has no `url`: add one, or use the long form with `url`"
                    ),
                );
            }
        };
        match http {
            HttpSpec::Path(request_path) => {
                needs_url(self, &http_path);
                self.check_template(&http_path, request_path, scope);
            }
            HttpSpec::Request(request) => {
                match (&request.path, &request.url) {
                    (Some(request_path), None) => {
                        let at = format!("{http_path}.path");
                        needs_url(self, &at);
                        self.check_template(&at, request_path, scope);
                    }
                    (None, Some(url)) => {
                        self.check_template(&format!("{http_path}.url"), url, scope);
                    }
                    (Some(_), Some(_)) => {
                        self.problem(&http_path, "set only one of `path` and `url`")
                    }
                    (None, None) => self.problem(&http_path, "set one of `path` and `url`"),
                }
                if let Some(method) = &request.method {
                    let at = format!("{http_path}.method");
                    let segments = self.check_template(&at, method, scope);
                    let valid_token = !method.is_empty()
                        && method
                            .chars()
                            .all(|c| c.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~".contains(c));
                    if segments.is_some_and(|segments| !template::has_references(&segments))
                        && !valid_token
                    {
                        self.problem(&at, format!("`{method}` is not an HTTP method"));
                    }
                }
                for (header, value) in request.headers() {
                    let at = format!("{http_path}.headers.{header}");
                    if header.is_empty()
                        || !header
                            .chars()
                            .all(|c| c.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~".contains(c))
                    {
                        self.problem(&at, format!("`{header}` is not a valid header name"));
                    }
                    self.check_template(&at, value, scope);
                }
                if let Some(body) = &request.body {
                    self.check_template(&format!("{http_path}.body"), body, scope);
                }
                if let Some(crate::spec::ExpectSpec::Many(statuses)) = &request.expect
                    && statuses.is_empty()
                {
                    self.problem(
                        format!("{http_path}.expect"),
                        "list at least one status, or leave `expect` out to accept any 2xx",
                    );
                }
            }
        }
    }

    fn check_ports(&mut self) {
        let mut owners: BTreeMap<u16, (String, String)> = BTreeMap::new();
        let mut count = 0;
        for (service_name, service) in &self.spec.services {
            let shorthand = service
                .port
                .map(|port| ("port".to_owned(), template::MAIN_PORT.to_owned(), port.0));
            let named =
                service.ports.iter().flatten().map(|(port_name, port)| {
                    (format!("ports.{port_name}"), port_name.clone(), port.0)
                });
            for (field, port_name, number) in shorthand.into_iter().chain(named) {
                count += 1;
                if let Some((owner_service, owner_port)) = owners.get(&number) {
                    let path = format!("services.{service_name}.{field}");
                    let message = format!(
                        "port {number} is also the default for `{owner_service}` port `{owner_port}`: two ports can't share a default"
                    );
                    self.problem(path, message);
                } else {
                    owners.insert(number, (service_name.clone(), port_name));
                }
            }
        }
        if count > MAX_PORTS {
            self.problem(
                "services",
                format!("the manifest declares {count} ports; at most {MAX_PORTS} are allowed"),
            );
        }
    }

    fn check_after_cycles(&mut self) {
        let edges: BTreeMap<String, BTreeSet<String>> = self
            .spec
            .services
            .iter()
            .map(|(name, service)| {
                let targets = after_targets(service)
                    .into_iter()
                    .filter(|target| self.spec.services.contains_key(target))
                    .collect();
                (name.clone(), targets)
            })
            .collect();
        for cycle in find_cycles(&edges) {
            let first = &cycle[0];
            let shown: Vec<&str> = cycle.iter().chain([first]).map(String::as_str).collect();
            self.problem(
                format!("services.{first}.after"),
                format!("`after` forms a cycle: {}", shown.join(" → ")),
            );
        }
    }

    fn check_template_cycles(&mut self) {
        let edges = std::mem::take(&mut self.template_edges);
        for cycle in find_cycles(&edges) {
            let first = &cycle[0];
            let shown: Vec<String> = cycle
                .iter()
                .chain([first])
                .map(TemplateNode::reference)
                .collect();
            self.problem(
                first.path(),
                format!("references form a cycle: {}", shown.join(" → ")),
            );
        }
    }

    fn check_profiles(&mut self) {
        for (profile, services) in self.spec.profiles() {
            let path = format!("profiles.{profile}");
            self.check_name(&path, profile, "a profile name");
            for (position, service) in services.iter().enumerate() {
                if !self.spec.services.contains_key(service) {
                    self.problem(
                        format!("{path}[{position}]"),
                        format!("profile `{profile}` names unknown service `{service}`"),
                    );
                }
            }
        }
    }
}

fn is_port_number(text: &str) -> bool {
    text.trim().parse::<u16>().is_ok_and(|port| port > 0)
}

fn render_text(segments: &[Segment]) -> String {
    segments
        .iter()
        .map(|segment| match segment {
            Segment::Text(text) => text.as_str(),
            Segment::Ref(_) => "",
        })
        .collect()
}

pub(crate) fn declared_ports(service: &ServiceSpec) -> BTreeMap<String, u16> {
    match (&service.port, &service.ports) {
        (Some(port), _) => BTreeMap::from([(template::MAIN_PORT.to_owned(), port.0)]),
        (None, Some(ports)) => ports
            .iter()
            .map(|(name, port)| (name.clone(), port.0))
            .collect(),
        (None, None) => BTreeMap::new(),
    }
}

pub(crate) fn after_targets(service: &ServiceSpec) -> Vec<String> {
    match &service.after {
        None => Vec::new(),
        Some(AfterSpec::List(names)) => names.clone(),
        Some(AfterSpec::Map(map)) => map.keys().cloned().collect(),
    }
}

fn contains_manifest_dir(manifest_dir: &Path, artifact: &str) -> bool {
    let canonical_dir = std::fs::canonicalize(manifest_dir).ok();
    [Some(manifest_dir.to_path_buf()), canonical_dir]
        .into_iter()
        .flatten()
        .any(|dir| dir.starts_with(crate::load::relative_to(&dir, artifact)))
}
