use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::Write;
use std::os::unix::process::ExitStatusExt;
use std::pin::pin;
use std::process::ExitStatus;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use stako_manifest::{Check, Condition, Kind, ResolvedService, Restart};
use stako_state::{Paths, ProcessRecord, StackState};
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::process::Child;
use tokio::sync::{Notify, broadcast, watch};
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep, timeout};

use crate::drivers::{Drivers, ServiceDriver, StopAction};
use crate::health::{self, LogMatcher};
use crate::logs::{self, LogFile, LogLimits, SUPERVISOR_LINE_PREFIX};
use crate::process::{self, Records};
use crate::protocol::{
    ErrorKind, HealthState, LastExit, LogLine, ServiceState, ServiceStatus, StackStatus,
};
use crate::stack_file::StackFile;

pub const MIN_BACKOFF: Duration = Duration::from_secs(1);
pub const MAX_BACKOFF: Duration = Duration::from_secs(30);
pub const COMMAND_STOP_GRACE: Duration = Duration::from_secs(5);
const READER_DRAIN: Duration = Duration::from_secs(2);
const FOLLOW_BUFFER: usize = 4096;

pub(crate) struct Diagnostics {
    file: Mutex<File>,
}

impl Diagnostics {
    pub(crate) fn new(file: File) -> Diagnostics {
        Diagnostics {
            file: Mutex::new(file),
        }
    }

    pub(crate) fn log(&self, message: &str) {
        let mut file = self.file.lock().unwrap();
        let _ = writeln!(file, "{} {message}", logs::now());
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StartFailure {
    pub kind: ErrorKind,
    pub service: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone)]
struct Runtime {
    state: ServiceState,
    health: HealthState,
    pid: Option<u32>,
    restarts: u32,
    last_exit: Option<LastExit>,
    message: Option<String>,
    since: String,
    started: bool,
    ready: bool,
    completed: bool,
    active: bool,
}

struct Session {
    stop: watch::Sender<bool>,
    task: JoinHandle<()>,
}

pub(crate) struct Slot {
    name: String,
    spec: ResolvedService,
    driver: Arc<dyn ServiceDriver>,
    runtime: Mutex<Runtime>,
    session: Mutex<Option<Session>>,
    log: Mutex<LogFile>,
}

pub(crate) struct Shared {
    pub(crate) id: String,
    pub(crate) name: String,
    slots: BTreeMap<String, Arc<Slot>>,
    records: Records,
    pub(crate) diagnostics: Arc<Diagnostics>,
    follow: broadcast::Sender<LogLine>,
    changed: Notify,
    shutting_down: AtomicBool,
    shutdown_done: watch::Sender<bool>,
    started_at: String,
}

fn condition_name(condition: Condition) -> &'static str {
    match condition {
        Condition::Started => "started",
        Condition::Healthy => "healthy",
        Condition::Completed => "completed",
    }
}

fn is_ready(slot: &Slot, runtime: &Runtime) -> bool {
    match slot.spec.kind {
        Kind::Task => runtime.completed,
        Kind::Service => runtime.ready,
    }
}

fn last_exit(status: &ExitStatus) -> LastExit {
    LastExit {
        code: status.code(),
        signal: status.signal(),
        at: logs::now(),
    }
}

#[derive(Debug)]
struct Backoff {
    next: Duration,
}

impl Backoff {
    fn new() -> Backoff {
        Backoff { next: MIN_BACKOFF }
    }

    fn after_run(&mut self, ran: Duration) -> Duration {
        if ran >= MAX_BACKOFF {
            self.next = MIN_BACKOFF;
        }
        let delay = self.next;
        self.next = (self.next * 2).min(MAX_BACKOFF);
        delay
    }
}

enum Waited {
    Ready,
    Blocked(String),
    Stop,
}

enum RunEnd {
    Exited(std::io::Result<ExitStatus>),
    Stopped,
    Failed(String),
}

impl Shared {
    pub(crate) fn new(
        paths: &Paths,
        file: &StackFile,
        limits: LogLimits,
        diagnostics: Arc<Diagnostics>,
    ) -> crate::Result<Arc<Shared>> {
        let logs_dir = logs::logs_dir(paths, &file.id)?;
        stako_state::ensure_private_dir(&logs_dir)?;
        let drivers = Drivers::for_stack(&file.stack);
        let mut slots = BTreeMap::new();
        let since = logs::now();
        for (name, spec) in &file.stack.services {
            let path = logs::log_path(paths, &file.id, name)?;
            let log = LogFile::open(path.clone(), limits)
                .map_err(|error| crate::Error::io("opening", path, error))?;
            slots.insert(
                name.clone(),
                Arc::new(Slot {
                    name: name.clone(),
                    spec: spec.clone(),
                    driver: drivers.for_service(spec),
                    runtime: Mutex::new(Runtime {
                        state: ServiceState::Stopped,
                        health: if spec.health.is_some() {
                            HealthState::Pending
                        } else {
                            HealthState::None
                        },
                        pid: None,
                        restarts: 0,
                        last_exit: None,
                        message: None,
                        since: since.clone(),
                        started: false,
                        ready: false,
                        completed: false,
                        active: false,
                    }),
                    session: Mutex::new(None),
                    log: Mutex::new(log),
                }),
            );
        }
        Ok(Arc::new(Shared {
            id: file.id.clone(),
            name: file.name.clone(),
            slots,
            records: Records::new(paths.clone(), file.id.clone()),
            diagnostics,
            follow: broadcast::channel(FOLLOW_BUFFER).0,
            changed: Notify::new(),
            shutting_down: AtomicBool::new(false),
            shutdown_done: watch::channel(false).0,
            started_at: since,
        }))
    }

    pub(crate) fn service_names(&self) -> Vec<String> {
        self.slots.keys().cloned().collect()
    }

    pub(crate) fn subscribe_logs(&self) -> broadcast::Receiver<LogLine> {
        self.follow.subscribe()
    }

    pub(crate) fn subscribe_shutdown(&self) -> watch::Receiver<bool> {
        self.shutdown_done.subscribe()
    }

    pub(crate) fn is_shutting_down(&self) -> bool {
        self.shutting_down.load(Ordering::SeqCst)
    }

    pub(crate) fn changed(&self) -> &Notify {
        &self.changed
    }

    fn update(&self, slot: &Slot, change: impl FnOnce(&mut Runtime)) {
        {
            let mut runtime = slot.runtime.lock().unwrap();
            let before = runtime.state;
            change(&mut runtime);
            if runtime.state != before {
                runtime.since = logs::now();
            }
        }
        self.changed.notify_waiters();
    }

    fn write_log(&self, slot: &Slot, line: &str, matcher: Option<&LogMatcher>) {
        let time = logs::now();
        if let Err(error) = slot.log.lock().unwrap().write_line(&time, line) {
            self.diagnostics.log(&format!(
                "writing the log of service `{}` failed: {error}",
                slot.name
            ));
        }
        if let Some(matcher) = matcher {
            matcher.observe(line);
        }
        let _ = self.follow.send(LogLine {
            service: slot.name.clone(),
            time,
            line: line.to_owned(),
        });
    }

    fn note(&self, slot: &Slot, message: &str) {
        self.write_log(slot, &format!("{SUPERVISOR_LINE_PREFIX}{message}"), None);
    }

    pub(crate) fn service_status(&self, name: &str) -> Option<ServiceStatus> {
        let slot = self.slots.get(name)?;
        let runtime = slot.runtime.lock().unwrap().clone();
        Some(ServiceStatus {
            name: slot.name.clone(),
            kind: slot.spec.kind,
            driver: slot.driver.name().to_owned(),
            state: runtime.state,
            health: runtime.health,
            pid: runtime.pid,
            restarts: runtime.restarts,
            last_exit: runtime.last_exit,
            ports: slot.spec.ports.clone(),
            url: slot.spec.url.clone(),
            message: runtime.message,
            since: runtime.since,
        })
    }

    fn statuses(&self, names: impl IntoIterator<Item = String>) -> Vec<ServiceStatus> {
        names
            .into_iter()
            .filter_map(|name| self.service_status(&name))
            .collect()
    }

    pub(crate) fn stack_state(&self) -> StackState {
        if self.is_shutting_down() {
            return StackState::Stopping;
        }
        let mut starting = false;
        let mut degraded = false;
        for slot in self.slots.values() {
            let runtime = slot.runtime.lock().unwrap();
            match runtime.state {
                ServiceState::Failed
                | ServiceState::Blocked
                | ServiceState::Exited
                | ServiceState::Restarting => degraded = true,
                ServiceState::Starting if runtime.ready => degraded = true,
                ServiceState::Waiting | ServiceState::Starting => starting = true,
                ServiceState::Running
                | ServiceState::Completed
                | ServiceState::Stopping
                | ServiceState::Stopped => {}
            }
        }
        if degraded {
            StackState::Degraded
        } else if starting {
            StackState::Starting
        } else {
            StackState::Running
        }
    }

    pub(crate) fn status(&self) -> StackStatus {
        StackStatus {
            id: self.id.clone(),
            name: self.name.clone(),
            state: self.stack_state(),
            supervisor_pid: std::process::id(),
            started_at: self.started_at.clone(),
            services: self.statuses(self.service_names()),
        }
    }

    pub(crate) fn unknown_service(&self, names: &[String]) -> Option<StartFailure> {
        let unknown = names.iter().find(|name| !self.slots.contains_key(*name))?;
        Some(StartFailure {
            kind: ErrorKind::UnknownService,
            service: Some(unknown.clone()),
            message: format!(
                "this stack has no service `{unknown}`; its services are {}",
                self.service_names().join(", ")
            ),
        })
    }

    pub(crate) async fn start(
        self: &Arc<Self>,
        names: &[String],
    ) -> Result<Vec<ServiceStatus>, StartFailure> {
        if let Some(failure) = self.unknown_service(names) {
            return Err(failure);
        }
        if self.is_shutting_down() {
            return Err(shutting_down());
        }
        let mut chosen = BTreeSet::new();
        let mut queue: Vec<(String, bool)> =
            names.iter().map(|name| (name.clone(), true)).collect();
        while let Some((name, named)) = queue.pop() {
            if chosen.contains(&name) {
                continue;
            }
            let Some(slot) = self.slots.get(&name) else {
                continue;
            };
            let needed = {
                let runtime = slot.runtime.lock().unwrap();
                !runtime.active && (named || !runtime.completed)
            };
            if !needed {
                continue;
            }
            chosen.insert(name.clone());
            for dependency in slot.spec.after.keys() {
                queue.push((dependency.clone(), false));
            }
        }

        self.prepare(&chosen).await?;
        if self.is_shutting_down() {
            return Err(shutting_down());
        }

        let mut claimed = Vec::new();
        for name in &chosen {
            let slot = &self.slots[name];
            let mut claim = false;
            self.update(slot, |runtime| {
                if runtime.active {
                    return;
                }
                claim = true;
                runtime.active = true;
                runtime.state = ServiceState::Waiting;
                runtime.health = if slot.spec.health.is_some() {
                    HealthState::Pending
                } else {
                    HealthState::None
                };
                runtime.pid = None;
                runtime.restarts = 0;
                runtime.message = None;
                runtime.started = false;
                runtime.ready = false;
                runtime.completed = false;
            });
            if claim {
                claimed.push(slot.clone());
            }
        }
        for slot in claimed {
            let (stop, receiver) = watch::channel(false);
            let shared = self.clone();
            let task_slot = slot.clone();
            let task = tokio::spawn(async move {
                shared.run_session(&task_slot, receiver).await;
            });
            *slot.session.lock().unwrap() = Some(Session { stop, task });
        }

        let mut waited: BTreeSet<String> = names.iter().cloned().collect();
        waited.extend(chosen);
        self.await_ready(&waited).await?;
        Ok(self.statuses(waited))
    }

    async fn prepare(&self, chosen: &BTreeSet<String>) -> Result<(), StartFailure> {
        let mut by_driver: BTreeMap<&'static str, (Arc<dyn ServiceDriver>, Vec<&Slot>)> =
            BTreeMap::new();
        for name in chosen {
            let slot = &self.slots[name];
            by_driver
                .entry(slot.driver.name())
                .or_insert_with(|| (slot.driver.clone(), Vec::new()))
                .1
                .push(slot);
        }
        for (driver_name, (driver, slots)) in by_driver {
            let services: Vec<(&str, &ResolvedService)> = slots
                .iter()
                .map(|slot| (slot.name.as_str(), &slot.spec))
                .collect();
            let result = match driver.prepare(&services) {
                Ok(commands) => self.run_prepare_commands(driver_name, commands).await,
                Err(error) => Err(error.0),
            };
            if let Err(message) = result {
                for slot in &slots {
                    self.note(slot, &format!("preparing failed: {message}"));
                    self.update(slot, |runtime| {
                        if !runtime.active {
                            runtime.state = ServiceState::Failed;
                            runtime.message = Some(message.clone());
                        }
                    });
                }
                return Err(StartFailure {
                    kind: ErrorKind::ServiceFailed,
                    service: slots.first().map(|slot| slot.name.clone()),
                    message,
                });
            }
        }
        Ok(())
    }

    async fn run_prepare_commands(
        &self,
        driver: &str,
        commands: Vec<crate::drivers::LaunchCommand>,
    ) -> Result<(), String> {
        for command in commands {
            let shown = command.argv.join(" ");
            if command.argv.is_empty() {
                return Err(format!("the {driver} driver asked to run an empty command"));
            }
            self.diagnostics
                .log(&format!("{driver} driver: running `{shown}`"));
            let output = process::command(&command, true)
                .kill_on_drop(true)
                .output()
                .await
                .map_err(|error| format!("could not run `{shown}`: {error}"))?;
            let stderr = String::from_utf8_lossy(&output.stderr);
            if !stderr.trim().is_empty() {
                self.diagnostics.log(stderr.trim_end());
            }
            if !output.status.success() {
                let tail: Vec<&str> = stderr.lines().rev().take(10).collect();
                let tail: Vec<&str> = tail.into_iter().rev().collect();
                return Err(format!(
                    "`{shown}` {}{}{}",
                    process::describe_exit(output.status),
                    if tail.is_empty() { "" } else { ":\n" },
                    tail.join("\n")
                ));
            }
        }
        Ok(())
    }

    pub(crate) async fn await_ready(&self, names: &BTreeSet<String>) -> Result<(), StartFailure> {
        loop {
            let mut notified = pin!(self.changed.notified());
            notified.as_mut().enable();
            let mut pending = false;
            let mut failures = Vec::new();
            for name in names {
                let slot = &self.slots[name];
                let runtime = slot.runtime.lock().unwrap();
                if is_ready(slot, &runtime) {
                    continue;
                }
                if runtime.active {
                    pending = true;
                    continue;
                }
                failures.push((
                    runtime.state,
                    StartFailure {
                        kind: ErrorKind::ServiceFailed,
                        service: Some(name.clone()),
                        message: runtime
                            .message
                            .clone()
                            .unwrap_or_else(|| format!("service `{name}` is {}", runtime.state)),
                    },
                ));
            }
            if let Some(index) = failures
                .iter()
                .position(|(state, _)| *state == ServiceState::Failed)
                .or(if failures.is_empty() { None } else { Some(0) })
            {
                return Err(failures.swap_remove(index).1);
            }
            if !pending {
                return Ok(());
            }
            notified.await;
        }
    }

    pub(crate) async fn stop(self: &Arc<Self>, names: &[String]) -> Vec<ServiceStatus> {
        let set: BTreeSet<String> = names
            .iter()
            .filter(|name| self.slots.contains_key(*name))
            .cloned()
            .collect();
        let mut tasks = Vec::new();
        for name in &set {
            let dependents: Vec<String> = set
                .iter()
                .filter(|other| self.slots[*other].spec.after.contains_key(name))
                .cloned()
                .collect();
            let shared = self.clone();
            let name = name.clone();
            tasks.push(tokio::spawn(async move {
                shared.wait_inactive(&dependents).await;
                shared.stop_slot(&name).await;
            }));
        }
        for task in tasks {
            let _ = task.await;
        }
        self.statuses(set)
    }

    async fn wait_inactive(&self, names: &[String]) {
        loop {
            let mut notified = pin!(self.changed.notified());
            notified.as_mut().enable();
            let active = names
                .iter()
                .any(|name| self.slots[name].runtime.lock().unwrap().active);
            if !active {
                return;
            }
            notified.await;
        }
    }

    async fn stop_slot(&self, name: &str) {
        let slot = &self.slots[name];
        let session = slot.session.lock().unwrap().take();
        if let Some(session) = session {
            let _ = session.stop.send(true);
            let _ = session.task.await;
        }
        self.update(slot, |runtime| {
            runtime.active = false;
            runtime.pid = None;
            runtime.state = ServiceState::Stopped;
            runtime.message = None;
        });
    }

    pub(crate) async fn restart(
        self: &Arc<Self>,
        names: &[String],
    ) -> Result<Vec<ServiceStatus>, StartFailure> {
        if let Some(failure) = self.unknown_service(names) {
            return Err(failure);
        }
        if self.is_shutting_down() {
            return Err(shutting_down());
        }
        self.stop(names).await;
        self.start(names).await
    }

    pub(crate) async fn shutdown(self: &Arc<Self>) {
        if self.shutting_down.swap(true, Ordering::SeqCst) {
            let mut done = self.shutdown_done.subscribe();
            let _ = done.wait_for(|done| *done).await;
            return;
        }
        self.changed.notify_waiters();
        self.diagnostics.log("shutting down");
        let names = self.service_names();
        self.stop(&names).await;
        if let Err(error) = self.records.clear() {
            self.diagnostics
                .log(&format!("clearing the process records failed: {error}"));
        }
        self.diagnostics.log("every service has stopped");
        self.shutdown_done.send_replace(true);
    }

    async fn run_session(self: &Arc<Self>, slot: &Arc<Slot>, mut stop: watch::Receiver<bool>) {
        let (state, message) = self.session(slot, &mut stop).await;
        self.update(slot, |runtime| {
            runtime.active = false;
            runtime.pid = None;
            runtime.state = state;
            if message.is_some() || state != ServiceState::Stopped {
                runtime.message = message;
            }
            if state == ServiceState::Completed {
                runtime.completed = true;
            }
        });
    }

    async fn wait_for_dependencies(&self, slot: &Slot, stop: &mut watch::Receiver<bool>) -> Waited {
        loop {
            let mut notified = pin!(self.changed.notified());
            notified.as_mut().enable();
            let mut pending = false;
            for (dependency, condition) in &slot.spec.after {
                let Some(other) = self.slots.get(dependency) else {
                    return Waited::Blocked(format!(
                        "waits for `{dependency}`, which this stack does not run"
                    ));
                };
                let runtime = other.runtime.lock().unwrap();
                let met = match condition {
                    Condition::Started => runtime.started,
                    Condition::Healthy => runtime.ready,
                    Condition::Completed => runtime.completed,
                };
                if met {
                    continue;
                }
                if !runtime.active {
                    return Waited::Blocked(format!(
                        "waits for `{dependency}` to be {}, but `{dependency}` is {}",
                        condition_name(*condition),
                        runtime.state
                    ));
                }
                pending = true;
            }
            if !pending {
                return Waited::Ready;
            }
            tokio::select! {
                _ = notified => {}
                _ = stop.changed() => return Waited::Stop,
            }
        }
    }

    async fn session(
        self: &Arc<Self>,
        slot: &Arc<Slot>,
        stop: &mut watch::Receiver<bool>,
    ) -> (ServiceState, Option<String>) {
        match self.wait_for_dependencies(slot, stop).await {
            Waited::Ready => {}
            Waited::Stop => return (ServiceState::Stopped, None),
            Waited::Blocked(reason) => {
                self.note(slot, &format!("not started: {reason}"));
                return (ServiceState::Blocked, Some(reason));
            }
        }
        let is_task = slot.spec.kind == Kind::Task;
        let health = if is_task {
            None
        } else {
            slot.spec.health.clone()
        };
        let session_deadline = health
            .as_ref()
            .map(|health| Instant::now() + health.timeout());
        let mut backoff = Backoff::new();
        loop {
            let ready_before = slot.runtime.lock().unwrap().ready;
            let deadline = match (&health, ready_before) {
                (Some(health), true) => Some(Instant::now() + health.timeout()),
                _ => session_deadline,
            };
            let ran_at = Instant::now();
            let (end, status_text) =
                match self.run_once(slot, health.as_ref(), deadline, stop).await {
                    RunEnd::Stopped => return (ServiceState::Stopped, None),
                    RunEnd::Failed(reason) => return (ServiceState::Failed, Some(reason)),
                    RunEnd::Exited(status) => {
                        let text = match &status {
                            Ok(status) => process::describe_exit(*status),
                            Err(error) => format!("could not be waited for: {error}"),
                        };
                        (status, text)
                    }
                };
            let success = end.as_ref().is_ok_and(ExitStatus::success);
            let again = match slot.spec.restart {
                Restart::Always => !(is_task && success),
                Restart::OnFailure => !success,
                Restart::Never => false,
            };
            if !again {
                let ready = slot.runtime.lock().unwrap().ready;
                return match (is_task, success, ready) {
                    (true, true, _) => (ServiceState::Completed, None),
                    (true, false, _) => (
                        ServiceState::Failed,
                        Some(format!("the task {status_text}")),
                    ),
                    (false, _, true) => (
                        ServiceState::Exited,
                        Some(format!("the process {status_text}")),
                    ),
                    (false, _, false) => (
                        ServiceState::Failed,
                        Some(format!("the process {status_text} before it was ready")),
                    ),
                };
            }
            let delay = backoff.after_run(ran_at.elapsed());
            let message = format!(
                "the process {status_text}; restarting in {}",
                humantime::format_duration(delay)
            );
            self.note(slot, &message);
            self.update(slot, |runtime| {
                runtime.state = ServiceState::Restarting;
                runtime.message = Some(message.clone());
                if runtime.health != HealthState::None {
                    runtime.health = HealthState::Pending;
                }
            });
            tokio::select! {
                _ = sleep(delay) => {}
                _ = stop.changed() => return (ServiceState::Stopped, None),
            }
            self.update(slot, |runtime| runtime.restarts += 1);
        }
    }

    async fn run_once(
        self: &Arc<Self>,
        slot: &Arc<Slot>,
        health: Option<&stako_manifest::Health>,
        deadline: Option<Instant>,
        stop: &mut watch::Receiver<bool>,
    ) -> RunEnd {
        let launch = match slot.driver.launch(&slot.name, &slot.spec) {
            Ok(launch) => launch,
            Err(error) => return RunEnd::Failed(error.0),
        };
        let matcher = match health.map(|health| &health.check) {
            Some(Check::Log { pattern }) => match LogMatcher::new(pattern) {
                Ok(matcher) => Some(Arc::new(matcher)),
                Err(reason) => return RunEnd::Failed(reason),
            },
            _ => None,
        };
        let mut child = match process::spawn(&launch, true) {
            Ok(child) => child,
            Err(error) => {
                let reason = format!("could not start `{}`: {error}", launch.argv[0]);
                self.note(slot, &reason);
                return RunEnd::Failed(reason);
            }
        };
        let pid = child.id().unwrap_or_default();
        let pgid = pid as i32;
        match ProcessRecord::capture(&slot.name, pgid, pgid) {
            Ok(record) => {
                if let Err(error) = self.records.add(record) {
                    self.diagnostics
                        .log(&format!("saving the process records failed: {error}"));
                }
            }
            Err(error) => self.diagnostics.log(&format!(
                "recording process {pid} of service `{}` failed: {error}",
                slot.name
            )),
        }
        let readers = [
            child
                .stdout
                .take()
                .map(|out| self.spawn_reader(slot, out, matcher.clone())),
            child
                .stderr
                .take()
                .map(|err| self.spawn_reader(slot, err, matcher.clone())),
        ];
        let checking = health.is_some();
        let is_task = slot.spec.kind == Kind::Task;
        self.note(
            slot,
            &format!("started process {pid}: {}", launch.argv.join(" ")),
        );
        self.update(slot, |runtime| {
            runtime.pid = Some(pid);
            runtime.started = true;
            runtime.message = None;
            if checking {
                runtime.state = ServiceState::Starting;
                runtime.health = HealthState::Checking;
            } else if is_task {
                runtime.state = ServiceState::Starting;
            } else {
                runtime.state = ServiceState::Running;
                runtime.ready = true;
            }
        });

        let check = async {
            match (health, deadline) {
                (Some(health), Some(deadline)) => {
                    health::wait_healthy(
                        health,
                        &launch.env,
                        deadline,
                        matcher.as_ref().map(|matcher| matcher.subscribe()),
                    )
                    .await
                }
                _ => std::future::pending().await,
            }
        };
        let mut check = pin!(check);
        let mut checking = checking;
        let end = loop {
            tokio::select! {
                status = child.wait() => break RunEnd::Exited(status),
                result = &mut check, if checking => {
                    checking = false;
                    match result {
                        Ok(()) => {
                            self.note(slot, "health check passed");
                            self.update(slot, |runtime| {
                                runtime.state = ServiceState::Running;
                                runtime.health = HealthState::Passed;
                                runtime.ready = true;
                            });
                        }
                        Err(reason) => {
                            self.note(slot, &format!("health check failed: {reason}"));
                            self.update(slot, |runtime| runtime.health = HealthState::Failed);
                            self.stop_process(slot, &mut child, pgid).await;
                            break RunEnd::Failed(reason);
                        }
                    }
                }
                _ = stop.changed() => {
                    self.update(slot, |runtime| runtime.state = ServiceState::Stopping);
                    self.stop_process(slot, &mut child, pgid).await;
                    break RunEnd::Stopped;
                }
            }
        };
        let _ = process::signal_group(pgid, libc::SIGKILL);
        for reader in readers.into_iter().flatten() {
            let abort = reader.abort_handle();
            if timeout(READER_DRAIN, reader).await.is_err() {
                abort.abort();
            }
        }
        if let Err(error) = self.records.remove(pgid) {
            self.diagnostics
                .log(&format!("saving the process records failed: {error}"));
        }
        let exit = match &end {
            RunEnd::Exited(Ok(status)) => Some(*status),
            _ => child.try_wait().ok().flatten(),
        };
        if let Some(status) = exit {
            self.note(
                slot,
                &format!("process {pid} {}", process::describe_exit(status)),
            );
        }
        self.update(slot, |runtime| {
            runtime.pid = None;
            if let Some(status) = &exit {
                runtime.last_exit = Some(last_exit(status));
            }
        });
        end
    }

    async fn stop_process(&self, slot: &Slot, child: &mut Child, pgid: i32) {
        let grace = slot.spec.stop.timeout();
        let mut stopper = None;
        let wait_for = match slot.driver.stop(&slot.name, &slot.spec) {
            StopAction::Signal(signal) => {
                self.note(slot, &format!("stopping with {}", signal.name()));
                if let Err(error) = process::signal_group(pgid, process::signal_number(signal)) {
                    self.note(slot, &format!("sending {} failed: {error}", signal.name()));
                }
                grace
            }
            StopAction::Command(command) => {
                self.note(slot, &format!("stopping with `{}`", command.argv.join(" ")));
                match process::spawn(&command, false) {
                    Ok(process) => stopper = Some(process),
                    Err(error) => {
                        self.note(slot, &format!("could not run the stop command: {error}"));
                        let _ = process::signal_group(pgid, libc::SIGTERM);
                    }
                }
                grace + COMMAND_STOP_GRACE
            }
        };
        if timeout(wait_for, child.wait()).await.is_err() {
            self.note(
                slot,
                &format!(
                    "still running after {}; sending SIGKILL",
                    humantime::format_duration(wait_for)
                ),
            );
            let _ = process::signal_group(pgid, libc::SIGKILL);
            let _ = child.wait().await;
        }
        let _ = process::signal_group(pgid, libc::SIGKILL);
        if let Some(mut stopper) = stopper
            && timeout(COMMAND_STOP_GRACE, stopper.wait()).await.is_err()
        {
            if let Some(stopper_pid) = stopper.id() {
                let _ = process::signal_group(stopper_pid as i32, libc::SIGKILL);
            }
            let _ = stopper.wait().await;
        }
    }

    fn spawn_reader<R>(
        self: &Arc<Self>,
        slot: &Arc<Slot>,
        stream: R,
        matcher: Option<Arc<LogMatcher>>,
    ) -> JoinHandle<()>
    where
        R: AsyncRead + Unpin + Send + 'static,
    {
        let shared = self.clone();
        let slot = slot.clone();
        tokio::spawn(async move {
            let mut reader = BufReader::new(stream);
            let mut buffer = Vec::new();
            loop {
                buffer.clear();
                match reader.read_until(b'\n', &mut buffer).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        while matches!(buffer.last(), Some(b'\n' | b'\r')) {
                            buffer.pop();
                        }
                        let line = String::from_utf8_lossy(&buffer);
                        shared.write_log(&slot, &line, matcher.as_deref());
                    }
                }
            }
        })
    }
}

fn shutting_down() -> StartFailure {
    StartFailure {
        kind: ErrorKind::ShuttingDown,
        service: None,
        message: "the stack is shutting down".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_up_to_the_cap_and_resets_after_a_long_run() {
        let mut backoff = Backoff::new();
        let quick = Duration::from_millis(10);
        let delays: Vec<u64> = (0..7).map(|_| backoff.after_run(quick).as_secs()).collect();
        assert_eq!(delays, [1, 2, 4, 8, 16, 30, 30]);
        assert_eq!(backoff.after_run(MAX_BACKOFF).as_secs(), 1);
        assert_eq!(backoff.after_run(quick).as_secs(), 2);
    }
}
