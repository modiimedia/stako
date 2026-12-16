use std::io;
use std::process::{ExitStatus, Stdio};
use std::sync::Mutex;

use stako_manifest::Signal;
use stako_state::{Paths, ProcessRecord, ProcessRecords};
use tokio::process::{Child, Command};

use crate::drivers::LaunchCommand;

pub(crate) fn signal_number(signal: Signal) -> libc::c_int {
    match signal {
        Signal::Term => libc::SIGTERM,
        Signal::Int => libc::SIGINT,
        Signal::Quit => libc::SIGQUIT,
        Signal::Hup => libc::SIGHUP,
        Signal::Kill => libc::SIGKILL,
        Signal::Usr1 => libc::SIGUSR1,
        Signal::Usr2 => libc::SIGUSR2,
    }
}

pub(crate) fn signal_group(pgid: i32, signal: libc::c_int) -> io::Result<()> {
    if pgid <= 1 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("refusing to signal process group {pgid}"),
        ));
    }
    if unsafe { libc::killpg(pgid, signal) } == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::ESRCH) {
        Ok(())
    } else {
        Err(error)
    }
}

pub(crate) fn command(launch: &LaunchCommand, piped: bool) -> Command {
    let mut command = Command::new(&launch.argv[0]);
    command.args(&launch.argv[1..]).current_dir(&launch.cwd);
    for key in &launch.env_remove {
        command.env_remove(key);
    }
    command
        .envs(&launch.env)
        .stdin(Stdio::null())
        .process_group(0)
        .kill_on_drop(false);
    if piped {
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
    } else {
        command.stdout(Stdio::null()).stderr(Stdio::null());
    }
    command
}

pub(crate) fn spawn(launch: &LaunchCommand, piped: bool) -> io::Result<Child> {
    if launch.argv.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the command is empty",
        ));
    }
    command(launch, piped).spawn()
}

pub(crate) struct GroupKiller(pub(crate) Option<i32>);

impl Drop for GroupKiller {
    fn drop(&mut self) {
        if let Some(pgid) = self.0 {
            let _ = signal_group(pgid, libc::SIGKILL);
        }
    }
}

pub(crate) fn describe_exit(status: ExitStatus) -> String {
    use std::os::unix::process::ExitStatusExt;
    match (status.code(), status.signal()) {
        (Some(code), _) => format!("exited with status {code}"),
        (None, Some(signal)) => format!("was killed by signal {signal}"),
        (None, None) => "exited".to_owned(),
    }
}

pub(crate) struct Records {
    paths: Paths,
    id: String,
    records: Mutex<Vec<ProcessRecord>>,
}

impl Records {
    pub(crate) fn new(paths: Paths, id: String) -> Records {
        Records {
            paths,
            id,
            records: Mutex::new(Vec::new()),
        }
    }

    pub(crate) fn add(&self, record: ProcessRecord) -> stako_state::Result<()> {
        let mut records = self.records.lock().unwrap();
        records.retain(|existing| existing.pgid != record.pgid);
        records.push(record);
        self.save(&records)
    }

    pub(crate) fn remove(&self, pgid: i32) -> stako_state::Result<()> {
        let mut records = self.records.lock().unwrap();
        let before = records.len();
        records.retain(|existing| existing.pgid != pgid);
        if records.len() == before {
            return Ok(());
        }
        self.save(&records)
    }

    pub(crate) fn clear(&self) -> stako_state::Result<()> {
        let mut records = self.records.lock().unwrap();
        records.clear();
        self.save(&records)
    }

    fn save(&self, records: &[ProcessRecord]) -> stako_state::Result<()> {
        ProcessRecords {
            processes: records.to_vec(),
            ..ProcessRecords::default()
        }
        .save(&self.paths, &self.id)
    }
}
