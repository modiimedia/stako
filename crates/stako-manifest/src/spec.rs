use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use schemars::JsonSchema;
use serde::de::value::{MapAccessDeserializer, SeqAccessDeserializer};
use serde::de::{self, Deserializer, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};

/// A stako manifest: every service in a stack, how each one runs, which ports it uses, how to tell it is healthy and what it depends on.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[schemars(title = "stako manifest", deny_unknown_fields)]
pub(crate) struct ManifestSpec {
    /// Schema version. Only `1` exists.
    #[schemars(range(min = 1, max = 1))]
    pub version: u32,
    /// The manifest's identity. Lowercase letters, digits and `-`, starting with a letter, at most 40 characters.
    #[schemars(regex(pattern = r"^[a-z][a-z0-9-]*$"), length(max = 40))]
    pub name: String,
    /// How to run `compose:` services. Needed if any service uses `compose:`.
    #[serde(default)]
    pub compose: Option<ComposeSpec>,
    /// Service name → service. Names follow the same rules as `name`. At least one service.
    pub services: BTreeMap<String, ServiceSpec>,
    /// Variables given to every service and to every command run with `stako exec` or `stako run`. Values may use templates.
    #[serde(default)]
    #[schemars(with = "BTreeMap<String, EnvValue>")]
    pub env: BTreeMap<String, String>,
    /// Profile name → list of service names. `--profile` starts only those services, plus anything they depend on through `after`.
    #[serde(default)]
    pub profiles: BTreeMap<String, Vec<String>>,
}

/// How to run `compose:` services.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct ComposeSpec {
    /// The Compose file, or a list of files, relative to the manifest.
    pub file: StringOrList,
    /// The Compose command, for example `docker compose`, `podman compose` or `nerdctl compose`. Defaults to `docker compose`.
    #[serde(default)]
    pub command: Option<StringOrList>,
}

/// A string, or a list of strings. For commands, a string is split into arguments like a shell command line, with quotes respected but no shell, and a list is used as the argument vector exactly as written.
#[derive(Debug, Clone, PartialEq, Eq, JsonSchema)]
#[serde(untagged)]
pub(crate) enum StringOrList {
    /// A single string.
    String(String),
    /// A list of strings.
    List(Vec<String>),
}

/// A value for an environment variable. Numbers and booleans are used as written.
#[derive(JsonSchema)]
#[serde(untagged)]
#[allow(dead_code)]
pub(crate) enum EnvValue {
    /// A string, which may use templates.
    String(String),
    /// A number, used as written.
    Number(f64),
    /// A boolean, used as written.
    Bool(bool),
}

/// One service in the stack. Every service has exactly one driver: `run` or `compose`.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct ServiceSpec {
    /// Run a host process. A command: a string split like a shell command line without a shell, or a list used as is. May use templates.
    #[serde(default)]
    pub run: Option<StringOrList>,
    /// Run the named service from the Compose file.
    #[serde(default)]
    pub compose: Option<String>,
    /// A `service` keeps running. A `task` runs to completion, for example migrations. Defaults to `service`.
    #[serde(default)]
    pub kind: Option<Kind>,
    /// Working directory for `run`, relative to the manifest. Defaults to the manifest's directory.
    #[serde(default)]
    pub cwd: Option<String>,
    /// Builds this service. Only with `run`. Runs in the manifest's directory. Templates are not allowed.
    #[serde(default)]
    pub build: Option<StringOrList>,
    /// A built file to pin into the stack, relative to the manifest. Requires `build`. Templates are not allowed.
    #[serde(default)]
    pub artifact: Option<String>,
    /// Shorthand for `ports: { main: <port> }`.
    #[serde(default)]
    pub port: Option<PortNumber>,
    /// Port name → the port to use in the default stack.
    #[serde(default)]
    pub ports: Option<BTreeMap<String, PortNumber>>,
    /// This service's address, for others to reference as `{{ <service>.url }}`. May use templates.
    #[serde(default)]
    pub url: Option<String>,
    /// Extra variables for this service, on top of the top-level `env`. Values may use templates.
    #[serde(default)]
    #[schemars(with = "BTreeMap<String, EnvValue>")]
    pub env: BTreeMap<String, String>,
    /// What must be true before this service starts: a map of service → condition, or a list where each service waits for `healthy` and each task for `completed`.
    #[serde(default)]
    pub after: Option<AfterSpec>,
    /// How to tell the service is ready. Not allowed on tasks.
    #[serde(default)]
    pub health: Option<HealthSpec>,
    /// When to restart the service after it exits. Defaults to `on-failure` for services and `never` for tasks.
    #[serde(default)]
    pub restart: Option<Restart>,
    /// How to stop it. Defaults to `{ signal: SIGTERM, timeout: 10s }`.
    #[serde(default)]
    pub stop: Option<StopSpec>,
    /// Overrides for one platform.
    #[serde(default)]
    pub platform: Option<PlatformsSpec>,
}

/// A port number from 1 to 65535.
#[derive(Debug, Clone, Copy, PartialEq, Eq, JsonSchema)]
pub(crate) struct PortNumber(#[schemars(range(min = 1, max = 65535))] pub u16);

/// Whether a service keeps running or runs to completion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// Keeps running.
    Service,
    /// Runs to completion, for example migrations.
    Task,
}

/// When to restart a service after it exits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Restart {
    /// Restart when it exits with a non-zero status.
    OnFailure,
    /// Restart whenever it exits.
    Always,
    /// Never restart.
    Never,
}

/// What must be true of another service before this one starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Condition {
    /// The service's process or container has started.
    Started,
    /// Its health check has passed; for a service with no `health`, the same as `started`.
    Healthy,
    /// The task exited with status 0. Tasks only.
    Completed,
}

/// A signal used to stop a service.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize, JsonSchema)]
pub enum Signal {
    /// Terminate.
    #[serde(rename = "SIGTERM")]
    Term,
    /// Interrupt, like Ctrl-C.
    #[serde(rename = "SIGINT")]
    Int,
    /// Quit.
    #[serde(rename = "SIGQUIT")]
    Quit,
    /// Hang up.
    #[serde(rename = "SIGHUP")]
    Hup,
    /// Kill, which cannot be caught.
    #[serde(rename = "SIGKILL")]
    Kill,
    /// User-defined signal 1.
    #[serde(rename = "SIGUSR1")]
    Usr1,
    /// User-defined signal 2.
    #[serde(rename = "SIGUSR2")]
    Usr2,
}

impl Signal {
    pub fn name(self) -> &'static str {
        match self {
            Signal::Term => "SIGTERM",
            Signal::Int => "SIGINT",
            Signal::Quit => "SIGQUIT",
            Signal::Hup => "SIGHUP",
            Signal::Kill => "SIGKILL",
            Signal::Usr1 => "SIGUSR1",
            Signal::Usr2 => "SIGUSR2",
        }
    }
}

impl fmt::Display for Signal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// What must be true before a service starts.
#[derive(Debug, Clone, JsonSchema)]
#[serde(untagged)]
pub(crate) enum AfterSpec {
    /// Service names. Each service waits for `healthy`, each task for `completed`.
    List(Vec<String>),
    /// Service name → condition.
    Map(BTreeMap<String, Condition>),
}

/// How to tell the service is ready: exactly one of `http`, `tcp`, `cmd` and `log`, plus optional timing.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct HealthSpec {
    /// Passes when an HTTP request gets an expected status. A path, sent as a `GET` relative to `{{ self.url }}`, or a full request.
    #[serde(default)]
    pub http: Option<HttpSpec>,
    /// Passes when a TCP connection to `127.0.0.1:<port>` succeeds. An integer, or a template such as `"{{ self.port }}"`.
    #[serde(default)]
    pub tcp: Option<TcpSpec>,
    /// Passes when the command exits with status 0. It runs in the manifest's directory with the service's environment.
    #[serde(default)]
    pub cmd: Option<StringOrList>,
    /// Passes when a line of the service's output matches this regular expression.
    #[serde(default)]
    pub log: Option<String>,
    /// Time between attempts, such as `500ms`, `1s` or `2m`. Defaults to `1s`.
    #[serde(default)]
    pub interval: Option<DurationSpec>,
    /// Give up and mark the service failed after this long, such as `30s` or `2m`. Defaults to `60s`.
    #[serde(default)]
    pub timeout: Option<DurationSpec>,
}

/// An HTTP check: a path relative to `{{ self.url }}`, or a full request.
#[derive(Debug, Clone, JsonSchema)]
#[serde(untagged)]
pub(crate) enum HttpSpec {
    /// A path, sent as a `GET` relative to `{{ self.url }}`.
    Path(String),
    /// A full request.
    Request(HttpRequestSpec),
}

/// A full HTTP request for a health check.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct HttpRequestSpec {
    /// Path relative to `{{ self.url }}`. Exactly one of `path` and `url`.
    #[serde(default)]
    pub path: Option<String>,
    /// A full URL instead of `path`, for a check on another port or host. Exactly one of `path` and `url`.
    #[serde(default)]
    pub url: Option<String>,
    /// Any HTTP method. Defaults to `GET`.
    #[serde(default)]
    pub method: Option<String>,
    /// Request headers.
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    /// Request body, sent as is.
    #[serde(default)]
    pub body: Option<String>,
    /// A status, or a list of statuses, that counts as healthy. Defaults to any 2xx.
    #[serde(default)]
    pub expect: Option<ExpectSpec>,
}

/// One status or a list of statuses.
#[derive(Debug, Clone, JsonSchema)]
#[serde(untagged)]
pub(crate) enum ExpectSpec {
    /// One status.
    One(#[schemars(range(min = 100, max = 599))] u16),
    /// A list of statuses.
    Many(Vec<StatusCode>),
}

/// An HTTP status code.
#[derive(Debug, Clone, Copy, JsonSchema)]
pub(crate) struct StatusCode(#[schemars(range(min = 100, max = 599))] pub u16);

/// A TCP port: an integer, or a template such as `"{{ self.port }}"`.
#[derive(Debug, Clone, JsonSchema)]
#[serde(untagged)]
pub(crate) enum TcpSpec {
    /// A port number.
    Port(#[schemars(range(min = 1, max = 65535))] u16),
    /// A template that resolves to a port number.
    Template(String),
}

/// How to stop a service. After `timeout`, stako sends `SIGKILL`.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct StopSpec {
    /// The signal sent first. Defaults to `SIGTERM`. Not allowed on `compose:` services.
    #[serde(default)]
    pub signal: Option<Signal>,
    /// How long to wait before `SIGKILL`, such as `10s`. Defaults to `10s`.
    #[serde(default)]
    pub timeout: Option<DurationSpec>,
}

/// Overrides for one platform. The block for the current platform is merged into the service.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct PlatformsSpec {
    /// Overrides used on macOS.
    #[serde(default)]
    pub macos: Option<PlatformBlock>,
    /// Overrides used on Linux.
    #[serde(default)]
    pub linux: Option<PlatformBlock>,
}

/// A platform block may only set `run`, `cwd` and `env`. `env` is merged key by key; `run` and `cwd` replace the base value.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct PlatformBlock {
    /// Replaces the service's `run`.
    #[serde(default)]
    pub run: Option<StringOrList>,
    /// Replaces the service's `cwd`.
    #[serde(default)]
    pub cwd: Option<String>,
    /// Merged into the service's `env` key by key.
    #[serde(default)]
    #[schemars(with = "BTreeMap<String, EnvValue>")]
    pub env: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DurationSpec(pub Duration);

impl JsonSchema for DurationSpec {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "Duration".into()
    }

    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "description": "A duration: a whole number followed by `ms`, `s`, `m` or `h`, such as `500ms`, `30s` or `2m`.",
            "type": "string",
            "pattern": "^[0-9]+(ms|s|m|h)$"
        })
    }
}

pub(crate) fn parse_duration(text: &str) -> Result<Duration, String> {
    let digits_end = text
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(text.len());
    let (digits, unit) = text.split_at(digits_end);
    let invalid = || {
        format!(
            "invalid duration `{text}`: use a whole number followed by ms, s, m or h, such as 500ms, 30s or 2m"
        )
    };
    if digits.is_empty() {
        return Err(invalid());
    }
    let amount: u64 = digits.parse().map_err(|_| invalid())?;
    let millis_per_unit = match unit {
        "ms" => 1,
        "s" => 1_000,
        "m" => 60_000,
        "h" => 3_600_000,
        _ => return Err(invalid()),
    };
    amount
        .checked_mul(millis_per_unit)
        .map(Duration::from_millis)
        .ok_or_else(invalid)
}

impl<'de> Deserialize<'de> for DurationSpec {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        parse_duration(&text)
            .map(DurationSpec)
            .map_err(de::Error::custom)
    }
}

macro_rules! one_of_shapes {
    ($ty:ty, $expecting:literal, $($shape:ident($arg:ident) => $body:expr),+ $(,)?) => {
        impl<'de> Deserialize<'de> for $ty {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                struct ShapeVisitor;

                impl<'de> Visitor<'de> for ShapeVisitor {
                    type Value = $ty;

                    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                        f.write_str($expecting)
                    }

                    $(one_of_shapes!(@visit $ty, $shape, $arg, $body);)+
                }

                deserializer.deserialize_any(ShapeVisitor)
            }
        }
    };
    (@visit $ty:ty, text, $arg:ident, $body:expr) => {
        fn visit_str<E: de::Error>(self, $arg: &str) -> Result<$ty, E> {
            let converted: Result<$ty, String> = $body;
            converted.map_err(E::custom)
        }
    };
    (@visit $ty:ty, int, $arg:ident, $body:expr) => {
        fn visit_u64<E: de::Error>(self, $arg: u64) -> Result<$ty, E> {
            let converted: Result<$ty, String> = $body;
            converted.map_err(E::custom)
        }

        fn visit_i64<E: de::Error>(self, value: i64) -> Result<$ty, E> {
            match u64::try_from(value) {
                Ok(value) => self.visit_u64(value),
                Err(_) => Err(E::invalid_value(de::Unexpected::Signed(value), &self)),
            }
        }
    };
    (@visit $ty:ty, seq, $arg:ident, $body:expr) => {
        fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<$ty, A::Error> {
            let $arg = SeqAccessDeserializer::new(seq);
            $body
        }
    };
    (@visit $ty:ty, map, $arg:ident, $body:expr) => {
        fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<$ty, A::Error> {
            let $arg = MapAccessDeserializer::new(map);
            $body
        }
    };
}

one_of_shapes!(StringOrList, "a string or a list of strings",
    text(value) => Ok(StringOrList::String(value.to_owned())),
    int(value) => Ok(StringOrList::String(value.to_string())),
    seq(items) => Vec::<String>::deserialize(items).map(StringOrList::List),
);

one_of_shapes!(AfterSpec, "a list of service names, or a map of service name to condition",
    seq(items) => Vec::<String>::deserialize(items).map(AfterSpec::List),
    map(entries) => BTreeMap::<String, Condition>::deserialize(entries).map(AfterSpec::Map),
);

one_of_shapes!(HttpSpec, "a path, or a request with `path` or `url`",
    text(value) => Ok(HttpSpec::Path(value.to_owned())),
    map(entries) => HttpRequestSpec::deserialize(entries).map(HttpSpec::Request),
);

one_of_shapes!(ExpectSpec, "an HTTP status, or a list of statuses",
    int(value) => status_code(value).map(ExpectSpec::One),
    seq(items) => Vec::<StatusCode>::deserialize(items).map(ExpectSpec::Many),
);

one_of_shapes!(PortNumber, "a port number from 1 to 65535",
    int(value) => port_number(value).map(PortNumber),
);

one_of_shapes!(TcpSpec, "a port number, or a template such as \"{{ self.port }}\"",
    text(value) => Ok(TcpSpec::Template(value.to_owned())),
    int(value) => port_number(value).map(TcpSpec::Port),
);

fn port_number(value: u64) -> Result<u16, String> {
    u16::try_from(value)
        .ok()
        .filter(|port| *port > 0)
        .ok_or_else(|| format!("invalid port {value}: use a number from 1 to 65535"))
}

fn status_code(value: u64) -> Result<u16, String> {
    u16::try_from(value)
        .ok()
        .filter(|status| (100..=599).contains(status))
        .ok_or_else(|| format!("invalid HTTP status {value}: use a number from 100 to 599"))
}

impl<'de> Deserialize<'de> for StatusCode {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = u64::deserialize(deserializer)?;
        status_code(value)
            .map(StatusCode)
            .map_err(de::Error::custom)
    }
}
