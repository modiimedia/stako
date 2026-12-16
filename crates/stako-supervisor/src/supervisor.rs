use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::Write;
use std::os::unix::process::ExitStatusExt;
use std::pin::pin;
use std::process::ExitStatus;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use stako_manifest::{Check, Condition, Health, Kind, ResolvedService, Restart};
use stako_state::{Paths, ProcessRecord, StackState};
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::process::Child;
use tokio::sync::{Notify, broadcast, watch};
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep, sleep_until, timeout};

use crate::drivers::{Drivers, LaunchCommand, ServiceDriver, StopAction};
use crate::health::{self, LogMatcher};
use crate::logs::{self, LogFile, LogLimits, SUPERVISOR_LINE_PREFIX};
use crate::process::{self, GroupKiller, Records};
use crate::protocol::{
    ErrorKind, HealthState, LastExit, LogLine, ServiceState, ServiceStatus, StackStatus,
};
use crate::stack_file::StackFile;
use crate::updates;

pub const MIN_BACKOFF: Duration = Duration::from_secs(1);
pub const MAX_BACKOFF: Duration = Duration::from_secs(30);
pub const COMMAND_STOP_GRACE: Duration = Duration::from_secs(5);
pub const STOP_COMMAND_DRAIN: Duration = Duration::from_secs(2);

enum StopRace {
    Exited,
    Finished(Option<std::process::Output>),
    TimedOut,
}
pub const MAX_LOG_LINE: usize = 64 * 1024;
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
        let time = logs::now();
        let mut file = self.file.lock().unwrap();
        for line in message.lines() {
            let _ = writeln!(file, "{time} {line}");
        }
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
    ever_ready: bool,
    completed: bool,
    active: bool,
}

type Gate = Option<Result<(), String>>;
type DriverGroup = (Arc<dyn ServiceDriver>, Vec<Arc<Slot>>);

pub(crate) struct Slot {
    name: String,
    spec: Mutex<Arc<ResolvedService>>,
    driver: Arc<dyn ServiceDriver>,
    runtime: Mutex<Runtime>,
    stop: Mutex<Option<Arc<watch::Sender<bool>>>>,
    lifecycle: tokio::sync::Mutex<()>,
    log: Mutex<LogFile>,
}

impl Slot {
    fn spec(&self) -> Arc<ResolvedService> {
        self.spec.lock().unwrap().clone()
    }

    fn initial_health(&self) -> HealthState {
        if self.spec().health.is_some() {
            HealthState::Pending
        } else {
            HealthState::None
        }
    }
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
    shutdown_requested: watch::Sender<bool>,
    shutdown_done: watch::Sender<bool>,
    prepare_lock: tokio::sync::Mutex<()>,
    started_at: String,
    env_remove: Vec<String>,
    paths: Paths,
    file: Mutex<StackFile>,
}

fn condition_name(condition: Condition) -> &'static str {
    match condition {
        Condition::Started => "started",
        Condition::Healthy => "healthy",
        Condition::Completed => "completed",
    }
}

fn is_ready(slot: &Slot, runtime: &Runtime) -> bool {
    match slot.spec().kind {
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

fn timed_out(health: &Health) -> String {
    format!(
        "the health check did not pass within {}",
        humantime::format_duration(health.timeout())
    )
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

type Outcome = (ServiceState, Option<String>);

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
                    spec: Mutex::new(Arc::new(spec.clone())),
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
                        ever_ready: false,
                        completed: false,
                        active: false,
                    }),
                    stop: Mutex::new(None),
                    lifecycle: tokio::sync::Mutex::new(()),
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
            shutdown_requested: watch::channel(false).0,
            shutdown_done: watch::channel(false).0,
            prepare_lock: tokio::sync::Mutex::new(()),
            started_at: since,
            env_remove: drivers.env_remove().to_vec(),
            paths: paths.clone(),
            file: Mutex::new(file.clone()),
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
        for line in message.lines() {
            self.write_log(slot, &format!("{SUPERVISOR_LINE_PREFIX}{line}"), None);
        }
    }

    pub(crate) fn service_status(&self, name: &str) -> Option<ServiceStatus> {
        let slot = self.slots.get(name)?;
        let runtime = slot.runtime.lock().unwrap().clone();
        Some(ServiceStatus {
            name: slot.name.clone(),
            kind: slot.spec().kind,
            driver: slot.driver.name().to_owned(),
            state: runtime.state,
            health: runtime.health,
            pid: runtime.pid,
            restarts: runtime.restarts,
            last_exit: runtime.last_exit,
            ports: slot.spec().ports.clone(),
            url: slot.spec().url.clone(),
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
                ServiceState::Starting if runtime.ever_ready => degraded = true,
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

    pub(crate) fn refuse(&self, names: &[String]) -> Option<StartFailure> {
        if let Some(failure) = self.unknown_service(names) {
            return Some(failure);
        }
        self.is_shutting_down().then(shutting_down)
    }

    fn closure(&self, names: &[String]) -> BTreeSet<String> {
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
            for dependency in slot.spec().after.keys() {
                queue.push((dependency.clone(), false));
            }
        }
        chosen
    }

    pub(crate) async fn start(
        self: &Arc<Self>,
        names: &[String],
    ) -> Result<Vec<ServiceStatus>, StartFailure> {
        if let Some(failure) = self.refuse(names) {
            return Err(failure);
        }
        let waited = self.launch_services(names, &BTreeSet::new()).await;
        self.await_ready(&waited).await?;
        Ok(self.statuses(waited))
    }

    async fn launch_services(
        self: &Arc<Self>,
        names: &[String],
        held: &BTreeSet<String>,
    ) -> BTreeSet<String> {
        let chosen = self.closure(names);

        let mut groups: BTreeMap<&'static str, DriverGroup> = BTreeMap::new();
        let mut gates: BTreeMap<&'static str, watch::Sender<Gate>> = BTreeMap::new();
        for name in &chosen {
            let slot = &self.slots[name];
            let _lifecycle = if held.contains(name) {
                None
            } else {
                Some(slot.lifecycle.lock().await)
            };
            if self.is_shutting_down() {
                break;
            }
            let mut claimed = false;
            self.update(slot, |runtime| {
                if runtime.active {
                    return;
                }
                claimed = true;
                runtime.active = true;
                runtime.state = ServiceState::Waiting;
                runtime.health = slot.initial_health();
                runtime.pid = None;
                runtime.restarts = 0;
                runtime.message = None;
                runtime.started = false;
                runtime.ready = false;
                runtime.ever_ready = false;
                runtime.completed = false;
            });
            if !claimed {
                continue;
            }
            let driver_name = slot.driver.name();
            let gate = gates
                .entry(driver_name)
                .or_insert_with(|| watch::channel(None).0)
                .subscribe();
            groups
                .entry(driver_name)
                .or_insert_with(|| (slot.driver.clone(), Vec::new()))
                .1
                .push(slot.clone());
            let (stop, receiver) = watch::channel(false);
            *slot.stop.lock().unwrap() = Some(Arc::new(stop));
            let shared = self.clone();
            let task_slot = slot.clone();
            tokio::spawn(async move {
                shared.run_session(&task_slot, receiver, gate).await;
            });
        }

        {
            let _prepare = self.prepare_lock.lock().await;
            for (driver_name, (driver, slots)) in groups {
                let result = if self.is_shutting_down() {
                    Err("the stack is shutting down".to_owned())
                } else {
                    self.prepare(driver_name, driver.as_ref(), &slots).await
                };
                if let Some(gate) = gates.get(driver_name) {
                    gate.send_replace(Some(result));
                }
            }
        }

        let mut waited: BTreeSet<String> = names.iter().cloned().collect();
        waited.extend(chosen);
        waited
    }

    fn scrubbed(&self, mut command: LaunchCommand) -> LaunchCommand {
        for key in &self.env_remove {
            if !command.env_remove.contains(key) {
                command.env_remove.push(key.clone());
            }
        }
        command
    }

    async fn prepare(
        &self,
        driver_name: &str,
        driver: &dyn ServiceDriver,
        slots: &[Arc<Slot>],
    ) -> Result<(), String> {
        let specs: Vec<Arc<ResolvedService>> = slots.iter().map(|slot| slot.spec()).collect();
        let services: Vec<(&str, &ResolvedService)> = slots
            .iter()
            .zip(&specs)
            .map(|(slot, spec)| (slot.name.as_str(), spec.as_ref()))
            .collect();
        let commands = driver.prepare(&services).map_err(|error| error.0)?;
        for command in commands {
            self.run_prepare_command(driver_name, self.scrubbed(command))
                .await?;
        }
        Ok(())
    }

    async fn run_prepare_command(
        &self,
        driver: &str,
        command: LaunchCommand,
    ) -> Result<(), String> {
        let shown = command.argv.join(" ");
        self.diagnostics
            .log(&format!("{driver} driver: running `{shown}`"));
        let child = process::spawn(&command, true)
            .map_err(|error| format!("could not run `{shown}`: {error}"))?;
        let _group = GroupKiller(child.id().map(|pid| pid as i32));
        let mut shutdown = self.shutdown_requested.subscribe();
        let output = tokio::select! {
            biased;
            _ = shutdown.wait_for(|requested| *requested) => {
                return Err(format!("`{shown}` was interrupted by shutdown"));
            }
            output = child.wait_with_output() => {
                output.map_err(|error| format!("waiting for `{shown}`: {error}"))?
            }
        };
        let stderr = String::from_utf8_lossy(&output.stderr);
        if !stderr.trim().is_empty() {
            self.diagnostics.log(stderr.trim_end());
        }
        if output.status.success() {
            return Ok(());
        }
        let mut tail: Vec<&str> = stderr.lines().rev().take(10).collect();
        tail.reverse();
        Err(format!(
            "`{shown}` {}{}{}",
            process::describe_exit(output.status),
            if tail.is_empty() { "" } else { ":\n" },
            tail.join("\n")
        ))
    }

    pub(crate) async fn await_ready(&self, names: &BTreeSet<String>) -> Result<(), StartFailure> {
        loop {
            let mut notified = pin!(self.changed.notified());
            notified.as_mut().enable();
            if self.is_shutting_down() {
                return Err(shutting_down());
            }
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

    fn dependents_within(&self, name: &str, set: &BTreeSet<String>) -> Vec<String> {
        let mut found = BTreeSet::new();
        let mut queue = vec![name.to_owned()];
        while let Some(current) = queue.pop() {
            for (other, slot) in &self.slots {
                if slot.spec().after.contains_key(&current) && found.insert(other.clone()) {
                    queue.push(other.clone());
                }
            }
        }
        found.intersection(set).cloned().collect()
    }

    pub(crate) async fn stop(self: &Arc<Self>, names: &[String]) -> Vec<ServiceStatus> {
        self.stop_holding(names, &BTreeSet::new()).await
    }

    async fn stop_holding(
        self: &Arc<Self>,
        names: &[String],
        held: &BTreeSet<String>,
    ) -> Vec<ServiceStatus> {
        let set: BTreeSet<String> = names
            .iter()
            .filter(|name| self.slots.contains_key(*name))
            .cloned()
            .collect();
        let mut tasks = Vec::new();
        for name in &set {
            let dependents = self.dependents_within(name, &set);
            let shared = self.clone();
            let name = name.clone();
            let locked_by_caller = held.contains(&name);
            tasks.push(tokio::spawn(async move {
                shared.wait_stopped(&dependents).await;
                if locked_by_caller {
                    shared.stop_slot_locked(&name).await;
                } else {
                    shared.stop_slot(&name).await;
                }
            }));
        }
        for task in tasks {
            let _ = task.await;
        }
        self.statuses(set)
    }

    async fn wait_until(&self, mut done: impl FnMut() -> bool) {
        loop {
            let mut notified = pin!(self.changed.notified());
            notified.as_mut().enable();
            if done() {
                return;
            }
            notified.await;
        }
    }

    async fn wait_stopped(&self, names: &[String]) {
        self.wait_until(|| {
            names.iter().all(|name| {
                let runtime = self.slots[name].runtime.lock().unwrap();
                !runtime.active && runtime.state == ServiceState::Stopped
            })
        })
        .await;
    }

    async fn stop_slot(&self, name: &str) {
        let _lifecycle = self.slots[name].lifecycle.lock().await;
        self.stop_slot_locked(name).await;
    }

    async fn stop_slot_locked(&self, name: &str) {
        let slot = &self.slots[name];
        let stop = slot.stop.lock().unwrap().clone();
        if let Some(stop) = stop {
            stop.send_replace(true);
        }
        self.wait_until(|| !slot.runtime.lock().unwrap().active)
            .await;
        self.update(slot, |runtime| {
            runtime.pid = None;
            runtime.state = ServiceState::Stopped;
            runtime.message = None;
            runtime.health = slot.initial_health();
            runtime.started = false;
            runtime.ready = false;
            runtime.ever_ready = false;
            runtime.completed = false;
        });
    }

    pub(crate) async fn restart(
        self: &Arc<Self>,
        names: &[String],
        updates: BTreeMap<String, ResolvedService>,
    ) -> Result<Vec<ServiceStatus>, StartFailure> {
        if let Some(failure) = self.refuse(names) {
            return Err(failure);
        }
        if updates.is_empty() {
            self.stop(names).await;
            return self.start(names).await;
        }
        self.check_updates(names, &updates)?;
        let held: BTreeSet<String> = updates.keys().cloned().collect();
        let mut guards = Vec::new();
        for name in &held {
            guards.push(self.slots[name].lifecycle.lock().await);
        }
        if self.is_shutting_down() {
            return Err(shutting_down());
        }
        self.stop_holding(names, &held).await;
        let saved = self.save_updates(&updates);
        if saved.is_ok() {
            for (name, update) in updates {
                let slot = &self.slots[&name];
                if let Some(artifact) = &update.artifact {
                    self.note(slot, &format!("now runs {artifact}"));
                }
                *slot.spec.lock().unwrap() = Arc::new(update);
            }
            self.diagnostics.log(&format!(
                "updated {} for restart",
                held.iter().cloned().collect::<Vec<_>>().join(", ")
            ));
        }
        let waited = self.launch_services(names, &held).await;
        drop(guards);
        let ready = self.await_ready(&waited).await;
        saved?;
        ready?;
        Ok(self.statuses(waited))
    }

    fn save_updates(
        &self,
        updates: &BTreeMap<String, ResolvedService>,
    ) -> Result<(), StartFailure> {
        let mut file = self.file.lock().unwrap();
        let mut next = file.clone();
        for (name, update) in updates {
            next.stack.services.insert(name.clone(), update.clone());
        }
        next.write(&self.paths).map_err(|error| StartFailure {
            kind: ErrorKind::ServiceFailed,
            service: None,
            message: format!(
                "saving the updated services failed, so they were restarted with their previous definitions: {error}"
            ),
        })?;
        *file = next;
        Ok(())
    }

    fn check_updates(
        &self,
        names: &[String],
        updates: &BTreeMap<String, ResolvedService>,
    ) -> Result<(), StartFailure> {
        let unknown: Vec<String> = updates.keys().cloned().collect();
        if let Some(failure) = self.unknown_service(&unknown) {
            return Err(failure);
        }
        for (name, update) in updates {
            let current = self.slots[name].spec();
            if let Err(message) = updates::check(names, name, &current, update) {
                return Err(StartFailure {
                    kind: ErrorKind::BadRequest,
                    service: Some(name.clone()),
                    message,
                });
            }
        }
        Ok(())
    }

    pub(crate) async fn shutdown(self: &Arc<Self>) {
        if self.shutting_down.swap(true, Ordering::SeqCst) {
            let mut done = self.shutdown_done.subscribe();
            let _ = done.wait_for(|done| *done).await;
            return;
        }
        self.shutdown_requested.send_replace(true);
        self.changed.notify_waiters();
        self.diagnostics.log("shutting down");
        let names = self.service_names();
        self.stop(&names).await;
        let _prepare = self.prepare_lock.lock().await;
        if let Err(error) = self.records.clear() {
            self.diagnostics
                .log(&format!("clearing the process records failed: {error}"));
        }
        self.diagnostics.log("every service has stopped");
        self.shutdown_done.send_replace(true);
    }

    async fn run_session(
        self: &Arc<Self>,
        slot: &Arc<Slot>,
        mut stop: watch::Receiver<bool>,
        gate: watch::Receiver<Gate>,
    ) {
        let (state, message) = self.session(slot, &mut stop, gate).await;
        self.update(slot, |runtime| {
            runtime.active = false;
            runtime.pid = None;
            runtime.started = false;
            runtime.ready = false;
            runtime.state = state;
            if message.is_some() || state != ServiceState::Stopped {
                runtime.message = message;
            }
            if state == ServiceState::Completed {
                runtime.completed = true;
            }
        });
    }

    async fn wait_for_gate(
        &self,
        slot: &Slot,
        stop: &mut watch::Receiver<bool>,
        mut gate: watch::Receiver<Gate>,
    ) -> Option<Outcome> {
        loop {
            if *stop.borrow() {
                return Some((ServiceState::Stopped, None));
            }
            let result = gate.borrow_and_update().clone();
            match result {
                Some(Ok(())) => return None,
                Some(Err(message)) => {
                    if self.is_shutting_down() {
                        return Some((ServiceState::Stopped, None));
                    }
                    self.note(slot, &format!("preparing failed: {message}"));
                    return Some((ServiceState::Failed, Some(message)));
                }
                None => {}
            }
            tokio::select! {
                biased;
                _ = stop.changed() => return Some((ServiceState::Stopped, None)),
                changed = gate.changed() => {
                    if changed.is_err() {
                        return Some((
                            ServiceState::Failed,
                            Some("preparing the service was interrupted".to_owned()),
                        ));
                    }
                }
            }
        }
    }

    async fn wait_for_dependencies(&self, slot: &Slot, stop: &mut watch::Receiver<bool>) -> Waited {
        loop {
            let mut notified = pin!(self.changed.notified());
            notified.as_mut().enable();
            if *stop.borrow() {
                return Waited::Stop;
            }
            let mut pending = false;
            let spec = slot.spec();
            for (dependency, condition) in &spec.after {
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
                biased;
                _ = stop.changed() => return Waited::Stop,
                _ = notified => {}
            }
        }
    }

    fn health_failed(&self, slot: &Slot, reason: String) -> Outcome {
        self.note(slot, &format!("health check failed: {reason}"));
        self.update(slot, |runtime| runtime.health = HealthState::Failed);
        (ServiceState::Failed, Some(reason))
    }

    async fn session(
        self: &Arc<Self>,
        slot: &Arc<Slot>,
        stop: &mut watch::Receiver<bool>,
        gate: watch::Receiver<Gate>,
    ) -> Outcome {
        if let Some(outcome) = self.wait_for_gate(slot, stop, gate).await {
            return outcome;
        }
        match self.wait_for_dependencies(slot, stop).await {
            Waited::Ready => {}
            Waited::Stop => return (ServiceState::Stopped, None),
            Waited::Blocked(reason) => {
                self.note(slot, &format!("not started: {reason}"));
                return (ServiceState::Blocked, Some(reason));
            }
        }
        let spec = slot.spec();
        let is_task = spec.kind == Kind::Task;
        let health = if is_task { None } else { spec.health.clone() };
        let session_deadline = health
            .as_ref()
            .map(|health| Instant::now() + health.timeout());
        let mut backoff = Backoff::new();
        loop {
            if *stop.borrow() {
                return (ServiceState::Stopped, None);
            }
            let ever_ready = slot.runtime.lock().unwrap().ever_ready;
            let deadline = match (&health, ever_ready) {
                (Some(health), true) => Some(Instant::now() + health.timeout()),
                _ => session_deadline,
            };
            let ran_at = Instant::now();
            let (end, status_text) = match self
                .run_once(slot, &spec, health.as_ref(), deadline, stop)
                .await
            {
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
            if *stop.borrow() {
                return (ServiceState::Stopped, None);
            }
            let success = end.as_ref().is_ok_and(ExitStatus::success);
            let again = match spec.restart {
                Restart::Always => !(is_task && success),
                Restart::OnFailure => !success,
                Restart::Never => false,
            };
            let ever_ready = slot.runtime.lock().unwrap().ever_ready;
            if !again {
                return match (is_task, success, ever_ready) {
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
            let readiness_deadline = match (&health, ever_ready) {
                (Some(health), false) => session_deadline.map(|deadline| (health, deadline)),
                _ => None,
            };
            if let Some((health, deadline)) = readiness_deadline
                && Instant::now() >= deadline
            {
                return self.health_failed(
                    slot,
                    format!("{}: the process {status_text}", timed_out(health)),
                );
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
            let give_up = readiness_deadline.map(|(_, deadline)| deadline);
            tokio::select! {
                biased;
                _ = stop.changed() => return (ServiceState::Stopped, None),
                _ = sleep_until(give_up.unwrap_or_else(Instant::now)), if give_up.is_some() => {
                    let health = readiness_deadline.map(|(health, _)| health).unwrap();
                    return self.health_failed(
                        slot,
                        format!("{}: the process {status_text}", timed_out(health)),
                    );
                }
                _ = sleep(delay) => {}
            }
            if *stop.borrow() {
                return (ServiceState::Stopped, None);
            }
            self.update(slot, |runtime| runtime.restarts += 1);
        }
    }

    async fn run_once(
        self: &Arc<Self>,
        slot: &Arc<Slot>,
        spec: &ResolvedService,
        health: Option<&Health>,
        deadline: Option<Instant>,
        stop: &mut watch::Receiver<bool>,
    ) -> RunEnd {
        let launch = match slot.driver.launch(&slot.name, spec) {
            Ok(launch) => self.scrubbed(launch),
            Err(error) => {
                self.note(slot, &format!("could not start: {}", error.0));
                return RunEnd::Failed(error.0);
            }
        };
        let matcher = match health.map(|health| &health.check) {
            Some(Check::Log { pattern }) => match LogMatcher::new(pattern) {
                Ok(matcher) => Some(Arc::new(matcher)),
                Err(reason) => {
                    self.note(slot, &format!("could not start: {reason}"));
                    return RunEnd::Failed(reason);
                }
            },
            _ => None,
        };
        if *stop.borrow() {
            return RunEnd::Stopped;
        }
        let shown = launch.argv.first().cloned().unwrap_or_default();
        let mut child = match process::spawn(&launch, true) {
            Ok(child) => child,
            Err(error) => {
                let reason = format!("could not start `{shown}`: {error}");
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
        let is_task = spec.kind == Kind::Task;
        self.note(
            slot,
            &format!("started process {pid}: {}", launch.argv.join(" ")),
        );
        self.update(slot, |runtime| {
            runtime.pid = Some(pid);
            runtime.started = true;
            runtime.ready = false;
            runtime.message = None;
            if checking {
                runtime.state = ServiceState::Starting;
                runtime.health = HealthState::Checking;
            } else if is_task {
                runtime.state = ServiceState::Starting;
            } else {
                runtime.state = ServiceState::Running;
                runtime.ready = true;
                runtime.ever_ready = true;
            }
        });

        let check = async {
            match (health, deadline) {
                (Some(health), Some(deadline)) => {
                    health::wait_healthy(
                        health,
                        &launch,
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
                biased;
                _ = stop.changed() => {
                    self.update(slot, |runtime| {
                        runtime.state = ServiceState::Stopping;
                        runtime.ready = false;
                    });
                    self.stop_process(slot, spec, &mut child, pgid).await;
                    break RunEnd::Stopped;
                }
                result = &mut check, if checking => {
                    checking = false;
                    match result {
                        Ok(()) => {
                            self.note(slot, "health check passed");
                            self.update(slot, |runtime| {
                                runtime.state = ServiceState::Running;
                                runtime.health = HealthState::Passed;
                                runtime.ready = true;
                                runtime.ever_ready = true;
                            });
                        }
                        Err(reason) => {
                            let outcome = self.health_failed(slot, reason);
                            self.stop_process(slot, spec, &mut child, pgid).await;
                            break RunEnd::Failed(outcome.1.unwrap_or_default());
                        }
                    }
                }
                status = child.wait() => break RunEnd::Exited(status),
            }
        };
        if matches!(end, RunEnd::Exited(_)) {
            let _ = process::signal_group(pgid, libc::SIGKILL);
        }
        self.update(slot, |runtime| {
            runtime.started = false;
            runtime.ready = false;
        });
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

    async fn stop_process(
        &self,
        slot: &Slot,
        spec: &ResolvedService,
        child: &mut Child,
        pgid: i32,
    ) {
        let grace = spec.stop.timeout();
        match slot.driver.stop(&slot.name, spec) {
            StopAction::Signal(signal) => {
                self.note(slot, &format!("stopping with {}", signal.name()));
                if let Err(error) = process::signal_group(pgid, process::signal_number(signal)) {
                    self.note(slot, &format!("sending {} failed: {error}", signal.name()));
                }
                self.wait_or_kill(slot, child, pgid, grace).await;
            }
            StopAction::Command(command) => {
                self.stop_with_command(slot, child, pgid, self.scrubbed(command), grace)
                    .await;
            }
        }
        let _ = process::signal_group(pgid, libc::SIGKILL);
    }

    async fn wait_or_kill(&self, slot: &Slot, child: &mut Child, pgid: i32, wait_for: Duration) {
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
    }

    async fn terminate(&self, slot: &Slot, child: &mut Child, pgid: i32, grace: Duration) {
        if let Err(error) = process::signal_group(pgid, libc::SIGTERM) {
            self.note(slot, &format!("sending SIGTERM failed: {error}"));
        }
        self.wait_or_kill(slot, child, pgid, grace).await;
    }

    async fn stop_with_command(
        &self,
        slot: &Slot,
        child: &mut Child,
        pgid: i32,
        command: LaunchCommand,
        grace: Duration,
    ) {
        let shown = command.argv.join(" ");
        self.note(slot, &format!("stopping with `{shown}`"));
        let stopper = match process::spawn(&command, true) {
            Ok(stopper) => stopper,
            Err(error) => {
                self.note(
                    slot,
                    &format!("could not run the stop command: {error}; sending SIGTERM"),
                );
                self.terminate(slot, child, pgid, grace).await;
                return;
            }
        };
        let _stopper_group = GroupKiller(stopper.id().map(|pid| pid as i32));
        let mut finished = tokio::spawn(stopper.wait_with_output());
        let deadline = Instant::now() + grace + COMMAND_STOP_GRACE;
        let raced = tokio::select! {
            biased;
            _ = child.wait() => StopRace::Exited,
            joined = &mut finished => StopRace::Finished(joined.ok().and_then(Result::ok)),
            _ = sleep_until(deadline) => StopRace::TimedOut,
        };
        match raced {
            StopRace::Exited => {
                if let Ok(joined) = timeout(COMMAND_STOP_GRACE, &mut finished).await {
                    if let Some(output) = joined.ok().and_then(Result::ok) {
                        self.note_stop_output(slot, &output);
                    }
                } else {
                    finished.abort();
                }
            }
            StopRace::Finished(None) => {
                self.note(
                    slot,
                    "the stop command could not be waited for; sending SIGTERM",
                );
                self.terminate(slot, child, pgid, grace).await;
            }
            StopRace::Finished(Some(output)) => {
                self.note_stop_output(slot, &output);
                if !output.status.success() {
                    self.note(
                        slot,
                        &format!(
                            "the stop command {}; sending SIGTERM",
                            process::describe_exit(output.status)
                        ),
                    );
                    self.terminate(slot, child, pgid, grace).await;
                } else if timeout(STOP_COMMAND_DRAIN, child.wait()).await.is_err() {
                    self.note(
                        slot,
                        &format!(
                            "still running {} after the stop command finished; sending SIGTERM",
                            humantime::format_duration(STOP_COMMAND_DRAIN)
                        ),
                    );
                    self.terminate(slot, child, pgid, grace).await;
                }
            }
            StopRace::TimedOut => {
                finished.abort();
                self.note(
                    slot,
                    &format!(
                        "still running after {}; sending SIGKILL",
                        humantime::format_duration(grace + COMMAND_STOP_GRACE)
                    ),
                );
                let _ = process::signal_group(pgid, libc::SIGKILL);
                let _ = child.wait().await;
            }
        }
    }

    fn note_stop_output(&self, slot: &Slot, output: &std::process::Output) {
        let tail = crate::drivers::output_tail(output);
        for line in tail.lines() {
            self.note(slot, &format!("stop command: {line}"));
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
            let mut line = Vec::new();
            let emit = |line: &mut Vec<u8>| {
                while matches!(line.last(), Some(b'\n' | b'\r')) {
                    line.pop();
                }
                let text = String::from_utf8_lossy(line);
                shared.write_log(&slot, &text, matcher.as_deref());
                line.clear();
            };
            loop {
                let available = match reader.fill_buf().await {
                    Ok([]) | Err(_) => break,
                    Ok(available) => available,
                };
                let room = MAX_LOG_LINE - line.len();
                match available.iter().take(room).position(|byte| *byte == b'\n') {
                    Some(end) => {
                        line.extend_from_slice(&available[..end]);
                        reader.consume(end + 1);
                        emit(&mut line);
                    }
                    None => {
                        let taken = available.len().min(room);
                        line.extend_from_slice(&available[..taken]);
                        reader.consume(taken);
                        if line.len() >= MAX_LOG_LINE {
                            emit(&mut line);
                        }
                    }
                }
            }
            if !line.is_empty() {
                emit(&mut line);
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
