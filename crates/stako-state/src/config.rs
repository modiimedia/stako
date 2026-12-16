use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use arri::{Arri, Value};

use crate::error::{Error, Result};

pub const DEFAULT_POOL: PortRange = PortRange::new(20000, 32767).unwrap();

pub const BLOCK_SIZE: u16 = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PortRange {
    start: u16,
    end: u16,
}

impl PortRange {
    pub const fn new(start: u16, end: u16) -> Option<Self> {
        if start >= 1 && start <= end {
            Some(PortRange { start, end })
        } else {
            None
        }
    }

    pub const fn single(port: u16) -> Option<Self> {
        Self::new(port, port)
    }

    pub const fn start(&self) -> u16 {
        self.start
    }

    pub const fn end(&self) -> u16 {
        self.end
    }

    pub fn size(&self) -> u32 {
        u32::from(self.end) - u32::from(self.start) + 1
    }

    pub fn contains(&self, port: u16) -> bool {
        self.start <= port && port <= self.end
    }

    pub fn overlaps(&self, other: &PortRange) -> bool {
        self.start <= other.end && other.start <= self.end
    }

    pub fn intersection(&self, other: &PortRange) -> Option<PortRange> {
        self.overlaps(other).then(|| PortRange {
            start: self.start.max(other.start),
            end: self.end.min(other.end),
        })
    }
}

impl fmt::Display for PortRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.start == self.end {
            write!(f, "{}", self.start)
        } else {
            write!(f, "{}-{}", self.start, self.end)
        }
    }
}

impl FromStr for PortRange {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let parse_port = |part: &str| -> Result<u16, String> {
            let port: u16 = part
                .trim()
                .parse()
                .map_err(|_| format!("{part:?} is not a port number between 1 and 65535"))?;
            if port == 0 {
                return Err("port 0 is not a valid port".to_string());
            }
            Ok(port)
        };
        let (start, end) = match text.split_once('-') {
            Some((start, end)) => (parse_port(start)?, parse_port(end)?),
            None => {
                let port = parse_port(text)?;
                (port, port)
            }
        };
        PortRange::new(start, end).ok_or_else(|| format!("{text:?} ends before it starts"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MachineConfig {
    pub ports: PortsConfig,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortsConfig {
    pub pool: PortRange,
    pub exclude: Vec<PortRange>,
}

impl Default for MachineConfig {
    fn default() -> Self {
        MachineConfig {
            ports: PortsConfig {
                pool: DEFAULT_POOL,
                exclude: Vec::new(),
            },
        }
    }
}

#[derive(Arri)]
#[arri(strict)]
struct RawConfig {
    ports: Option<RawPorts>,
}

#[derive(Arri)]
#[arri(strict)]
struct RawPorts {
    pool: Option<String>,
    exclude: Option<Vec<Value>>,
}

fn toml_to_value(value: toml::Value) -> Value {
    match value {
        toml::Value::String(text) => Value::String(text),
        toml::Value::Integer(number) => Value::Number(number.into()),
        toml::Value::Float(number) => Value::Number(number.into()),
        toml::Value::Boolean(flag) => Value::Bool(flag),
        toml::Value::Datetime(datetime) => Value::String(datetime.to_string()),
        toml::Value::Array(items) => Value::List(items.into_iter().map(toml_to_value).collect()),
        toml::Value::Table(table) => table_to_value(table),
    }
}

fn table_to_value(table: toml::Table) -> Value {
    Value::Object(
        table
            .into_iter()
            .map(|(key, value)| (key, toml_to_value(value)))
            .collect(),
    )
}

fn exclusion_from_value(index: usize, item: &Value) -> Result<PortRange, String> {
    match item {
        Value::Number(number) => number
            .as_i64()
            .and_then(|port| u16::try_from(port).ok())
            .and_then(PortRange::single)
            .ok_or_else(|| {
                format!(
                    "ports.exclude[{index}]: {} is not a port between 1 and 65535",
                    number.as_f64()
                )
            }),
        Value::String(text) => text
            .parse()
            .map_err(|error| format!("ports.exclude[{index}]: {error}")),
        _ => Err(format!(
            "ports.exclude[{index}]: expected a port number or a \"A-B\" range"
        )),
    }
}

impl MachineConfig {
    pub fn default_path() -> Result<PathBuf> {
        if let Some(path) = std::env::var_os("STAKO_CONFIG").filter(|value| !value.is_empty()) {
            return Ok(PathBuf::from(path));
        }
        let home = std::env::var_os("HOME")
            .filter(|value| !value.is_empty())
            .ok_or(Error::HomeNotSet(
                "HOME is not set; set STAKO_CONFIG to the machine config path",
            ))?;
        Ok(PathBuf::from(home).join(".config/stako/config.toml"))
    }

    pub fn load() -> Result<Self> {
        Self::load_from(&Self::default_path()?)
    }

    pub fn load_from(path: &Path) -> Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::parse(&text).map_err(|message| Error::Config {
                path: path.to_path_buf(),
                message,
            }),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(Error::io("reading", path, error)),
        }
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        let table: toml::Table = text
            .parse()
            .map_err(|error: toml::de::Error| error.to_string())?;
        let raw: RawConfig = arri::from_value(table_to_value(table))
            .map_err(|error| format!("invalid machine config: {error}"))?;
        let mut config = MachineConfig::default();
        let Some(ports) = raw.ports else {
            return Ok(config);
        };
        if let Some(pool) = ports.pool {
            let range: PortRange = pool
                .parse()
                .map_err(|error| format!("ports.pool: {error}"))?;
            if range.size() < u32::from(BLOCK_SIZE) {
                return Err(format!(
                    "ports.pool: {range} holds fewer than {BLOCK_SIZE} ports, the size of one block"
                ));
            }
            config.ports.pool = range;
        }
        for (index, item) in ports.exclude.unwrap_or_default().iter().enumerate() {
            config
                .ports
                .exclude
                .push(exclusion_from_value(index, item)?);
        }
        Ok(config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_file_gives_defaults() {
        assert_eq!(MachineConfig::parse("").unwrap(), MachineConfig::default());
        assert_eq!(
            MachineConfig::default().ports.pool.to_string(),
            "20000-32767"
        );
    }

    #[test]
    fn parses_pool_and_exclusions() {
        let config = MachineConfig::parse(
            "[ports]\npool = \"10000-19999\"\nexclude = [24800, \"28000-28010\", \"9000\"]\n",
        )
        .unwrap();
        assert_eq!(config.ports.pool, PortRange::new(10000, 19999).unwrap());
        assert_eq!(
            config.ports.exclude,
            vec![
                PortRange::single(24800).unwrap(),
                PortRange::new(28000, 28010).unwrap(),
                PortRange::single(9000).unwrap(),
            ]
        );
    }

    #[test]
    fn rejects_bad_values() {
        for text in [
            "[ports]\npool = \"30000-20000\"",
            "[ports]\npool = \"20000-20050\"",
            "[ports]\npool = \"0-100\"",
            "[ports]\npool = \"abc\"",
            "[ports]\nexclude = [70000]",
            "[ports]\nexclude = [0]",
            "[ports]\nexclude = [\"5-1\"]",
            "[ports]\nunknown = 1",
            "[ports]\nexclude = [true]",
            "[ports]\npool = 5",
            "[other]\n",
        ] {
            assert!(MachineConfig::parse(text).is_err(), "{text} should fail");
        }
    }

    #[test]
    fn unknown_keys_are_named() {
        let error = MachineConfig::parse("[ports]\npool = \"20000-20999\"\nspare = 1").unwrap_err();
        assert!(error.contains("spare"), "{error}");
    }

    #[test]
    fn missing_file_gives_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let config = MachineConfig::load_from(&dir.path().join("config.toml")).unwrap();
        assert_eq!(config, MachineConfig::default());
    }

    #[test]
    fn invalid_file_names_the_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[ports]\npool = \"x\"").unwrap();
        let error = MachineConfig::load_from(&path).unwrap_err().to_string();
        assert!(error.contains("config.toml"), "{error}");
        assert!(error.contains("ports.pool"), "{error}");
    }

    #[test]
    fn range_overlap() {
        let a = PortRange::new(100, 199).unwrap();
        assert!(a.overlaps(&PortRange::single(199).unwrap()));
        assert!(!a.overlaps(&PortRange::single(200).unwrap()));
        assert_eq!(
            a.intersection(&PortRange::new(150, 300).unwrap()),
            PortRange::new(150, 199)
        );
    }
}
