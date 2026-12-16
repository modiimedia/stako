use std::io;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::fsutil;
use crate::paths::Paths;

pub const PROCESSES_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessRecord {
    pub service: String,
    pub pgid: i32,
    pub leader_pid: i32,
    pub leader_start_time: u64,
    pub boot_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignalOutcome {
    Sent,
    Stale,
}

impl ProcessRecord {
    pub fn capture(service: impl Into<String>, pgid: i32, leader_pid: i32) -> io::Result<Self> {
        Ok(ProcessRecord {
            service: service.into(),
            pgid,
            leader_pid,
            leader_start_time: process_start_time(leader_pid)?,
            boot_id: boot_id()?,
        })
    }

    pub fn is_same_live_process(&self) -> bool {
        let Ok(current_boot) = boot_id() else {
            return false;
        };
        if current_boot != self.boot_id {
            return false;
        }
        matches!(process_start_time(self.leader_pid), Ok(start) if start == self.leader_start_time)
    }

    pub fn signal_group(&self, signal: libc::c_int) -> io::Result<SignalOutcome> {
        if self.pgid <= 1 || !self.is_same_live_process() {
            return Ok(SignalOutcome::Stale);
        }
        if unsafe { libc::killpg(self.pgid, signal) } == 0 {
            return Ok(SignalOutcome::Sent);
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ESRCH) {
            Ok(SignalOutcome::Stale)
        } else {
            Err(error)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessRecords {
    pub version: u32,
    pub processes: Vec<ProcessRecord>,
}

impl Default for ProcessRecords {
    fn default() -> Self {
        ProcessRecords {
            version: PROCESSES_VERSION,
            processes: Vec::new(),
        }
    }
}

impl ProcessRecords {
    pub fn load(paths: &Paths, id: &str) -> Result<Self> {
        let path = paths.processes_path(id);
        let Some(bytes) = fsutil::read_optional(&path)? else {
            return Ok(Self::default());
        };
        let records: ProcessRecords =
            serde_json::from_slice(&bytes).map_err(|source| Error::Corrupt {
                path: path.clone(),
                source,
            })?;
        if records.version != PROCESSES_VERSION {
            return Err(Error::UnsupportedVersion {
                path,
                version: records.version,
            });
        }
        Ok(records)
    }

    pub fn save(&self, paths: &Paths, id: &str) -> Result<()> {
        let mut bytes =
            serde_json::to_vec_pretty(self).expect("process records always serialize to JSON");
        bytes.push(b'\n');
        fsutil::write_atomic(&paths.processes_path(id), &bytes)
    }
}

#[cfg(target_os = "linux")]
pub fn boot_id() -> io::Result<String> {
    Ok(std::fs::read_to_string("/proc/sys/kernel/random/boot_id")?
        .trim()
        .to_string())
}

#[cfg(target_os = "linux")]
pub fn process_start_time(pid: i32) -> io::Result<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat"))?;
    parse_linux_start_time(&stat)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "unexpected /proc stat format"))
}

#[cfg(any(target_os = "linux", test))]
fn parse_linux_start_time(stat: &str) -> Option<u64> {
    let after_command = &stat[stat.rfind(')')? + 1..];
    after_command.split_whitespace().nth(19)?.parse().ok()
}

#[cfg(target_os = "macos")]
pub fn boot_id() -> io::Result<String> {
    let mut boot = libc::timeval {
        tv_sec: 0,
        tv_usec: 0,
    };
    let mut size = std::mem::size_of::<libc::timeval>();
    let status = unsafe {
        libc::sysctlbyname(
            c"kern.boottime".as_ptr(),
            (&mut boot as *mut libc::timeval).cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if status != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(format!("{}.{:06}", boot.tv_sec, boot.tv_usec))
}

#[cfg(target_os = "macos")]
pub fn process_start_time(pid: i32) -> io::Result<u64> {
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    let written = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            (&mut info as *mut libc::proc_bsdinfo).cast(),
            size,
        )
    };
    if written != size {
        let error = io::Error::last_os_error();
        return Err(if error.raw_os_error().unwrap_or(0) == 0 {
            io::Error::new(io::ErrorKind::NotFound, format!("no process {pid}"))
        } else {
            error
        });
    }
    Ok(info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn boot_id() -> io::Result<String> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "boot id is only available on Linux and macOS",
    ))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn process_start_time(_pid: i32) -> io::Result<u64> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "process start times are only available on Linux and macOS",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::CommandExt;
    use std::process::Command;

    #[test]
    fn parses_proc_stat_with_spaces_in_the_name() {
        let stat = "1234 (my (odd) prog) S 1 1234 1234 0 -1 4194560 100 0 0 0 1 2 0 0 20 0 1 0 987654 1000 100";
        assert_eq!(parse_linux_start_time(stat), Some(987654));
        assert_eq!(parse_linux_start_time("garbage"), None);
    }

    #[test]
    fn own_process_matches_its_record() {
        let pid = std::process::id() as i32;
        let record = ProcessRecord::capture("me", pid, pid).unwrap();
        assert!(!record.boot_id.is_empty());
        assert!(record.is_same_live_process());
    }

    #[test]
    fn mismatched_start_time_is_rejected() {
        let mut child = Command::new("sleep")
            .arg("30")
            .process_group(0)
            .spawn()
            .unwrap();
        let pid = child.id() as i32;
        let record = ProcessRecord::capture("sleeper", pid, pid).unwrap();
        assert!(record.is_same_live_process());

        let mut wrong_start = record.clone();
        wrong_start.leader_start_time += 1;
        assert!(!wrong_start.is_same_live_process());
        assert_eq!(
            wrong_start.signal_group(libc::SIGKILL).unwrap(),
            SignalOutcome::Stale
        );

        let mut wrong_boot = record.clone();
        wrong_boot.boot_id = "another-boot".to_string();
        assert!(!wrong_boot.is_same_live_process());
        assert_eq!(
            wrong_boot.signal_group(libc::SIGKILL).unwrap(),
            SignalOutcome::Stale
        );

        assert!(child.try_wait().unwrap().is_none());
        assert_eq!(
            record.signal_group(libc::SIGKILL).unwrap(),
            SignalOutcome::Sent
        );
        child.wait().unwrap();
        assert!(!record.is_same_live_process());
        assert_eq!(
            record.signal_group(libc::SIGKILL).unwrap(),
            SignalOutcome::Stale
        );
    }

    #[test]
    fn records_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::for_root(dir.path()).unwrap();
        std::fs::create_dir_all(paths.stack_dir("abcd1234")).unwrap();
        assert_eq!(
            ProcessRecords::load(&paths, "abcd1234").unwrap(),
            ProcessRecords::default()
        );
        let records = ProcessRecords {
            version: PROCESSES_VERSION,
            processes: vec![ProcessRecord {
                service: "api".to_string(),
                pgid: 10,
                leader_pid: 10,
                leader_start_time: 42,
                boot_id: "boot".to_string(),
            }],
        };
        records.save(&paths, "abcd1234").unwrap();
        assert_eq!(ProcessRecords::load(&paths, "abcd1234").unwrap(), records);
    }
}
