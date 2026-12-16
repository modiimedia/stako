use std::fs;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;

use arri::{Arri, Value};
use stako_manifest::ResolvedStack;
use stako_state::Paths;

use crate::error::{Error, Result};

pub const STACK_FILE: &str = "resolved.json";
pub const STACK_FILE_VERSION: u32 = 1;

/// What a stack's supervisor runs. `stako up` writes it to `<stack dir>/resolved.json` before it starts the supervisor.
#[derive(Debug, Clone, PartialEq, Eq, Arri)]
#[arri(strict)]
pub struct StackFile {
    /// The file's format version.
    pub version: u32,
    /// The stack's id.
    pub id: String,
    /// The stack's name.
    pub name: String,
    /// The resolved stack. Its services are the ones the supervisor can run.
    pub stack: ResolvedStack,
    /// The services to start when the supervisor starts. Anything they wait on is started too.
    pub start: Vec<String>,
}

impl StackFile {
    pub fn new(
        id: impl Into<String>,
        name: impl Into<String>,
        stack: ResolvedStack,
        start: impl IntoIterator<Item = String>,
    ) -> StackFile {
        StackFile {
            version: STACK_FILE_VERSION,
            id: id.into(),
            name: name.into(),
            stack,
            start: start.into_iter().collect(),
        }
    }

    pub fn path(paths: &Paths, id: &str) -> Result<PathBuf> {
        Ok(paths.stack_dir(id)?.join(STACK_FILE))
    }

    pub fn write(&self, paths: &Paths) -> Result<PathBuf> {
        let path = Self::path(paths, &self.id)?;
        let mut bytes = arri::json::to_vec(self).map_err(|error| Error::StackFile {
            path: path.clone(),
            message: error.to_string(),
        })?;
        bytes.push(b'\n');
        let temporary = path.with_extension("json.tmp");
        let written = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&temporary)
            .map_err(|error| Error::io("creating", &temporary, error))
            .and_then(|mut file| {
                file.write_all(&bytes)
                    .and_then(|()| file.sync_all())
                    .map_err(|error| Error::io("writing", &temporary, error))
            })
            .and_then(|()| {
                fs::rename(&temporary, &path)
                    .map_err(|error| Error::io("renaming", &temporary, error))
            });
        if written.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        written.map(|()| path)
    }

    pub fn read(paths: &Paths, id: &str) -> Result<StackFile> {
        let path = Self::path(paths, id)?;
        let bytes = fs::read(&path).map_err(|error| Error::io("reading", &path, error))?;
        let invalid = |message: String| Error::StackFile {
            path: path.clone(),
            message,
        };
        let value: Value =
            arri::json::from_slice(&bytes).map_err(|error| invalid(error.to_string()))?;
        let version = value
            .get("version")
            .and_then(Value::as_number)
            .and_then(|number| number.as_u64())
            .ok_or_else(|| invalid("missing or invalid \"version\"".to_owned()))?;
        if version != u64::from(STACK_FILE_VERSION) {
            return Err(Error::UnsupportedStackFile { path, version });
        }
        let file: StackFile =
            arri::from_value(value).map_err(|error| invalid(error.to_string()))?;
        if file.id != id {
            return Err(invalid(format!("it is for stack {}, not {id}", file.id)));
        }
        if let Some(service) = file
            .start
            .iter()
            .find(|service| !file.stack.services.contains_key(*service))
        {
            return Err(Error::UnknownStartService {
                service: service.clone(),
            });
        }
        Ok(file)
    }
}
