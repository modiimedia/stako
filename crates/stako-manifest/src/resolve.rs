use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::time::Duration;

use arri::Arri;

use crate::load::relative_to;
use crate::spec::{
    AfterSpec, Condition, ExpectSpec, HealthSpec, HttpRequestSpec, HttpSpec, Kind, ManifestSpec,
    Restart, ServiceSpec, Signal, StringOrList, TcpSpec,
};
use crate::template::{self, Reference, Segment, Subject};
use crate::validate::declared_ports;

pub(crate) const DEFAULT_COMPOSE_COMMAND: [&str; 2] = ["docker", "compose"];
pub(crate) const DEFAULT_HEALTH_INTERVAL: Duration = Duration::from_secs(1);
pub(crate) const DEFAULT_HEALTH_TIMEOUT: Duration = Duration::from_secs(60);
pub(crate) const DEFAULT_STOP_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Platform {
    Macos,
    Linux,
}

impl Platform {
    pub fn current() -> Platform {
        if cfg!(target_os = "macos") {
            Platform::Macos
        } else {
            Platform::Linux
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PortKey {
    pub service: String,
    pub name: String,
}

impl PortKey {
    pub fn new(service: impl Into<String>, name: impl Into<String>) -> PortKey {
        PortKey {
            service: service.into(),
            name: name.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortRequest {
    pub service: String,
    pub name: String,
    pub default: u16,
}

impl PortRequest {
    pub fn key(&self) -> PortKey {
        PortKey::new(&self.service, &self.name)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackFacts {
    pub name: String,
    pub id: String,
    pub dir: PathBuf,
    pub manifest_dir: PathBuf,
    pub ports: BTreeMap<PortKey, u16>,
    pub platform: Platform,
    pub artifacts: BTreeMap<String, PathBuf>,
}

/// A stack with every template resolved: what the supervisor runs and the CLI prints.
#[derive(Debug, Clone, PartialEq, Eq, Arri)]
pub struct ResolvedStack {
    /// The services the stack starts, by name.
    pub services: BTreeMap<String, ResolvedService>,
    /// The environment for `stako exec`, `stako run` and `stako env`: the top-level `env` plus the built-in variables.
    pub client_env: BTreeMap<String, String>,
    /// The stack's Compose project, if the manifest uses Compose.
    pub compose: Option<ResolvedCompose>,
}

/// The stack's Compose project.
#[derive(Debug, Clone, PartialEq, Eq, Arri)]
pub struct ResolvedCompose {
    /// The project name, `stako-<stack id>`.
    pub project: String,
    /// Absolute paths of the Compose files.
    pub files: Vec<String>,
    /// The Compose command as an argument vector, such as `["docker", "compose"]`.
    pub command: Vec<String>,
}

/// One service, ready to run.
#[derive(Debug, Clone, PartialEq, Eq, Arri)]
pub struct ResolvedService {
    /// `service` or `task`.
    pub kind: Kind,
    /// How to run it.
    pub driver: Driver,
    /// The full environment: top-level `env`, the service's `env`, its platform block's `env`, then the built-in variables.
    pub env: BTreeMap<String, String>,
    /// The service's resolved `url`, if it has one.
    pub url: Option<String>,
    /// Port name → port number.
    pub ports: BTreeMap<String, u16>,
    /// How to tell it is ready.
    pub health: Option<Health>,
    /// Service name → what must be true of it before this service starts.
    pub after: BTreeMap<String, Condition>,
    /// When to restart it after it exits.
    pub restart: Restart,
    /// How to stop it.
    pub stop: Stop,
    /// The pinned artifact's path, if the service has one.
    pub artifact: Option<String>,
}

/// How a service runs.
#[derive(Debug, Clone, PartialEq, Eq, Arri)]
#[arri(tag_key = "type", rename_all = "lowercase")]
pub enum Driver {
    /// A host process.
    Run {
        /// The argument vector.
        argv: Vec<String>,
        /// The absolute working directory.
        cwd: String,
    },
    /// A service from the Compose file.
    Compose {
        /// The Compose service's name.
        service: String,
    },
}

/// A health check with its timing.
#[derive(Debug, Clone, PartialEq, Eq, Arri)]
pub struct Health {
    /// What to check.
    pub check: Check,
    /// Milliseconds between attempts.
    pub interval_ms: u32,
    /// Milliseconds before the service is marked failed.
    pub timeout_ms: u32,
}

impl Health {
    pub fn interval(&self) -> Duration {
        Duration::from_millis(self.interval_ms.into())
    }

    pub fn timeout(&self) -> Duration {
        Duration::from_millis(self.timeout_ms.into())
    }
}

/// One kind of health check.
#[derive(Debug, Clone, PartialEq, Eq, Arri)]
#[arri(tag_key = "type", rename_all = "lowercase")]
pub enum Check {
    /// An HTTP request that must get an expected status.
    Http {
        /// The absolute URL.
        url: String,
        /// The HTTP method.
        method: String,
        /// Request headers.
        headers: BTreeMap<String, String>,
        /// The request body, if any.
        body: Option<String>,
        /// Which statuses count as healthy.
        expect: Expect,
    },
    /// A TCP connection to `127.0.0.1:<port>`.
    Tcp {
        /// The port to connect to.
        port: u16,
    },
    /// A command that must exit with status 0, run with the service's environment.
    Cmd {
        /// The argument vector.
        argv: Vec<String>,
        /// The absolute working directory: the manifest's directory.
        cwd: String,
    },
    /// A line of the service's output that must match a regular expression.
    Log {
        /// The regular expression.
        pattern: String,
    },
}

/// Which HTTP statuses count as healthy.
#[derive(Debug, Clone, PartialEq, Eq, Arri)]
#[arri(tag_key = "type", rename_all = "snake_case")]
pub enum Expect {
    /// Any 2xx status.
    AnySuccess,
    /// Only the listed statuses.
    Statuses {
        /// The statuses.
        statuses: Vec<u16>,
    },
}

impl Expect {
    pub fn accepts(&self, status: u16) -> bool {
        match self {
            Expect::AnySuccess => (200..300).contains(&status),
            Expect::Statuses { statuses } => statuses.contains(&status),
        }
    }
}

/// How to stop a service.
#[derive(Debug, Clone, PartialEq, Eq, Arri)]
pub struct Stop {
    /// The signal sent first.
    pub signal: Signal,
    /// Milliseconds to wait before `SIGKILL`.
    pub timeout_ms: u32,
}

impl Stop {
    pub fn timeout(&self) -> Duration {
        Duration::from_millis(self.timeout_ms.into())
    }
}

fn millis(duration: Duration) -> u32 {
    u32::try_from(duration.as_millis()).unwrap_or(u32::MAX)
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ResolveError {
    #[error("no port number was given for service `{}` port `{}`", .0.service, .0.name)]
    MissingPort(PortKey),
    #[error(
        "service `{0}` uses `{{{{ self.artifact }}}}`, but no pinned artifact was given for it"
    )]
    MissingArtifact(String),
    #[error("there is no service `{0}` to start")]
    UnknownService(String),
    #[error(
        "service `{service}`: the `tcp` health check resolved to `{value}`, which is not a port"
    )]
    InvalidTcpPort { service: String, value: String },
    #[error("service `{service}`: {message}")]
    Invalid { service: String, message: String },
}

pub(crate) fn resolve(
    spec: &ManifestSpec,
    facts: &StackFacts,
    selected: &BTreeSet<String>,
) -> Result<ResolvedStack, ResolveError> {
    if let Some(unknown) = selected
        .iter()
        .find(|name| !spec.services.contains_key(*name))
    {
        return Err(ResolveError::UnknownService(unknown.clone()));
    }
    let resolver = Resolver {
        spec,
        facts,
        env: RefCell::default(),
        urls: RefCell::default(),
    };
    let compose = spec.compose.as_ref().map(|compose| ResolvedCompose {
        project: format!("stako-{}", facts.id),
        files: match &compose.file {
            StringOrList::String(file) => vec![resolver.path(file)],
            StringOrList::List(files) => files.iter().map(|file| resolver.path(file)).collect(),
        },
        command: match &compose.command {
            None => DEFAULT_COMPOSE_COMMAND
                .iter()
                .map(|word| (*word).to_owned())
                .collect(),
            Some(command) => plain_argv(command),
        },
    });

    let mut shared_env = BTreeMap::new();
    for name in spec.env().keys() {
        shared_env.insert(name.clone(), resolver.env_value(name)?);
    }
    for (name, service) in &spec.services {
        for port_name in declared_ports(service).into_keys() {
            resolver.port(&PortKey::new(name, port_name))?;
        }
        if service.url.is_some() {
            resolver.url(name)?;
        }
    }
    let built_in = built_in_variables(facts, compose.as_ref());

    let mut services = BTreeMap::new();
    for name in selected {
        let service = &spec.services[name];
        services.insert(
            name.clone(),
            resolver.service(name, service, &shared_env, &built_in)?,
        );
    }
    let mut client_env = shared_env;
    client_env.extend(built_in);
    Ok(ResolvedStack {
        services,
        client_env,
        compose,
    })
}

fn built_in_variables(
    facts: &StackFacts,
    compose: Option<&ResolvedCompose>,
) -> BTreeMap<String, String> {
    let mut variables = BTreeMap::from([
        ("STAKO_STACK".to_owned(), facts.name.clone()),
        ("STAKO_STACK_ID".to_owned(), facts.id.clone()),
        ("STAKO_STACK_DIR".to_owned(), path_text(&facts.dir)),
    ]);
    if let Some(compose) = compose {
        variables.insert("COMPOSE_PROJECT_NAME".to_owned(), compose.project.clone());
        variables.insert("COMPOSE_FILE".to_owned(), compose.files.join(":"));
    }
    variables
}

pub(crate) fn plain_argv(command: &StringOrList) -> Vec<String> {
    match command {
        StringOrList::List(items) => items.clone(),
        StringOrList::String(line) => shell_words::split(line).unwrap_or_default(),
    }
}

fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

struct Resolver<'a> {
    spec: &'a ManifestSpec,
    facts: &'a StackFacts,
    env: RefCell<HashMap<String, String>>,
    urls: RefCell<HashMap<String, String>>,
}

impl Resolver<'_> {
    fn path(&self, relative: &str) -> String {
        path_text(&relative_to(&self.facts.manifest_dir, relative))
    }

    fn service(
        &self,
        name: &str,
        service: &ServiceSpec,
        shared_env: &BTreeMap<String, String>,
        built_in: &BTreeMap<String, String>,
    ) -> Result<ResolvedService, ResolveError> {
        let kind = service.kind();
        let block = service
            .platform
            .as_ref()
            .and_then(|platform| match self.facts.platform {
                Platform::Macos => platform.macos.as_ref(),
                Platform::Linux => platform.linux.as_ref(),
            });

        let driver = match &service.compose {
            Some(compose) => Driver::Compose {
                service: compose.clone(),
            },
            None => {
                let run = block
                    .and_then(|block| block.run.as_ref())
                    .or(service.run.as_ref())
                    .ok_or_else(|| ResolveError::Invalid {
                        service: name.to_owned(),
                        message: "the service has no `run` command".to_owned(),
                    })?;
                let cwd = block
                    .and_then(|block| block.cwd.as_deref())
                    .or(service.cwd.as_deref())
                    .unwrap_or(".");
                Driver::Run {
                    argv: self.command(run, name)?,
                    cwd: self.path(cwd),
                }
            }
        };

        let mut env = shared_env.clone();
        let platform_env = block.map(|block| block.env()).into_iter().flatten();
        for (key, value) in service.env().iter().chain(platform_env) {
            env.insert(key.clone(), self.render(value, Some(name))?);
        }
        env.extend(built_in.clone());

        let mut ports = BTreeMap::new();
        for port_name in declared_ports(service).into_keys() {
            let number = self.port(&PortKey::new(name, &port_name))?;
            ports.insert(port_name, number);
        }

        let url = match &service.url {
            Some(_) => Some(self.url(name)?),
            None => None,
        };

        let health = match &service.health {
            Some(health) => Some(self.health(name, health, url.as_deref())?),
            None => None,
        };

        let after = match &service.after {
            None => BTreeMap::new(),
            Some(AfterSpec::Map(map)) => map.clone(),
            Some(AfterSpec::List(names)) => names
                .iter()
                .map(|target| {
                    let condition = match self.spec.services.get(target).map(ServiceSpec::kind) {
                        Some(Kind::Task) => Condition::Completed,
                        _ => Condition::Healthy,
                    };
                    (target.clone(), condition)
                })
                .collect(),
        };

        let restart = service.restart.unwrap_or(match kind {
            Kind::Service => Restart::OnFailure,
            Kind::Task => Restart::Never,
        });
        let stop_spec = service.stop.clone().unwrap_or_default();
        let stop = Stop {
            signal: stop_spec.signal.unwrap_or(Signal::Term),
            timeout_ms: millis(
                stop_spec
                    .timeout
                    .map_or(DEFAULT_STOP_TIMEOUT, |timeout| timeout.0),
            ),
        };

        Ok(ResolvedService {
            kind,
            driver,
            env,
            url,
            ports,
            health,
            after,
            restart,
            stop,
            artifact: self.facts.artifacts.get(name).map(|path| path_text(path)),
        })
    }

    fn health(
        &self,
        name: &str,
        health: &HealthSpec,
        url: Option<&str>,
    ) -> Result<Health, ResolveError> {
        let check = if let Some(http) = &health.http {
            let request = match http {
                HttpSpec::Path(path) => HttpRequestSpec {
                    path: Some(path.clone()),
                    ..Default::default()
                },
                HttpSpec::Request(request) => request.clone(),
            };
            let target = match (&request.path, &request.url) {
                (_, Some(full)) => self.render(full, Some(name))?,
                (Some(path), None) => {
                    join_url(url.unwrap_or_default(), &self.render(path, Some(name))?)
                }
                (None, None) => url.unwrap_or_default().to_owned(),
            };
            let mut headers = BTreeMap::new();
            for (header, value) in request.headers() {
                headers.insert(header.clone(), self.render(value, Some(name))?);
            }
            Check::Http {
                url: target,
                method: match &request.method {
                    Some(method) => self.render(method, Some(name))?,
                    None => "GET".to_owned(),
                },
                headers,
                body: match &request.body {
                    Some(body) => Some(self.render(body, Some(name))?),
                    None => None,
                },
                expect: match &request.expect {
                    None => Expect::AnySuccess,
                    Some(ExpectSpec::One(status)) => Expect::Statuses {
                        statuses: vec![*status],
                    },
                    Some(ExpectSpec::Many(statuses)) => Expect::Statuses {
                        statuses: statuses.clone(),
                    },
                },
            }
        } else if let Some(tcp) = &health.tcp {
            let port = match tcp {
                TcpSpec::Port(port) => *port,
                TcpSpec::Template(text) => {
                    let value = self.render(text, Some(name))?;
                    value
                        .trim()
                        .parse::<u16>()
                        .ok()
                        .filter(|port| *port > 0)
                        .ok_or_else(|| ResolveError::InvalidTcpPort {
                            service: name.to_owned(),
                            value,
                        })?
                }
            };
            Check::Tcp { port }
        } else if let Some(cmd) = &health.cmd {
            Check::Cmd {
                argv: self.command(cmd, name)?,
                cwd: path_text(&self.facts.manifest_dir),
            }
        } else if let Some(pattern) = &health.log {
            Check::Log {
                pattern: self.render(pattern, Some(name))?,
            }
        } else {
            return Err(ResolveError::Invalid {
                service: name.to_owned(),
                message: "the health check has no check type".to_owned(),
            });
        };
        Ok(Health {
            check,
            interval_ms: millis(
                health
                    .interval
                    .map_or(DEFAULT_HEALTH_INTERVAL, |interval| interval.0),
            ),
            timeout_ms: millis(
                health
                    .timeout
                    .map_or(DEFAULT_HEALTH_TIMEOUT, |timeout| timeout.0),
            ),
        })
    }

    fn command(&self, command: &StringOrList, service: &str) -> Result<Vec<String>, ResolveError> {
        let invalid = |message: String| ResolveError::Invalid {
            service: service.to_owned(),
            message,
        };
        match command {
            StringOrList::List(items) => items
                .iter()
                .map(|item| self.render(item, Some(service)))
                .collect(),
            StringOrList::String(line) => {
                let segments = template::parse(line).map_err(invalid)?;
                let words = template::split_command_line(&segments)
                    .map_err(|message| invalid(format!("the command {message}")))?;
                words
                    .iter()
                    .map(|word| self.render_segments(word, Some(service)))
                    .collect()
            }
        }
    }

    fn render(&self, text: &str, service: Option<&str>) -> Result<String, ResolveError> {
        let segments = template::parse(text).map_err(|message| ResolveError::Invalid {
            service: service.unwrap_or_default().to_owned(),
            message,
        })?;
        self.render_segments(&segments, service)
    }

    fn render_segments(
        &self,
        segments: &[Segment],
        service: Option<&str>,
    ) -> Result<String, ResolveError> {
        let mut out = String::new();
        for segment in segments {
            match segment {
                Segment::Text(text) => out.push_str(text),
                Segment::Ref(reference) => out.push_str(&self.value(reference, service)?),
            }
        }
        Ok(out)
    }

    fn env_value(&self, name: &str) -> Result<String, ResolveError> {
        if let Some(value) = self.env.borrow().get(name) {
            return Ok(value.clone());
        }
        let template = self
            .spec
            .env()
            .get(name)
            .map(String::as_str)
            .unwrap_or_default();
        let value = self.render(template, None)?;
        self.env.borrow_mut().insert(name.to_owned(), value.clone());
        Ok(value)
    }

    fn url(&self, service: &str) -> Result<String, ResolveError> {
        if let Some(value) = self.urls.borrow().get(service) {
            return Ok(value.clone());
        }
        let template = self
            .spec
            .services
            .get(service)
            .and_then(|spec| spec.url.as_deref())
            .unwrap_or_default();
        let value = self.render(template, Some(service))?;
        self.urls
            .borrow_mut()
            .insert(service.to_owned(), value.clone());
        Ok(value)
    }

    fn value(&self, reference: &Reference, service: Option<&str>) -> Result<String, ResolveError> {
        let subject_name = |subject: &Subject| match subject {
            Subject::This => service.unwrap_or_default().to_owned(),
            Subject::Service(name) => name.clone(),
        };
        Ok(match reference {
            Reference::Port { subject, port } => self
                .port(&PortKey::new(subject_name(subject), port))?
                .to_string(),
            Reference::Url(subject) => self.url(&subject_name(subject))?,
            Reference::Artifact => {
                let service = service.unwrap_or_default();
                self.facts
                    .artifacts
                    .get(service)
                    .map(|path| path_text(path))
                    .ok_or_else(|| ResolveError::MissingArtifact(service.to_owned()))?
            }
            Reference::Env(name) => self.env_value(name)?,
            Reference::StackName => self.facts.name.clone(),
            Reference::StackId => self.facts.id.clone(),
            Reference::StackDir => path_text(&self.facts.dir),
            Reference::ManifestDir => path_text(&self.facts.manifest_dir),
        })
    }

    fn port(&self, key: &PortKey) -> Result<u16, ResolveError> {
        self.facts
            .ports
            .get(key)
            .copied()
            .ok_or_else(|| ResolveError::MissingPort(key.clone()))
    }
}

fn join_url(base: &str, path: &str) -> String {
    if path.is_empty() {
        return base.to_owned();
    }
    format!(
        "{}/{}",
        base.trim_end_matches('/'),
        path.trim_start_matches('/')
    )
}
