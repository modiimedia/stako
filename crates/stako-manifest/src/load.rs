use std::fmt::Write as _;
use std::path::{Component, Path, PathBuf};

use serde_saphyr::Options;

use crate::error::{LoadError, Problem};
use crate::lines::{LineIndex, join_key};
use crate::spec::ManifestSpec;
use crate::validate::validate;

pub const MANIFEST_FILE: &str = "stako.yaml";

pub(crate) fn yaml_options() -> Options {
    serde_saphyr::options! { with_snippet: false }
}

pub(crate) fn find(start: &Path) -> Result<PathBuf, LoadError> {
    let start = absolute(start);
    start
        .ancestors()
        .map(|dir| dir.join(MANIFEST_FILE))
        .find(|candidate| candidate.is_file())
        .ok_or(LoadError::NotFound { start })
}

pub(crate) fn absolute(path: &Path) -> PathBuf {
    normalize(&std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf()))
}

pub(crate) fn relative_to(dir: &Path, path: &str) -> PathBuf {
    normalize(&dir.join(path))
}

fn normalize(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => match normalized.components().next_back() {
                Some(Component::Normal(_)) => {
                    normalized.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                _ => normalized.push(".."),
            },
            other => normalized.push(other),
        }
    }
    normalized
}

pub(crate) fn read(path: &Path) -> Result<String, LoadError> {
    std::fs::read_to_string(path).map_err(|source| LoadError::Read {
        path: path.to_path_buf(),
        source,
    })
}

pub(crate) fn parse(source: &str, file: &Path) -> Result<ManifestSpec, LoadError> {
    let invalid = |problems: Vec<Problem>| LoadError::Invalid {
        file: file.to_path_buf(),
        problems,
    };
    let index =
        LineIndex::build(source).map_err(|error| invalid(vec![yaml_problem(&error, "")]))?;

    let mut unknown = Vec::new();
    let mut error_path = String::new();
    let parsed = serde_saphyr::with_deserializer_from_str_with_options(
        source,
        yaml_options(),
        |deserializer| {
            let mut track = serde_path_to_error::Track::new();
            let tracked = serde_path_to_error::Deserializer::new(deserializer, &mut track);
            let result: Result<ManifestSpec, _> =
                serde_ignored::deserialize(tracked, |path| unknown.push(ignored_path(&path)));
            if result.is_err() {
                error_path = tracked_path(&track.path());
            }
            result
        },
    );

    let mut problems: Vec<Problem> = unknown.iter().map(|path| unknown_field(path)).collect();
    let spec = match parsed {
        Ok(spec) => {
            problems.extend(validate(&spec));
            Some(spec)
        }
        Err(error) => {
            problems.push(yaml_problem(&error, &error_path));
            None
        }
    };

    match spec {
        Some(spec) if problems.is_empty() => Ok(spec),
        _ => {
            for problem in &mut problems {
                if problem.line.is_none() {
                    problem.line = index.line_of(&problem.path);
                }
            }
            problems.sort_by_key(|problem| problem.line.unwrap_or(0));
            problems.dedup();
            Err(invalid(problems))
        }
    }
}

fn yaml_problem(error: &serde_saphyr::Error, path: &str) -> Problem {
    let message = error.to_string();
    let location = error.location().filter(|location| location.line() > 0);
    let message = location
        .and_then(|location| {
            message
                .strip_suffix(&format!(
                    " at line {}, column {}",
                    location.line(),
                    location.column()
                ))
                .map(str::to_owned)
        })
        .unwrap_or(message);
    Problem {
        path: path.to_owned(),
        line: location.map(|location| location.line() as usize),
        message,
    }
}

fn tracked_path(path: &serde_path_to_error::Path) -> String {
    let mut text = String::new();
    for segment in path.iter() {
        match segment {
            serde_path_to_error::Segment::Seq { index } => {
                let _ = write!(text, "[{index}]");
            }
            serde_path_to_error::Segment::Map { key } => text = join_key(&text, key),
            serde_path_to_error::Segment::Enum { .. } | serde_path_to_error::Segment::Unknown => {}
        }
    }
    text
}

fn ignored_path(path: &serde_ignored::Path<'_>) -> String {
    match path {
        serde_ignored::Path::Root => String::new(),
        serde_ignored::Path::Seq { parent, index } => format!("{}[{index}]", ignored_path(parent)),
        serde_ignored::Path::Map { parent, key } => join_key(&ignored_path(parent), key),
        serde_ignored::Path::Some { parent }
        | serde_ignored::Path::NewtypeStruct { parent }
        | serde_ignored::Path::NewtypeVariant { parent } => ignored_path(parent),
    }
}

const TOP_LEVEL_FIELDS: &[&str] = &["version", "name", "compose", "services", "env", "profiles"];
const COMPOSE_FIELDS: &[&str] = &["file", "command"];
const SERVICE_FIELDS: &[&str] = &[
    "run", "compose", "kind", "cwd", "build", "artifact", "port", "ports", "url", "env", "after",
    "health", "restart", "stop", "platform",
];
const HEALTH_FIELDS: &[&str] = &["http", "tcp", "cmd", "log", "interval", "timeout"];
const HTTP_FIELDS: &[&str] = &["path", "url", "method", "headers", "body", "expect"];
const STOP_FIELDS: &[&str] = &["signal", "timeout"];
const PLATFORM_NAMES: &[&str] = &["macos", "linux"];

fn unknown_field(path: &str) -> Problem {
    let (parent, field) = match path.rfind('.') {
        Some(cut) => (&path[..cut], &path[cut + 1..]),
        None => ("", path),
    };
    let segments: Vec<&str> = if parent.is_empty() {
        Vec::new()
    } else {
        parent.split('.').collect()
    };
    let expected = match segments.as_slice() {
        [] => Some(TOP_LEVEL_FIELDS),
        ["compose"] => Some(COMPOSE_FIELDS),
        ["services", _] => Some(SERVICE_FIELDS),
        ["services", _, "health"] => Some(HEALTH_FIELDS),
        ["services", _, "health", "http"] => Some(HTTP_FIELDS),
        ["services", _, "stop"] => Some(STOP_FIELDS),
        ["services", _, "platform"] => {
            return Problem::new(
                path,
                format!("unknown platform `{field}`: platforms are `macos` and `linux`"),
            );
        }
        ["services", _, "platform", platform] if PLATFORM_NAMES.contains(platform) => {
            return Problem::new(
                path,
                format!(
                    "unknown field `{field}`: a platform block may only set `run`, `cwd` and `env`"
                ),
            );
        }
        _ => None,
    };
    let message = match expected {
        Some(fields) => format!(
            "unknown field `{field}`, expected one of {}",
            fields
                .iter()
                .map(|known| format!("`{known}`"))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        None => format!("unknown field `{field}`"),
    };
    Problem::new(path, message)
}
