use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::sync::atomic::{AtomicI32, Ordering};
use std::thread;

pub const HANDLED: [libc::c_int; 3] = [libc::SIGINT, libc::SIGTERM, libc::SIGHUP];
const PIPE_FD_MIN: libc::c_int = 10;
const RECORD_LEN: usize = 4;

static WRITE_FD: AtomicI32 = AtomicI32::new(-1);

extern "C" fn on_signal(signal: libc::c_int) {
    let fd = WRITE_FD.load(Ordering::Relaxed);
    if fd < 0 {
        return;
    }
    let record = signal.to_ne_bytes();
    unsafe {
        let saved = errno();
        libc::write(fd, record.as_ptr().cast(), RECORD_LEN);
        set_errno(saved);
    }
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

fn handled_set() -> libc::sigset_t {
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        for signal in HANDLED {
            libc::sigaddset(&mut set, signal);
        }
        set
    }
}

#[must_use = "the signals are unblocked again when this is dropped"]
pub struct Blocked {
    previous: libc::sigset_t,
}

pub fn block() -> Blocked {
    let set = handled_set();
    let mut previous: libc::sigset_t = unsafe { std::mem::zeroed() };
    unsafe {
        libc::pthread_sigmask(libc::SIG_BLOCK, &set, &mut previous);
    }
    Blocked { previous }
}

impl Blocked {
    pub fn restore_in_child(&self, command: &mut std::process::Command) {
        let previous = self.previous;
        unsafe {
            command.pre_exec(move || {
                if libc::pthread_sigmask(libc::SIG_SETMASK, &previous, std::ptr::null_mut()) != 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
}

impl Drop for Blocked {
    fn drop(&mut self) {
        unsafe {
            libc::pthread_sigmask(libc::SIG_SETMASK, &self.previous, std::ptr::null_mut());
        }
    }
}

fn high_fd(fd: libc::c_int) -> io::Result<OwnedFd> {
    let moved = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, PIPE_FD_MIN) };
    unsafe {
        libc::close(fd);
    }
    if moved < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(moved) })
}

fn signal_pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0; 2];
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let read = high_fd(fds[0]);
    let write = high_fd(fds[1]);
    let (read, write) = (read?, write?);
    unsafe {
        let flags = libc::fcntl(write.as_raw_fd(), libc::F_GETFL);
        if flags < 0 || libc::fcntl(write.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) < 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    Ok((read, write))
}

fn is_ignored(signal: libc::c_int) -> io::Result<bool> {
    let mut current: libc::sigaction = unsafe { std::mem::zeroed() };
    if unsafe { libc::sigaction(signal, std::ptr::null(), &mut current) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(current.sa_sigaction == libc::SIG_IGN)
}

#[derive(Debug)]
pub struct Signals {
    reader: std::fs::File,
}

pub fn install() -> io::Result<Signals> {
    let (read, write) = signal_pipe()?;
    let previous = WRITE_FD.swap(write.as_raw_fd(), Ordering::SeqCst);
    std::mem::forget(write);
    if previous >= 0 {
        unsafe {
            libc::close(previous);
        }
    }
    for signal in HANDLED {
        if is_ignored(signal)? {
            continue;
        }
        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        action.sa_sigaction = on_signal as *const () as libc::sighandler_t;
        action.sa_flags = libc::SA_RESTART;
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
    pub fn listen(self, mut received: impl FnMut(libc::c_int) + Send + 'static) -> io::Result<()> {
        let mut reader = self.reader;
        thread::Builder::new()
            .name("signals".to_owned())
            .spawn(move || {
                let _blocked = block();
                let mut record = [0u8; RECORD_LEN];
                while reader.read_exact(&mut record).is_ok() {
                    received(libc::c_int::from_ne_bytes(record));
                }
            })?;
        Ok(())
    }
}

pub fn exit_code_for(signal: libc::c_int) -> u8 {
    u8::try_from(128 + signal).unwrap_or(u8::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pipe_stays_clear_of_the_supervisor_descriptors() {
        let (read, write) = signal_pipe().unwrap();
        assert!(read.as_raw_fd() >= PIPE_FD_MIN);
        assert!(write.as_raw_fd() >= PIPE_FD_MIN);
    }
}
