use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use arri::{
    Arri, Decode, DecodeError, Decoder, Encode, EncodeError, Encoder, SchemaContext, Type, TypeDef,
    Value,
};

use crate::decoder::parse_integer;

/// A stako manifest: every service in a stack, how each one runs, which ports it uses, how to tell it is healthy and what it depends on.
#[derive(Debug, Clone, Arri)]
#[arri(id = "Manifest")]
pub(crate) struct ManifestSpec {
    /// Schema version. Only `1` exists.
    pub version: u32,
    /// The manifest's identity. Lowercase letters, digits and `-`, starting with a letter, at most 40 characters.
    pub name: String,
    /// How to run `compose:` services. Needed if any service uses `compose:`.
    pub compose: Option<ComposeSpec>,
    /// Service name → service. Names follow the same rules as `name`. At least one service.
    pub services: BTreeMap<String, ServiceSpec>,
    /// Variables given to every service and to every command run with `stako exec` or `stako run`. Values may use templates.
    pub env: Option<BTreeMap<String, String>>,
    /// Profile name → list of service names. `--profile` starts only those services, plus anything they depend on through `after`.
    pub profiles: Option<BTreeMap<String, Vec<String>>>,
}

/// How to run `compose:` services.
#[derive(Debug, Clone, Arri)]
#[arri(id = "Compose")]
pub(crate) struct ComposeSpec {
    /// The Compose file, or a list of files, relative to the manifest.
    pub file: StringOrList,
    /// The Compose command, for example `docker compose`, `podman compose` or `nerdctl compose`. Defaults to `docker compose`.
    pub command: Option<StringOrList>,
}

/// One service in the stack. Every service has exactly one driver: `run` or `compose`.
#[derive(Debug, Clone, Default, Arri)]
#[arri(id = "Service")]
pub(crate) struct ServiceSpec {
    /// Run a host process. A command: a string split like a shell command line without a shell, or a list used as is. May use templates.
    pub run: Option<StringOrList>,
    /// Run the named service from the Compose file.
    pub compose: Option<String>,
    /// A `service` keeps running. A `task` runs to completion, for example migrations. Defaults to `service`.
    pub kind: Option<Kind>,
    /// Working directory for `run`, relative to the manifest. Defaults to the manifest's directory.
    pub cwd: Option<String>,
    /// Builds this service. Only with `run`. Runs in the manifest's directory. Templates are not allowed.
    pub build: Option<StringOrList>,
    /// A built file to pin into the stack, relative to the manifest. Requires `build`. Templates are not allowed.
    pub artifact: Option<String>,
    /// Shorthand for `ports: { main: <port> }`.
    pub port: Option<PortNumber>,
    /// Port name → the port to use in the default stack.
    pub ports: Option<BTreeMap<String, PortNumber>>,
    /// This service's address, for others to reference as `{{ <service>.url }}`. May use templates.
    pub url: Option<String>,
    /// Extra variables for this service, on top of the top-level `env`. Values may use templates.
    pub env: Option<BTreeMap<String, String>>,
    /// What must be true before this service starts: a map of service → condition, or a list where each service waits for `healthy` and each task for `completed`.
    pub after: Option<AfterSpec>,
    /// How to tell the service is ready. Not allowed on tasks.
    pub health: Option<HealthSpec>,
    /// When to restart the service after it exits. Defaults to `on-failure` for services and `never` for tasks.
    pub restart: Option<Restart>,
    /// How to stop it. Defaults to `{ signal: SIGTERM, timeout: 10s }`.
    pub stop: Option<StopSpec>,
    /// Overrides for one platform.
    pub platform: Option<PlatformsSpec>,
}

/// Whether a service keeps running or runs to completion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Arri)]
#[arri(rename_all = "lowercase")]
pub enum Kind {
    /// Keeps running.
    Service,
    /// Runs to completion, for example migrations.
    Task,
}

/// When to restart a service after it exits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Arri)]
#[arri(rename_all = "kebab-case")]
pub enum Restart {
    /// Restart when it exits with a non-zero status.
    OnFailure,
    /// Restart whenever it exits.
    Always,
    /// Never restart.
    Never,
}

/// What must be true of another service before this one starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Arri)]
#[arri(rename_all = "lowercase")]
pub enum Condition {
    /// The service's process or container has started.
    Started,
    /// Its health check has passed; for a service with no `health`, the same as `started`.
    Healthy,
    /// The task exited with status 0. Tasks only.
    Completed,
}

impl Condition {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Condition::Started => "started",
            Condition::Healthy => "healthy",
            Condition::Completed => "completed",
        }
    }
}

/// A signal used to stop a service.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Arri)]
pub enum Signal {
    /// Terminate.
    #[arri(rename = "SIGTERM")]
    Term,
    /// Interrupt, like Ctrl-C.
    #[arri(rename = "SIGINT")]
    Int,
    /// Quit.
    #[arri(rename = "SIGQUIT")]
    Quit,
    /// Hang up.
    #[arri(rename = "SIGHUP")]
    Hup,
    /// Kill, which cannot be caught.
    #[arri(rename = "SIGKILL")]
    Kill,
    /// User-defined signal 1.
    #[arri(rename = "SIGUSR1")]
    Usr1,
    /// User-defined signal 2.
    #[arri(rename = "SIGUSR2")]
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

/// How to tell the service is ready: exactly one of `http`, `tcp`, `cmd` and `log`, plus optional timing.
#[derive(Debug, Clone, Default, Arri)]
#[arri(id = "Health")]
pub(crate) struct HealthSpec {
    /// Passes when an HTTP request gets an expected status. A path, sent as a `GET` relative to `{{ self.url }}`, or a full request.
    pub http: Option<HttpSpec>,
    /// Passes when a TCP connection to `127.0.0.1:<port>` succeeds. An integer, or a template such as `"{{ self.port }}"`.
    pub tcp: Option<TcpSpec>,
    /// Passes when the command exits with status 0. It runs in the manifest's directory with the service's environment.
    pub cmd: Option<StringOrList>,
    /// Passes when a line of the service's output matches this regular expression.
    pub log: Option<String>,
    /// Time between attempts, such as `500ms`, `1s` or `2m`. Defaults to `1s`.
    pub interval: Option<DurationSpec>,
    /// Give up and mark the service failed after this long, such as `30s` or `2m`. Defaults to `60s`.
    pub timeout: Option<DurationSpec>,
}

/// A full HTTP request for a health check.
#[derive(Debug, Clone, Default, Arri)]
#[arri(id = "HttpRequest")]
pub(crate) struct HttpRequestSpec {
    /// Path relative to `{{ self.url }}`. Exactly one of `path` and `url`.
    pub path: Option<String>,
    /// A full URL instead of `path`, for a check on another port or host. Exactly one of `path` and `url`.
    pub url: Option<String>,
    /// Any HTTP method. Defaults to `GET`.
    pub method: Option<String>,
    /// Request headers.
    pub headers: Option<BTreeMap<String, String>>,
    /// Request body, sent as is.
    pub body: Option<String>,
    /// A status, or a list of statuses, that counts as healthy. Defaults to any 2xx.
    pub expect: Option<ExpectSpec>,
}

/// How to stop a service. After `timeout`, stako sends `SIGKILL`.
#[derive(Debug, Clone, Default, Arri)]
#[arri(id = "Stop")]
pub(crate) struct StopSpec {
    /// The signal sent first. Defaults to `SIGTERM`. Not allowed on `compose:` services.
    pub signal: Option<Signal>,
    /// How long to wait before `SIGKILL`, such as `10s`. Defaults to `10s`.
    pub timeout: Option<DurationSpec>,
}

/// Overrides for one platform. The block for the current platform is merged into the service.
#[derive(Debug, Clone, Default, Arri)]
#[arri(id = "Platforms")]
pub(crate) struct PlatformsSpec {
    /// Overrides used on macOS.
    pub macos: Option<PlatformBlock>,
    /// Overrides used on Linux.
    pub linux: Option<PlatformBlock>,
}

/// A platform block may only set `run`, `cwd` and `env`. `env` is merged key by key; `run` and `cwd` replace the base value.
#[derive(Debug, Clone, Default, Arri)]
pub(crate) struct PlatformBlock {
    /// Replaces the service's `run`.
    pub run: Option<StringOrList>,
    /// Replaces the service's `cwd`.
    pub cwd: Option<String>,
    /// Merged into the service's `env` key by key.
    pub env: Option<BTreeMap<String, String>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StringOrList {
    String(String),
    List(Vec<String>),
}

#[derive(Debug, Clone)]
pub(crate) enum AfterSpec {
    List(Vec<String>),
    Map(BTreeMap<String, Condition>),
}

#[derive(Debug, Clone)]
pub(crate) enum HttpSpec {
    Path(String),
    Request(HttpRequestSpec),
}

#[derive(Debug, Clone)]
pub(crate) enum ExpectSpec {
    One(u16),
    Many(Vec<u16>),
}

#[derive(Debug, Clone)]
pub(crate) enum TcpSpec {
    Port(u16),
    Template(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PortNumber(pub u16);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DurationSpec(pub Duration);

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

fn describe(value: &Value) -> &'static str {
    match value {
        Value::Null => "an empty value",
        Value::List(_) => "a list",
        Value::Object(_) => "a map",
        _ => "a single value",
    }
}

fn expect_text(value: Value, expected: &str) -> Result<String, DecodeError> {
    match value {
        Value::String(text) => Ok(text),
        other => Err(DecodeError::invalid_type(expected, describe(&other))),
    }
}

fn expect_texts(items: Vec<Value>, expected: &str) -> Result<Vec<String>, DecodeError> {
    items
        .into_iter()
        .enumerate()
        .map(|(position, item)| {
            expect_text(item, expected).map_err(|error| error.in_index(position))
        })
        .collect()
}

fn integer_in(
    text: &str,
    expected: &str,
    range: std::ops::RangeInclusive<u16>,
) -> Result<u16, DecodeError> {
    parse_integer(text)
        .and_then(|value| u16::try_from(value).ok())
        .filter(|value| range.contains(value))
        .ok_or_else(|| {
            DecodeError::invalid_value(format!("expected {expected} but found `{text}`"))
        })
}

const PORT: &str = "a port number from 1 to 65535";
const STATUS: &str = "an HTTP status from 100 to 599";

fn status_code(value: Value) -> Result<u16, DecodeError> {
    integer_in(&expect_text(value, STATUS)?, STATUS, 100..=599)
}

macro_rules! described_type {
    ($ty:ty, $name:literal, $description:literal) => {
        impl Type for $ty {
            fn generic_name() -> Cow<'static, str> {
                Cow::Borrowed($name)
            }

            fn type_def(_: &mut SchemaContext) -> TypeDef {
                TypeDef::empty().with_description($description)
            }
        }
    };
}

described_type!(
    StringOrList,
    "StringOrList",
    "A string, or a list of strings. For commands, a string is split into arguments like a shell command line, with quotes respected but no shell, and a list is used as the argument vector exactly as written."
);
described_type!(
    AfterSpec,
    "After",
    "A list of service names, where each service waits for `healthy` and each task for `completed`, or a map of service name → `started`, `healthy` or `completed`."
);
described_type!(
    HttpSpec,
    "HttpCheck",
    "A path, sent as a `GET` relative to `{{ self.url }}`, or a full request with `path` or `url`, `method`, `headers`, `body` and `expect`."
);
described_type!(
    ExpectSpec,
    "Expect",
    "An HTTP status from 100 to 599, or a list of statuses."
);
described_type!(
    TcpSpec,
    "TcpCheck",
    "A port number, or a template such as `\"{{ self.port }}\"` that resolves to one."
);
described_type!(PortNumber, "Port", "A port number from 1 to 65535.");
described_type!(
    DurationSpec,
    "Duration",
    "A whole number followed by `ms`, `s`, `m` or `h`, such as `500ms`, `30s` or `2m`."
);

impl Decode for StringOrList {
    fn decode<D: Decoder + ?Sized>(d: &mut D) -> Result<Self, DecodeError> {
        match d.decode_any()? {
            Value::String(text) => Ok(StringOrList::String(text)),
            Value::List(items) => expect_texts(items, "text").map(StringOrList::List),
            other => Err(DecodeError::invalid_type(
                "text or a list of text",
                describe(&other),
            )),
        }
    }
}

impl Encode for StringOrList {
    fn encode<E: Encoder + ?Sized>(&self, e: &mut E) -> Result<(), EncodeError> {
        match self {
            StringOrList::String(text) => text.encode(e),
            StringOrList::List(items) => items.encode(e),
        }
    }
}

impl Decode for AfterSpec {
    fn decode<D: Decoder + ?Sized>(d: &mut D) -> Result<Self, DecodeError> {
        match d.decode_any()? {
            Value::List(items) => expect_texts(items, "a service name").map(AfterSpec::List),
            map @ Value::Object(_) => arri::from_value(map).map(AfterSpec::Map),
            other => Err(DecodeError::invalid_type(
                "a list of service names, or a map of service name to condition",
                describe(&other),
            )),
        }
    }
}

impl Encode for AfterSpec {
    fn encode<E: Encoder + ?Sized>(&self, e: &mut E) -> Result<(), EncodeError> {
        match self {
            AfterSpec::List(names) => names.encode(e),
            AfterSpec::Map(map) => map.encode(e),
        }
    }
}

impl Decode for HttpSpec {
    fn decode<D: Decoder + ?Sized>(d: &mut D) -> Result<Self, DecodeError> {
        match d.decode_any()? {
            Value::String(path) => Ok(HttpSpec::Path(path)),
            request @ Value::Object(_) => arri::from_value(request).map(HttpSpec::Request),
            other => Err(DecodeError::invalid_type(
                "a path, or a request with `path` or `url`",
                describe(&other),
            )),
        }
    }
}

impl Encode for HttpSpec {
    fn encode<E: Encoder + ?Sized>(&self, e: &mut E) -> Result<(), EncodeError> {
        match self {
            HttpSpec::Path(path) => path.encode(e),
            HttpSpec::Request(request) => request.encode(e),
        }
    }
}

impl Decode for ExpectSpec {
    fn decode<D: Decoder + ?Sized>(d: &mut D) -> Result<Self, DecodeError> {
        match d.decode_any()? {
            Value::List(items) => items
                .into_iter()
                .enumerate()
                .map(|(position, item)| status_code(item).map_err(|error| error.in_index(position)))
                .collect::<Result<_, _>>()
                .map(ExpectSpec::Many),
            other => status_code(other).map(ExpectSpec::One),
        }
    }
}

impl Encode for ExpectSpec {
    fn encode<E: Encoder + ?Sized>(&self, e: &mut E) -> Result<(), EncodeError> {
        match self {
            ExpectSpec::One(status) => status.encode(e),
            ExpectSpec::Many(statuses) => statuses.encode(e),
        }
    }
}

impl Decode for TcpSpec {
    fn decode<D: Decoder + ?Sized>(d: &mut D) -> Result<Self, DecodeError> {
        let text = expect_text(d.decode_any()?, "a port number or a template")?;
        if parse_integer(&text).is_some() {
            integer_in(&text, PORT, 1..=65535).map(TcpSpec::Port)
        } else {
            Ok(TcpSpec::Template(text))
        }
    }
}

impl Encode for TcpSpec {
    fn encode<E: Encoder + ?Sized>(&self, e: &mut E) -> Result<(), EncodeError> {
        match self {
            TcpSpec::Port(port) => port.encode(e),
            TcpSpec::Template(text) => text.encode(e),
        }
    }
}

impl Decode for PortNumber {
    fn decode<D: Decoder + ?Sized>(d: &mut D) -> Result<Self, DecodeError> {
        let text = expect_text(d.decode_any()?, PORT)?;
        integer_in(&text, PORT, 1..=65535).map(PortNumber)
    }
}

impl Encode for PortNumber {
    fn encode<E: Encoder + ?Sized>(&self, e: &mut E) -> Result<(), EncodeError> {
        self.0.encode(e)
    }
}

impl Decode for DurationSpec {
    fn decode<D: Decoder + ?Sized>(d: &mut D) -> Result<Self, DecodeError> {
        let text = expect_text(d.decode_any()?, "a duration such as `500ms`, `30s` or `2m`")?;
        parse_duration(&text)
            .map(DurationSpec)
            .map_err(DecodeError::invalid_value)
    }
}

impl Encode for DurationSpec {
    fn encode<E: Encoder + ?Sized>(&self, e: &mut E) -> Result<(), EncodeError> {
        format!("{}ms", self.0.as_millis()).encode(e)
    }
}

static NO_VARIABLES: BTreeMap<String, String> = BTreeMap::new();
static NO_PROFILES: BTreeMap<String, Vec<String>> = BTreeMap::new();

impl ManifestSpec {
    pub(crate) fn env(&self) -> &BTreeMap<String, String> {
        self.env.as_ref().unwrap_or(&NO_VARIABLES)
    }

    pub(crate) fn profiles(&self) -> &BTreeMap<String, Vec<String>> {
        self.profiles.as_ref().unwrap_or(&NO_PROFILES)
    }
}

impl ServiceSpec {
    pub(crate) fn env(&self) -> &BTreeMap<String, String> {
        self.env.as_ref().unwrap_or(&NO_VARIABLES)
    }

    pub(crate) fn kind(&self) -> Kind {
        self.kind.unwrap_or(Kind::Service)
    }
}

impl PlatformBlock {
    pub(crate) fn env(&self) -> &BTreeMap<String, String> {
        self.env.as_ref().unwrap_or(&NO_VARIABLES)
    }
}

impl HttpRequestSpec {
    pub(crate) fn headers(&self) -> &BTreeMap<String, String> {
        self.headers.as_ref().unwrap_or(&NO_VARIABLES)
    }
}
