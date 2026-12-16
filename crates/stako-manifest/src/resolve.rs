use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::load::relative_to;
use crate::spec::{
    Condition, ExpectSpec, HealthSpec, HttpSpec, Kind, ManifestSpec, Restart, ServiceSpec, Signal,
    StringOrList, TcpSpec,
};
use crate::template::{self, Reference, Segment, Subject};
use crate::validate::{after_targets, declared_ports};

pub(crate) const DEFAULT_COMPOSE_COMMAND: [&str; 2] = ["docker", "compose"];
pub(crate) const DEFAULT_HEALTH_INTERVAL: Duration = Duration::from_secs(1);
pub(crate) const DEFAULT_HEALTH_TIMEOUT: Duration = Duration::from_secs(60);
pub(crate) const DEFAULT_STOP_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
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

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedStack {
    pub services: BTreeMap<String, ResolvedService>,
    pub client_env: BTreeMap<String, String>,
    pub compose: Option<ResolvedCompose>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedCompose {
    pub project: String,
    pub files: Vec<PathBuf>,
    pub command: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedService {
    pub kind: Kind,
    pub driver: Driver,
    pub env: BTreeMap<String, String>,
    pub url: Option<String>,
    pub ports: BTreeMap<String, u16>,
    pub health: Option<Health>,
    pub after: BTreeMap<String, Condition>,
    pub restart: Restart,
    pub stop: Stop,
    pub artifact: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Driver {
    Run { argv: Vec<String>, cwd: PathBuf },
    Compose { service: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Health {
    pub check: Check,
    #[serde(rename = "interval_ms", with = "millis")]
    pub interval: Duration,
    #[serde(rename = "timeout_ms", with = "millis")]
    pub timeout: Duration,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Check {
    Http {
        url: String,
        method: String,
        headers: BTreeMap<String, String>,
        body: Option<String>,
        expect: Expect,
    },
    Tcp {
        port: u16,
    },
    Cmd {
        argv: Vec<String>,
        cwd: PathBuf,
    },
    Log {
        pattern: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Expect {
    AnySuccess,
    Statuses(Vec<u16>),
}

impl Expect {
    pub fn accepts(&self, status: u16) -> bool {
        match self {
            Expect::AnySuccess => (200..300).contains(&status),
            Expect::Statuses(statuses) => statuses.contains(&status),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stop {
    pub signal: Signal,
    #[serde(rename = "timeout_ms", with = "millis")]
    pub timeout: Duration,
}

mod millis {
    use std::time::Duration;

    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(duration: &Duration, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u64(u64::try_from(duration.as_millis()).unwrap_or(u64::MAX))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Duration, D::Error> {
        u64::deserialize(deserializer).map(Duration::from_millis)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ResolveError {
    #[error("no port number was given for service `{}` port `{}`", .0.service, .0.name)]
    MissingPort(PortKey),
    #[error(
        "service `{0}` uses `{{{{ self.artifact }}}}`, but no pinned artifact was given for it"
    )]
    MissingArtifact(String),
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
) -> Result<ResolvedStack, ResolveError> {
    let resolver = Resolver { spec, facts };
    let compose = spec.compose.as_ref().map(|compose| ResolvedCompose {
        project: format!("stako-{}", facts.id),
        files: match &compose.file {
            StringOrList::String(file) => vec![relative_to(&facts.manifest_dir, file)],
            StringOrList::List(files) => files
                .iter()
                .map(|file| relative_to(&facts.manifest_dir, file))
                .collect(),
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
    for (name, value) in &spec.env {
        shared_env.insert(name.clone(), resolver.render(value, None)?);
    }
    let built_in = built_in_variables(facts, compose.as_ref());

    let mut services = BTreeMap::new();
    for (name, service) in &spec.services {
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
        let files: Vec<String> = compose.files.iter().map(|file| path_text(file)).collect();
        variables.insert("COMPOSE_FILE".to_owned(), files.join(":"));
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
}

impl Resolver<'_> {
    fn service(
        &self,
        name: &str,
        service: &ServiceSpec,
        shared_env: &BTreeMap<String, String>,
        built_in: &BTreeMap<String, String>,
    ) -> Result<ResolvedService, ResolveError> {
        let kind = service.kind.unwrap_or(Kind::Service);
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
                    .and_then(|block| block.cwd.as_ref())
                    .or(service.cwd.as_ref())
                    .map(|cwd| relative_to(&self.facts.manifest_dir, cwd))
                    .unwrap_or_else(|| self.facts.manifest_dir.clone());
                Driver::Run {
                    argv: self.command(run, name)?,
                    cwd,
                }
            }
        };

        let mut env = shared_env.clone();
        let platform_env = block.map(|block| &block.env).into_iter().flatten();
        for (key, value) in service.env.iter().chain(platform_env) {
            env.insert(key.clone(), self.render(value, Some(name))?);
        }
        env.extend(built_in.clone());

        let mut ports = BTreeMap::new();
        for port_name in declared_ports(service).into_keys() {
            let key = PortKey::new(name, &port_name);
            let number = self.port(&key)?;
            ports.insert(port_name, number);
        }

        let url = match &service.url {
            Some(url) => Some(self.render(url, Some(name))?),
            None => None,
        };

        let health = match &service.health {
            Some(health) => Some(self.health(name, health, url.as_deref())?),
            None => None,
        };

        let after = match &service.after {
            Some(crate::spec::AfterSpec::Map(map)) => map.clone(),
            _ => after_targets(service)
                .into_iter()
                .map(|target| {
                    let condition = match self.spec.services.get(&target).and_then(|t| t.kind) {
                        Some(Kind::Task) => Condition::Completed,
                        _ => Condition::Healthy,
                    };
                    (target, condition)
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
            timeout: stop_spec
                .timeout
                .map_or(DEFAULT_STOP_TIMEOUT, |timeout| timeout.0),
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
            artifact: self.facts.artifacts.get(name).cloned(),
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
                HttpSpec::Path(path) => crate::spec::HttpRequestSpec {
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
            for (header, value) in &request.headers {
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
                    Some(ExpectSpec::One(status)) => Expect::Statuses(vec![*status]),
                    Some(ExpectSpec::Many(statuses)) => {
                        Expect::Statuses(statuses.iter().map(|status| status.0).collect())
                    }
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
                cwd: self.facts.manifest_dir.clone(),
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
            interval: health
                .interval
                .map_or(DEFAULT_HEALTH_INTERVAL, |interval| interval.0),
            timeout: health
                .timeout
                .map_or(DEFAULT_HEALTH_TIMEOUT, |timeout| timeout.0),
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

    fn value(&self, reference: &Reference, service: Option<&str>) -> Result<String, ResolveError> {
        let subject_name = |subject: &Subject| match subject {
            Subject::This => service.unwrap_or_default().to_owned(),
            Subject::Service(name) => name.clone(),
        };
        Ok(match reference {
            Reference::Port { subject, port } => self
                .port(&PortKey::new(subject_name(subject), port))?
                .to_string(),
            Reference::Url(subject) => {
                let target = subject_name(subject);
                let url = self
                    .spec
                    .services
                    .get(&target)
                    .and_then(|spec| spec.url.as_deref())
                    .unwrap_or_default();
                self.render(url, Some(&target))?
            }
            Reference::Artifact => {
                let service = service.unwrap_or_default();
                self.facts
                    .artifacts
                    .get(service)
                    .map(|path| path_text(path))
                    .ok_or_else(|| ResolveError::MissingArtifact(service.to_owned()))?
            }
            Reference::Env(name) => {
                let value = self
                    .spec
                    .env
                    .get(name)
                    .map(String::as_str)
                    .unwrap_or_default();
                self.render(value, None)?
            }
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
