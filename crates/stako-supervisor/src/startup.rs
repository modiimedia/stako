use std::fs::File;
use std::io::{self, BufRead, BufReader, PipeReader, Write};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};

use stako_state::{SupervisorLock, set_inheritable};

use crate::protocol::{ProtocolError, StartupEvent, decode_message, encode_message};

pub const LOCK_FD: RawFd = 3;
pub const STARTUP_FD: RawFd = 4;
const SCRATCH_FD_MIN: RawFd = 10;

#[derive(Debug)]
pub struct SupervisorProcess {
    pub child: Child,
    pub startup: StartupReader,
}

pub fn spawn_supervisor(
    mut command: Command,
    lock: &SupervisorLock,
) -> io::Result<SupervisorProcess> {
    let placeholders = occupy_inherited_fd_numbers()?;
    let (reader, writer) = io::pipe()?;
    let lock_fd = lock.as_raw_fd();
    let pipe_fd = writer.as_raw_fd();
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    unsafe {
        command.pre_exec(move || place_inherited_fds(lock_fd, pipe_fd));
    }
    let child = command.spawn();
    drop(placeholders);
    let child = child?;
    drop(writer);
    Ok(SupervisorProcess {
        child,
        startup: StartupReader {
            reader: BufReader::new(reader),
        },
    })
}

fn occupy_inherited_fd_numbers() -> io::Result<Vec<File>> {
    let mut held = Vec::new();
    loop {
        let file = File::open("/dev/null")?;
        if file.as_raw_fd() > STARTUP_FD {
            return Ok(held);
        }
        held.push(file);
    }
}

fn set_nonblocking(fd: BorrowedFd<'_>) -> io::Result<()> {
    let raw = fd.as_raw_fd();
    let flags = check(unsafe { libc::fcntl(raw, libc::F_GETFL) })?;
    check(unsafe { libc::fcntl(raw, libc::F_SETFL, flags | libc::O_NONBLOCK) })?;
    Ok(())
}

fn check(result: libc::c_int) -> io::Result<libc::c_int> {
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result)
    }
}

fn place_inherited_fds(lock_fd: RawFd, pipe_fd: RawFd) -> io::Result<()> {
    unsafe {
        check(libc::setsid())?;
        let lock_copy = check(libc::fcntl(lock_fd, libc::F_DUPFD_CLOEXEC, SCRATCH_FD_MIN))?;
        let pipe_copy = check(libc::fcntl(pipe_fd, libc::F_DUPFD_CLOEXEC, SCRATCH_FD_MIN))?;
        check(libc::dup2(lock_copy, LOCK_FD))?;
        check(libc::dup2(pipe_copy, STARTUP_FD))?;
        set_inheritable(BorrowedFd::borrow_raw(LOCK_FD), true)?;
        set_inheritable(BorrowedFd::borrow_raw(STARTUP_FD), true)?;
    }
    Ok(())
}

pub(crate) unsafe fn take_inherited_fd(fd: RawFd) -> Option<OwnedFd> {
    if unsafe { libc::fcntl(fd, libc::F_GETFD) } < 0 {
        return None;
    }
    let owned = unsafe { OwnedFd::from_raw_fd(fd) };
    let _ = set_inheritable(owned.as_fd(), false);
    Some(owned)
}

#[derive(Debug, thiserror::Error)]
pub enum StartupError {
    #[error("{}{message}", service.as_ref().map(|service| format!("service `{service}` failed: ")).unwrap_or_default())]
    Failed {
        service: Option<String>,
        message: String,
    },
    #[error(
        "the supervisor exited before the stack was ready; see supervisor.log in the stack directory"
    )]
    Exited,
    #[error("the supervisor sent an unreadable startup report: {0}")]
    Protocol(#[from] ProtocolError),
    #[error("reading the supervisor's startup report: {0}")]
    Io(#[from] io::Error),
}

#[derive(Debug)]
pub struct StartupReader {
    reader: BufReader<PipeReader>,
}

impl StartupReader {
    pub fn next_event(&mut self) -> Result<Option<StartupEvent>, StartupError> {
        let mut line = String::new();
        if self.reader.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        Ok(Some(decode_message(&line)?))
    }

    pub fn wait_until_ready(
        &mut self,
        mut progress: impl FnMut(&StartupEvent),
    ) -> Result<(), StartupError> {
        loop {
            let Some(event) = self.next_event()? else {
                return Err(StartupError::Exited);
            };
            progress(&event);
            match event {
                StartupEvent::Ready => return Ok(()),
                StartupEvent::Failed { service, message } => {
                    return Err(StartupError::Failed { service, message });
                }
                StartupEvent::Listening { .. } | StartupEvent::Service { .. } => {}
            }
        }
    }
}

pub(crate) struct StartupWriter {
    file: Option<File>,
}

impl StartupWriter {
    pub(crate) fn new(fd: Option<OwnedFd>) -> StartupWriter {
        let file = fd.filter(|fd| {
            set_inheritable(fd.as_fd(), false).is_ok() && set_nonblocking(fd.as_fd()).is_ok()
        });
        StartupWriter {
            file: file.map(File::from),
        }
    }

    pub(crate) fn send(&mut self, event: &StartupEvent) {
        let Some(file) = &mut self.file else {
            return;
        };
        let Ok(line) = encode_message(event) else {
            return;
        };
        if file.write_all(line.as_bytes()).is_err() {
            self.file = None;
        }
    }

    pub(crate) fn finish(&mut self, event: &StartupEvent) {
        self.send(event);
        self.file = None;
    }
}
