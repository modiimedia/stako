use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::pin::pin;
use std::sync::Arc;
use std::time::Duration;

use stako_state::{Paths, SupervisorLock};
use tokio::net::UnixListener;
use tokio::signal::unix::{SignalKind, signal};
use tokio::task::JoinSet;

use crate::error::{Error, Result};
use crate::logs::{self, LogLimits};
use crate::protocol::{ServiceState, StartupEvent};
use crate::server;
use crate::stack_file::StackFile;
use crate::startup::{LOCK_FD, STARTUP_FD, StartupWriter, take_inherited_fd};
use crate::supervisor::{Diagnostics, Shared};

const CONNECTION_DRAIN: Duration = Duration::from_secs(2);
const ACCEPT_BACKOFF: Duration = Duration::from_millis(100);

#[derive(Debug)]
pub struct SuperviseArgs {
    pub paths: Paths,
    pub id: String,
    pub lock: OwnedFd,
    pub startup: Option<OwnedFd>,
    pub log_limits: LogLimits,
}

impl SuperviseArgs {
    #[allow(clippy::missing_safety_doc)]
    pub unsafe fn from_inherited_fds(paths: Paths, id: impl Into<String>) -> Result<SuperviseArgs> {
        let lock = unsafe { take_inherited_fd(LOCK_FD) }.ok_or_else(|| {
            Error::os(
                "taking the inherited supervisor.lock",
                io::Error::from_raw_os_error(libc::EBADF),
            )
        })?;
        let startup = unsafe { take_inherited_fd(STARTUP_FD) };
        Ok(SuperviseArgs {
            paths,
            id: id.into(),
            lock,
            startup,
            log_limits: LogLimits::default(),
        })
    }
}

pub fn supervise(args: SuperviseArgs) -> Result<()> {
    let mut startup = StartupWriter::new(args.startup);
    let prepared = prepare(&args.paths, &args.id, args.lock, args.log_limits);
    let (lock, shared, file) = match prepared {
        Ok(prepared) => prepared,
        Err(error) => {
            startup.finish(&StartupEvent::Failed {
                service: None,
                message: error.to_string(),
            });
            return Err(error);
        }
    };
    let diagnostics = shared.diagnostics.clone();
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            let error = Error::os("starting the async runtime", error);
            diagnostics.log(&error.to_string());
            startup.finish(&StartupEvent::Failed {
                service: None,
                message: error.to_string(),
            });
            return Err(error);
        }
    };
    let result = runtime.block_on(run(&args.paths, shared, file, startup));
    match &result {
        Ok(()) => diagnostics.log("supervisor exiting"),
        Err(error) => diagnostics.log(&format!("supervisor failed: {error}")),
    }
    drop(runtime);
    drop(lock);
    result
}

fn open_supervisor_log(path: &Path) -> Result<File> {
    OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)
        .map_err(|error| Error::io("opening", path, error))
}

fn prepare(
    paths: &Paths,
    id: &str,
    lock: OwnedFd,
    limits: LogLimits,
) -> Result<(SupervisorLock, Arc<Shared>, StackFile)> {
    let lock = SupervisorLock::adopt(paths, id, lock)?;
    let log_path = logs::supervisor_log_path(paths, id)?;
    let log = open_supervisor_log(&log_path)?;
    if unsafe { libc::dup2(log.as_raw_fd(), libc::STDERR_FILENO) } < 0 {
        return Err(Error::io(
            "sending stderr to",
            &log_path,
            io::Error::last_os_error(),
        ));
    }
    let diagnostics = Arc::new(Diagnostics::new(log));
    diagnostics.log(&format!(
        "supervisor {} starting for stack {id}",
        std::process::id()
    ));
    let file = match StackFile::read(paths, id) {
        Ok(file) => file,
        Err(error) => {
            diagnostics.log(&error.to_string());
            return Err(error);
        }
    };
    let shared = Shared::new(paths, &file, limits, diagnostics.clone()).inspect_err(|error| {
        diagnostics.log(&error.to_string());
    })?;
    Ok((lock, shared, file))
}

fn bind(paths: &Paths, id: &str) -> Result<(UnixListener, std::path::PathBuf)> {
    paths.ensure_socket_dir()?;
    let socket = paths.socket_path(id)?;
    match fs::remove_file(&socket) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(Error::io("removing the old socket", &socket, error)),
    }
    let listener =
        UnixListener::bind(&socket).map_err(|error| Error::io("listening on", &socket, error))?;
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))
        .map_err(|error| Error::io("setting permissions on", &socket, error))?;
    Ok((listener, socket))
}

async fn run(
    paths: &Paths,
    shared: Arc<Shared>,
    file: StackFile,
    mut startup: StartupWriter,
) -> Result<()> {
    let signals = [
        SignalKind::terminate(),
        SignalKind::interrupt(),
        SignalKind::hangup(),
    ]
    .into_iter()
    .map(signal)
    .collect::<io::Result<Vec<_>>>()
    .map_err(|error| Error::os("installing signal handlers", error));
    let (mut terminate, mut interrupt, mut hangup) = match signals {
        Ok(mut signals) => {
            let hangup = signals.pop().unwrap();
            let interrupt = signals.pop().unwrap();
            let terminate = signals.pop().unwrap();
            (terminate, interrupt, hangup)
        }
        Err(error) => {
            startup.finish(&StartupEvent::Failed {
                service: None,
                message: error.to_string(),
            });
            return Err(error);
        }
    };
    let (listener, socket) = match bind(paths, &shared.id) {
        Ok(bound) => bound,
        Err(error) => {
            startup.finish(&StartupEvent::Failed {
                service: None,
                message: error.to_string(),
            });
            return Err(error);
        }
    };
    shared
        .diagnostics
        .log(&format!("listening on {}", socket.display()));
    startup.send(&StartupEvent::Listening {
        pid: std::process::id(),
    });
    tokio::spawn(report_startup(shared.clone(), file.start.clone(), startup));

    let mut connections = JoinSet::new();
    let mut shutdown = shared.subscribe_shutdown();
    loop {
        tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => {
                    connections.spawn(server::serve_connection(shared.clone(), stream));
                }
                Err(error) => {
                    shared.diagnostics.log(&format!("accepting a connection failed: {error}"));
                    tokio::time::sleep(ACCEPT_BACKOFF).await;
                }
            },
            _ = terminate.recv() => begin_shutdown(&shared, "SIGTERM"),
            _ = interrupt.recv() => begin_shutdown(&shared, "SIGINT"),
            _ = hangup.recv() => begin_shutdown(&shared, "SIGHUP"),
            _ = shutdown.wait_for(|done| *done) => break,
            Some(_) = connections.join_next(), if !connections.is_empty() => {}
        }
    }
    drop(listener);
    let _ = fs::remove_file(&socket);
    let _ = tokio::time::timeout(CONNECTION_DRAIN, async {
        while connections.join_next().await.is_some() {}
    })
    .await;
    Ok(())
}

fn begin_shutdown(shared: &Arc<Shared>, reason: &str) {
    shared.diagnostics.log(&format!("received {reason}"));
    let shared = shared.clone();
    tokio::spawn(async move { shared.shutdown().await });
}

async fn report_startup(shared: Arc<Shared>, services: Vec<String>, mut startup: StartupWriter) {
    let mut seen: BTreeMap<String, (ServiceState, Option<String>)> = BTreeMap::new();
    let mut start = pin!(shared.start(&services));
    loop {
        let mut notified = pin!(shared.changed().notified());
        notified.as_mut().enable();
        report_changes(&shared, &mut seen, &mut startup);
        tokio::select! {
            result = &mut start => {
                report_changes(&shared, &mut seen, &mut startup);
                let event = match result {
                    Ok(_) => StartupEvent::Ready,
                    Err(failure) => StartupEvent::Failed {
                        service: failure.service,
                        message: failure.message,
                    },
                };
                shared.diagnostics.log(&match &event {
                    StartupEvent::Ready => "the stack is ready".to_owned(),
                    other => format!("starting the stack failed: {other:?}"),
                });
                startup.finish(&event);
                return;
            }
            _ = notified => {}
        }
    }
}

fn report_changes(
    shared: &Shared,
    seen: &mut BTreeMap<String, (ServiceState, Option<String>)>,
    startup: &mut StartupWriter,
) {
    for status in shared.status().services {
        let current = (status.state, status.message.clone());
        if seen.get(&status.name) == Some(&current) {
            continue;
        }
        let first = !seen.contains_key(&status.name);
        seen.insert(status.name.clone(), current);
        if first && status.state == ServiceState::Stopped {
            continue;
        }
        startup.send(&StartupEvent::Service {
            service: status.name,
            state: status.state,
            message: status.message,
        });
    }
}
