use std::fmt;
use std::io;
use std::path::PathBuf;

use arri::{Arri, PathSegment};

use crate::yaml::display_path;

/// One problem found in a manifest.
#[derive(Debug, Clone, PartialEq, Eq, Arri)]
pub struct Problem {
    /// The field the problem is in, such as `services.api.after[0]`. Empty for the whole file.
    pub path: String,
    /// The 1-based line the field is on, when it is known.
    pub line: Option<u32>,
    /// What is wrong, and how to fix it.
    pub message: String,
}

impl Problem {
    pub(crate) fn new(path: impl Into<String>, message: impl Into<String>) -> Problem {
        Problem {
            path: path.into(),
            line: None,
            message: message.into(),
        }
    }

    pub(crate) fn at(
        path: &[PathSegment],
        line: Option<usize>,
        message: impl Into<String>,
    ) -> Problem {
        Problem {
            path: display_path(path),
            line: line.map(line_number),
            message: message.into(),
        }
    }

    pub(crate) fn at_line(line: usize, message: impl Into<String>) -> Problem {
        Problem::at(&[], Some(line), message)
    }
}

pub(crate) fn line_number(line: usize) -> u32 {
    u32::try_from(line).unwrap_or(u32::MAX)
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.path.is_empty() {
            f.write_str(&self.message)
        } else {
            write!(f, "{}: {}", self.path, self.message)
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum LoadError {
    #[error("no stako.yaml found in {} or any parent directory", start.display())]
    NotFound { start: PathBuf },
    #[error("could not read {}: {source}", path.display())]
    Read {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("{}", InvalidDisplay { file, problems })]
    Invalid {
        file: PathBuf,
        problems: Vec<Problem>,
    },
}

struct InvalidDisplay<'a> {
    file: &'a PathBuf,
    problems: &'a [Problem],
}

impl fmt::Display for InvalidDisplay<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let count = self.problems.len();
        let noun = if count == 1 { "problem" } else { "problems" };
        write!(f, "{} has {count} {noun}:", self.file.display())?;
        for problem in self.problems {
            write!(f, "\n  {}", self.file.display())?;
            if let Some(line) = problem.line {
                write!(f, ":{line}")?;
            }
            write!(f, ": {problem}")?;
        }
        Ok(())
    }
}
