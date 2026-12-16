use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::atomic::{AtomicI32, Ordering};
use std::thread;

pub const HANDLED: [libc::c_int; 3] = [libc::SIGINT, libc::SIGTERM, libc::SIGHUP];

static WRITE_FD: AtomicI32 = AtomicI32::new(-1);
const RECORD_LEN: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Received {
    pub signal: libc::c_int,
    pub sender: libc::pid_t,
}

impl Received {
    pub fn sent_by_a_process(self) -> bool {
        self.sender > 0
    }
}

extern "C" fn on_signal(signal: libc::c_int, info: *mut libc::siginfo_t, _: *mut libc::c_void) {
    let fd = WRITE_FD.load(Ordering::Relaxed);
    if fd < 0 {
        return;
    }
    let sender = if info.is_null() {
        0
    } else {
        unsafe { sender_pid(info) }
    };
    let mut record = [0u8; RECORD_LEN];
    record[..4].copy_from_slice(&signal.to_ne_bytes());
    record[4..].copy_from_slice(&sender.to_ne_bytes());
    unsafe {
        let saved = errno();
        libc::write(fd, record.as_ptr().cast(), RECORD_LEN);
        set_errno(saved);
    }
}

#[cfg(target_os = "linux")]
unsafe fn sender_pid(info: *mut libc::siginfo_t) -> libc::pid_t {
    unsafe { (*info).si_pid() }
}

#[cfg(not(target_os = "linux"))]
unsafe fn sender_pid(info: *mut libc::siginfo_t) -> libc::pid_t {
    unsafe { (*info).si_pid }
}

#[cfg(target_os = "linux")]
unsafe fn errno_location() -> *mut libc::c_int {
    unsafe { libc::__errno_location() }
}

#[cfg(not(target_os = "linux"))]
unsafe fn errno_location() -> *mut libc::c_int {
    unsafe { libc::__error() }
}

unsafe fn errno() -> libc::c_int {
    unsafe { *errno_location() }
}

unsafe fn set_errno(value: libc::c_int) {
    unsafe { *errno_location() = value }
}

fn cloexec_pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0; 2];
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let (read, write) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    for fd in [&read, &write] {
        stako_state::set_inheritable(std::os::fd::AsFd::as_fd(fd), false)?;
    }
    unsafe {
        let flags = libc::fcntl(write.as_raw_fd(), libc::F_GETFL);
        if flags < 0 || libc::fcntl(write.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) < 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    Ok((read, write))
}

#[derive(Debug)]
pub struct Signals {
    reader: std::fs::File,
}

pub fn install() -> io::Result<Signals> {
    let (read, write) = cloexec_pipe()?;
    let previous = WRITE_FD.swap(write.as_raw_fd(), Ordering::SeqCst);
    std::mem::forget(write);
    if previous >= 0 {
        unsafe {
            libc::close(previous);
        }
    }
    for signal in HANDLED {
        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        action.sa_sigaction = on_signal as *const () as libc::sighandler_t;
        action.sa_flags = libc::SA_SIGINFO | libc::SA_RESTART;
        unsafe {
            libc::sigemptyset(&mut action.sa_mask);
            if libc::sigaction(signal, &action, std::ptr::null_mut()) != 0 {
                return Err(io::Error::last_os_error());
            }
        }
    }
    Ok(Signals {
        reader: std::fs::File::from(read),
    })
}

impl Signals {
    pub fn listen(self, mut received: impl FnMut(Received) + Send + 'static) -> io::Result<()> {
        let mut reader = self.reader;
        thread::Builder::new()
            .name("signals".to_owned())
            .spawn(move || {
                let mut record = [0u8; RECORD_LEN];
                while reader.read_exact(&mut record).is_ok() {
                    let mut signal = [0u8; 4];
                    let mut sender = [0u8; 4];
                    signal.copy_from_slice(&record[..4]);
                    sender.copy_from_slice(&record[4..]);
                    received(Received {
                        signal: libc::c_int::from_ne_bytes(signal),
                        sender: libc::pid_t::from_ne_bytes(sender),
                    });
                }
            })?;
        Ok(())
    }
}

pub fn exit_code_for(signal: libc::c_int) -> u8 {
    u8::try_from(128 + signal).unwrap_or(u8::MAX)
}
