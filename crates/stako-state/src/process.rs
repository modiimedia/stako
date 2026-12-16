use std::io;

use arri::Arri;

use crate::error::Result;
use crate::paths::Paths;
use crate::versioned;

pub const PROCESSES_VERSION: u32 = 1;

#[derive(Arri, Debug, Clone, PartialEq, Eq)]
#[arri(strict)]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessInfo {
    pub start_time: u64,
    pub pgid: i32,
    pub zombie: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeaderState {
    Live,
    Zombie,
    Gone,
}

impl ProcessRecord {
    pub fn capture(service: impl Into<String>, pgid: i32, leader_pid: i32) -> io::Result<Self> {
        if pgid <= 1 || leader_pid <= 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("process group {pgid} with leader {leader_pid} cannot be recorded"),
            ));
        }
        let info = process_info(leader_pid)?;
        Ok(ProcessRecord {
            service: service.into(),
            pgid,
            leader_pid,
            leader_start_time: info.start_time,
            boot_id: boot_id()?,
        })
    }

    pub fn leader_state(&self) -> LeaderState {
        if self.pgid <= 1 || self.leader_pid <= 0 {
            return LeaderState::Gone;
        }
        match boot_id() {
            Ok(current) if current == self.boot_id => {}
            _ => return LeaderState::Gone,
        }
        match process_info(self.leader_pid) {
            Ok(info) if info.start_time == self.leader_start_time && info.pgid == self.pgid => {
                if info.zombie {
                    LeaderState::Zombie
                } else {
                    LeaderState::Live
                }
            }
            _ => LeaderState::Gone,
        }
    }

    pub fn is_same_live_process(&self) -> bool {
        self.leader_state() == LeaderState::Live
    }

    pub fn signal_group(&self, signal: libc::c_int) -> io::Result<SignalOutcome> {
        if self.leader_state() == LeaderState::Gone {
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

#[derive(Arri, Debug, Clone, PartialEq, Eq)]
#[arri(strict)]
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
        let path = paths.processes_path(id)?;
        Ok(versioned::read(&path, PROCESSES_VERSION)?.unwrap_or_default())
    }

    pub fn save(&self, paths: &Paths, id: &str) -> Result<()> {
        versioned::write(&paths.processes_path(id)?, self)
    }
}

pub fn process_start_time(pid: i32) -> io::Result<u64> {
    process_info(pid).map(|info| info.start_time)
}

#[cfg(target_os = "linux")]
pub fn boot_id() -> io::Result<String> {
    Ok(std::fs::read_to_string("/proc/sys/kernel/random/boot_id")?
        .trim()
        .to_string())
}

#[cfg(target_os = "linux")]
pub fn process_info(pid: i32) -> io::Result<ProcessInfo> {
    if pid <= 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid pid"));
    }
    let stat = std::fs::read(format!("/proc/{pid}/stat"))?;
    parse_linux_stat(&stat)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "unexpected /proc stat format"))
}

#[cfg(any(target_os = "linux", test))]
fn parse_linux_stat(stat: &[u8]) -> Option<ProcessInfo> {
    let close = stat.iter().rposition(|byte| *byte == b')')?;
    let rest = std::str::from_utf8(&stat[close + 1..]).ok()?;
    let fields: Vec<&str> = rest.split_whitespace().collect();
    Some(ProcessInfo {
        zombie: *fields.first()? == "Z",
        pgid: fields.get(2)?.parse().ok()?,
        start_time: fields.get(19)?.parse().ok()?,
    })
}

#[cfg(target_os = "macos")]
pub fn boot_id() -> io::Result<String> {
    let mut buffer = [0u8; 64];
    let mut size = buffer.len();
    let status = unsafe {
        libc::sysctlbyname(
            c"kern.bootsessionuuid".as_ptr(),
            buffer.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if status != 0 {
        return Err(io::Error::last_os_error());
    }
    if size == 0 || size > buffer.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "kern.bootsessionuuid has an unexpected size",
        ));
    }
    let bytes = &buffer[..size];
    let text = bytes.split(|byte| *byte == 0).next().unwrap_or_default();
    let id = String::from_utf8_lossy(text).trim().to_string();
    if id.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "kern.bootsessionuuid is empty",
        ));
    }
    Ok(id)
}

#[cfg(target_os = "macos")]
pub fn process_info(pid: i32) -> io::Result<ProcessInfo> {
    if pid <= 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid pid"));
    }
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
    if written <= 0 {
        let error = io::Error::last_os_error();
        return Err(if error.raw_os_error().unwrap_or(0) == 0 {
            io::Error::new(io::ErrorKind::NotFound, format!("no process {pid}"))
        } else {
            error
        });
    }
    if written != size {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "proc_pidinfo returned a short record",
        ));
    }
    Ok(ProcessInfo {
        start_time: info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec,
        pgid: info.pbi_pgid as i32,
        zombie: info.pbi_status == libc::SZOMB,
    })
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn boot_id() -> io::Result<String> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "boot id is only available on Linux and macOS",
    ))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn process_info(_pid: i32) -> io::Result<ProcessInfo> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "process information is only available on Linux and macOS",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command};
    use std::time::{Duration, Instant};

    struct KillOnDrop {
        child: Child,
        _spawning: std::sync::RwLockReadGuard<'static, ()>,
    }

    impl Drop for KillOnDrop {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    fn sleeper() -> KillOnDrop {
        let spawning = crate::test_support::spawning_children();
        KillOnDrop {
            child: Command::new("sleep")
                .arg("30")
                .process_group(0)
                .spawn()
                .unwrap(),
            _spawning: spawning,
        }
    }

    #[test]
    fn parses_proc_stat_with_odd_names() {
        let mut stat = b"1234 (my (odd) \xff prog) S 1 1234 1234 0 -1 4194560 100 0 0 0 1 2 0 0 20 0 1 0 987654 1000 100".to_vec();
        let info = parse_linux_stat(&stat).unwrap();
        assert_eq!(
            info,
            ProcessInfo {
                start_time: 987654,
                pgid: 1234,
                zombie: false
            }
        );
        let state = stat.iter().rposition(|b| *b == b'S').unwrap();
        stat[state] = b'Z';
        assert!(parse_linux_stat(&stat).unwrap().zombie);
        assert_eq!(parse_linux_stat(b"garbage"), None);
    }

    #[test]
    fn own_process_matches_its_record() {
        let pid = std::process::id() as i32;
        let pgid = unsafe { libc::getpgrp() };
        if pgid <= 1 {
            return;
        }
        let record = ProcessRecord::capture("me", pgid, pid).unwrap();
        assert!(!record.boot_id.is_empty());
        assert_eq!(record.boot_id, boot_id().unwrap());
        if pid == pgid {
            assert!(record.is_same_live_process());
        }
    }

    #[test]
    fn capture_rejects_bad_ids() {
        assert!(ProcessRecord::capture("x", 1, 10).is_err());
        assert!(ProcessRecord::capture("x", 0, 10).is_err());
        assert!(ProcessRecord::capture("x", 10, 0).is_err());
    }

    #[test]
    fn mismatched_records_are_never_signalled() {
        let mut child = sleeper();
        let pid = child.child.id() as i32;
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

        let mut wrong_group = record.clone();
        wrong_group.pgid = unsafe { libc::getpgrp() };
        assert!(!wrong_group.is_same_live_process());
        assert_eq!(wrong_group.signal_group(0).unwrap(), SignalOutcome::Stale);

        assert!(child.child.try_wait().unwrap().is_none());
        assert_eq!(
            record.signal_group(libc::SIGKILL).unwrap(),
            SignalOutcome::Sent
        );
        child.child.wait().unwrap();
        assert!(!record.is_same_live_process());
        assert_eq!(
            record.signal_group(libc::SIGKILL).unwrap(),
            SignalOutcome::Stale
        );
    }

    #[test]
    fn zombie_leader_is_not_live_but_its_group_is_still_signalled() {
        let mut child = sleeper();
        let pid = child.child.id() as i32;
        let record = ProcessRecord::capture("sleeper", pid, pid).unwrap();
        unsafe { libc::kill(pid, libc::SIGKILL) };
        let deadline = Instant::now() + Duration::from_secs(5);
        while process_info(pid).is_ok_and(|info| !info.zombie) {
            assert!(Instant::now() < deadline, "the child never became a zombie");
            std::thread::sleep(Duration::from_millis(10));
        }
        if process_info(pid).is_ok() {
            assert_eq!(record.leader_state(), LeaderState::Zombie);
            assert!(!record.is_same_live_process());
            assert_eq!(record.signal_group(0).unwrap(), SignalOutcome::Sent);
        }
        child.child.wait().unwrap();
        assert_eq!(record.leader_state(), LeaderState::Gone);
    }

    #[test]
    fn records_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::for_root(dir.path()).unwrap();
        std::fs::create_dir_all(paths.stack_dir("abcd1234").unwrap()).unwrap();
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
        assert!(ProcessRecords::load(&paths, "../x").is_err());
    }

    #[test]
    fn future_process_records_are_refused_before_decoding_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::for_root(dir.path()).unwrap();
        let path = paths.processes_path("abcd1234").unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, br#"{"version": 7, "groups": "changed"}"#).unwrap();
        assert!(matches!(
            ProcessRecords::load(&paths, "abcd1234"),
            Err(crate::Error::UnsupportedVersion { version: 7, .. })
        ));
    }
}
