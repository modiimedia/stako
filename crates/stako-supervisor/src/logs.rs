use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use stako_state::Paths;

pub const LOG_DIR: &str = "logs";
pub const SUPERVISOR_LOG: &str = "supervisor.log";
pub const DEFAULT_LOG_MAX_BYTES: u64 = 10 * 1024 * 1024;
pub const DEFAULT_LOG_FILES: u32 = 3;
pub const SUPERVISOR_LINE_PREFIX: &str = "[stako] ";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogLimits {
    pub max_bytes: u64,
    pub files: u32,
}

impl Default for LogLimits {
    fn default() -> Self {
        LogLimits {
            max_bytes: DEFAULT_LOG_MAX_BYTES,
            files: DEFAULT_LOG_FILES,
        }
    }
}

pub fn logs_dir(paths: &Paths, id: &str) -> stako_state::Result<PathBuf> {
    Ok(paths.stack_dir(id)?.join(LOG_DIR))
}

pub fn log_path(paths: &Paths, id: &str, service: &str) -> stako_state::Result<PathBuf> {
    Ok(logs_dir(paths, id)?.join(format!("{service}.log")))
}

pub fn supervisor_log_path(paths: &Paths, id: &str) -> stako_state::Result<PathBuf> {
    Ok(paths.stack_dir(id)?.join(SUPERVISOR_LOG))
}

pub fn log_files(paths: &Paths, id: &str, service: &str) -> stako_state::Result<Vec<PathBuf>> {
    let current = log_path(paths, id, service)?;
    let prefix = format!("{service}.log.");
    let mut rotated: Vec<(u32, PathBuf)> = match fs::read_dir(logs_dir(paths, id)?) {
        Ok(entries) => entries
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name();
                let number = name.to_str()?.strip_prefix(&prefix)?.parse().ok()?;
                Some((number, entry.path()))
            })
            .collect(),
        Err(_) => Vec::new(),
    };
    rotated.sort_by_key(|(number, _)| std::cmp::Reverse(*number));
    let mut files: Vec<PathBuf> = rotated.into_iter().map(|(_, path)| path).collect();
    if current.exists() {
        files.push(current);
    }
    Ok(files)
}

pub fn timestamp(time: SystemTime) -> String {
    humantime::format_rfc3339_millis(time).to_string()
}

pub fn now() -> String {
    timestamp(SystemTime::now())
}

fn rotated(current: &Path, n: u32) -> PathBuf {
    let mut name = current.as_os_str().to_owned();
    name.push(format!(".{n}"));
    PathBuf::from(name)
}

#[derive(Debug)]
pub(crate) struct LogFile {
    path: PathBuf,
    file: File,
    size: u64,
    limits: LogLimits,
}

fn open_append(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)
}

impl LogFile {
    pub(crate) fn open(path: PathBuf, limits: LogLimits) -> io::Result<LogFile> {
        let file = open_append(&path)?;
        let size = file.metadata()?.len();
        Ok(LogFile {
            path,
            file,
            size,
            limits,
        })
    }

    pub(crate) fn write_line(&mut self, time: &str, line: &str) -> io::Result<()> {
        let entry = format!("{time} {line}\n");
        if self.size > 0 && self.size + entry.len() as u64 > self.limits.max_bytes {
            self.rotate()?;
        }
        self.file.write_all(entry.as_bytes())?;
        self.size += entry.len() as u64;
        Ok(())
    }

    fn rotate(&mut self) -> io::Result<()> {
        let kept = self.limits.files.max(1);
        if kept == 1 {
            self.file.set_len(0)?;
            self.size = 0;
            return Ok(());
        }
        for n in (1..kept - 1).rev() {
            let from = rotated(&self.path, n);
            if from.exists() {
                fs::rename(&from, rotated(&self.path, n + 1))?;
            }
        }
        fs::rename(&self.path, rotated(&self.path, 1))?;
        self.file = open_append(&self.path)?;
        self.size = 0;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotation_keeps_the_configured_number_of_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("api.log");
        let mut log = LogFile::open(
            path.clone(),
            LogLimits {
                max_bytes: 100,
                files: 3,
            },
        )
        .unwrap();
        for n in 0..40 {
            log.write_line("2026-12-16T00:00:00.000Z", &format!("line {n:03}"))
                .unwrap();
        }
        assert!(path.exists());
        assert!(rotated(&path, 1).exists());
        assert!(rotated(&path, 2).exists());
        assert!(!rotated(&path, 3).exists());
        let newest = fs::read_to_string(&path).unwrap();
        assert!(newest.ends_with("line 039\n"));
        assert!(fs::metadata(&path).unwrap().len() <= 100);
        let older = fs::read_to_string(rotated(&path, 1)).unwrap();
        let oldest = fs::read_to_string(rotated(&path, 2)).unwrap();
        assert!(oldest < older && older < newest);
    }

    #[test]
    fn timestamps_are_fixed_width_utc() {
        let text = timestamp(SystemTime::UNIX_EPOCH);
        assert_eq!(text, "1970-01-01T00:00:00.000Z");
    }
}
