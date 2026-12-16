use std::path::{Component, Path, PathBuf};

use arri::{Decode, PathSegment};

use crate::decoder::YamlDecoder;
use crate::error::{LoadError, Problem, line_number};
use crate::spec::ManifestSpec;
use crate::unknown::unknown_fields;
use crate::validate::validate;
use crate::yaml::{self, LineIndex};

pub const MANIFEST_FILE: &str = "stako.yaml";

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
    let root = yaml::parse(source).map_err(invalid)?;
    let mut problems = unknown_fields(&root);
    let spec = match ManifestSpec::decode(&mut YamlDecoder::new(&root)) {
        Ok(spec) => {
            problems.extend(validate(&spec, file.parent().unwrap_or(Path::new("/"))));
            Some(spec)
        }
        Err(error) => {
            let path: Vec<PathSegment> = error.path().cloned().collect();
            problems.push(Problem::at(&path, None, error.message()));
            None
        }
    };
    match spec {
        Some(spec) if problems.is_empty() => Ok(spec),
        _ => {
            let index = LineIndex::new(&root);
            for problem in &mut problems {
                if problem.line.is_none() {
                    problem.line = index.line_of(&problem.path).map(line_number);
                }
            }
            problems.sort_by_key(|problem| problem.line.unwrap_or(0));
            problems.dedup();
            Err(invalid(problems))
        }
    }
}
