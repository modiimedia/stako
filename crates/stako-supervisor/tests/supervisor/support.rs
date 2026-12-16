use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use stako_manifest::{Manifest, Platform, StackFacts};
use stako_state::{NewStack, Paths, PortPlan, PortRange, SupervisorLock, create_stack};
use stako_supervisor::{
    Client, LogLimits, ServiceState, ServiceStatus, StackFile, StackStatus, StartupError,
    StartupEvent, StartupReader, SuperviseArgs, spawn_supervisor, stop_leftover_processes,
    supervise,
};

pub const HARNESS_ENV: &str = "STAKO_TEST_SUPERVISE";
pub const LOG_BYTES_ENV: &str = "STAKO_TEST_LOG_MAX_BYTES";

pub fn run_harness() {
    let Ok(id) = std::env::var(HARNESS_ENV) else {
        return;
    };
    let paths = Paths::from_env().expect("STAKO_HOME is set");
    let mut args = unsafe { SuperviseArgs::from_inherited_fds(paths, id) }.expect("inherited fds");
    if let Some(bytes) = std::env::var(LOG_BYTES_ENV)
        .ok()
        .and_then(|bytes| bytes.parse().ok())
    {
        args.log_limits = LogLimits {
            max_bytes: bytes,
            ..LogLimits::default()
        };
    }
    let code = match supervise(args) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("supervisor failed: {error}");
            1
        }
    };
    std::process::exit(code);
}

pub fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

pub fn eventually(timeout: Duration, mut condition: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if condition() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(50));
    }
}

pub fn process_exists(pid: i32) -> bool {
    unsafe { libc::kill(pid, 0) == 0 }
}

pub struct Fixture {
    _dir: tempfile::TempDir,
    pub paths: Paths,
    pub work: PathBuf,
    pub log_max_bytes: Option<u64>,
    pub start: Option<Vec<String>>,
    pub env: Vec<(String, String)>,
}

pub struct Prepared {
    pub id: String,
    pub lock: SupervisorLock,
}

impl Fixture {
    pub fn new() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("home");
        let work = dir.path().join("work");
        fs::create_dir_all(&work).unwrap();
        Fixture {
            paths: Paths::for_root(&root).unwrap(),
            work,
            _dir: dir,
            log_max_bytes: None,
            start: None,
            env: Vec::new(),
        }
    }

    pub fn file(&self, name: &str) -> PathBuf {
        self.work.join(name)
    }

    pub fn read(&self, name: &str) -> String {
        fs::read_to_string(self.file(name)).unwrap_or_default()
    }

    pub fn launch(&self, yaml: &str) -> Stack {
        self.launch_with(yaml, &BTreeMap::new())
    }

    pub fn launch_with(&self, yaml: &str, ports: &BTreeMap<(&str, &str), u16>) -> Stack {
        let prepared = self.prepare(yaml, ports);
        let process = spawn_supervisor(self.harness_command(&prepared.id), &prepared.lock).unwrap();
        drop(prepared.lock);
        Stack {
            paths: self.paths.clone(),
            id: prepared.id,
            child: Some(process.child),
            startup: Some(process.startup),
            events: Vec::new(),
        }
    }

    pub fn harness_command(&self, id: &str) -> Command {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "supervisor_harness",
                "--exact",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(HARNESS_ENV, id)
            .env("STAKO_HOME", self.paths.root())
            .current_dir(&self.work);
        command.envs(self.env.iter().map(|(key, value)| (key, value)));
        if let Some(bytes) = self.log_max_bytes {
            command.env(LOG_BYTES_ENV, bytes.to_string());
        }
        command
    }

    pub fn prepare(&self, yaml: &str, ports: &BTreeMap<(&str, &str), u16>) -> Prepared {
        let manifest_path = self.work.join("stako.yaml");
        fs::write(&manifest_path, yaml).unwrap();
        let manifest = Manifest::load(&manifest_path).unwrap_or_else(|error| panic!("{error}"));
        let plan = PortPlan::new(PortRange::new(20000, 32767).unwrap(), &[], None);
        let created = create_stack(
            &self.paths,
            &plan,
            NewStack {
                manifest_name: manifest.name().to_owned(),
                manifest_path: manifest_path.clone(),
                source_dir: self.work.clone(),
                owner: "tester".to_owned(),
                ..NewStack::default()
            },
        )
        .unwrap();
        let id = created.entry.id.clone();
        let name = created.entry.name.clone();
        let facts = StackFacts {
            name: name.clone(),
            id: id.clone(),
            dir: self.paths.stack_dir(&id).unwrap(),
            manifest_dir: self.work.clone(),
            ports: manifest
                .port_requests()
                .iter()
                .map(|request| {
                    let port = ports
                        .get(&(request.service.as_str(), request.name.as_str()))
                        .copied()
                        .unwrap_or_else(free_port);
                    (request.key(), port)
                })
                .collect(),
            platform: Platform::current(),
            artifacts: BTreeMap::new(),
        };
        let selected = manifest.profile_services(None).unwrap();
        let resolved = manifest
            .resolve(&facts, &selected)
            .unwrap_or_else(|error| panic!("{error}"));
        let start = self
            .start
            .clone()
            .unwrap_or_else(|| selected.into_iter().collect());
        StackFile::new(&id, &name, resolved, start)
            .write(&self.paths)
            .unwrap();
        Prepared {
            id,
            lock: created.lock,
        }
    }
}

pub struct Stack {
    pub paths: Paths,
    pub id: String,
    pub child: Option<Child>,
    pub startup: Option<StartupReader>,
    pub events: Vec<StartupEvent>,
}

impl Stack {
    pub fn wait_ready(&mut self) -> Result<(), StartupError> {
        let mut startup = self.startup.take().expect("startup was already read");
        let mut events = Vec::new();
        let result = startup.wait_until_ready(|event| events.push(event.clone()));
        self.events = events;
        result
    }

    pub fn ready(&mut self) {
        if let Err(error) = self.wait_ready() {
            panic!(
                "the stack did not start: {error}\nevents: {:?}\nsupervisor.log:\n{}",
                self.events,
                self.supervisor_log()
            );
        }
    }

    pub fn supervisor_log(&self) -> String {
        fs::read_to_string(stako_supervisor::supervisor_log_path(&self.paths, &self.id).unwrap())
            .unwrap_or_default()
    }

    pub fn service_log(&self, service: &str) -> String {
        fs::read_to_string(stako_supervisor::log_path(&self.paths, &self.id, service).unwrap())
            .unwrap_or_default()
    }

    pub fn client(&self) -> Client {
        let client = Client::connect(&self.paths, &self.id).unwrap();
        client.set_timeout(Some(Duration::from_secs(60))).unwrap();
        client
    }

    pub fn status(&self) -> StackStatus {
        self.client().status().unwrap()
    }

    pub fn service(&self, name: &str) -> ServiceStatus {
        self.status()
            .services
            .into_iter()
            .find(|service| service.name == name)
            .unwrap()
    }

    pub fn wait_for_state(
        &self,
        name: &str,
        state: ServiceState,
        timeout: Duration,
    ) -> ServiceStatus {
        let mut last = None;
        let reached = eventually(timeout, || {
            let service = self.service(name);
            let done = service.state == state;
            last = Some(service);
            done
        });
        assert!(reached, "{name} never became {state}: {last:?}");
        last.unwrap()
    }

    pub fn supervisor_pid(&self) -> i32 {
        self.child.as_ref().unwrap().id() as i32
    }

    pub fn wait_exit(&mut self, timeout: Duration) -> Option<std::process::ExitStatus> {
        let child = self.child.as_mut()?;
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                self.child = None;
                return Some(status);
            }
            if Instant::now() >= deadline {
                return None;
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

    pub fn kill_supervisor(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for Stack {
    fn drop(&mut self) {
        self.kill_supervisor();
        let _ = stop_leftover_processes(&self.paths, &self.id, Duration::from_secs(1));
        if let Ok(socket) = self.paths.socket_path(&self.id) {
            let _ = fs::remove_file(socket);
        }
        let _ = fs::remove_dir(self.paths.socket_dir());
    }
}

pub struct ReservedPort {
    fd: std::os::fd::OwnedFd,
    pub port: u16,
}

impl ReservedPort {
    pub fn new() -> ReservedPort {
        use std::os::fd::FromRawFd;
        unsafe {
            let raw = libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0);
            assert!(raw >= 0);
            let fd = std::os::fd::OwnedFd::from_raw_fd(raw);
            let mut address: libc::sockaddr_in = std::mem::zeroed();
            address.sin_family = libc::AF_INET as libc::sa_family_t;
            address.sin_addr.s_addr = u32::from_ne_bytes([127, 0, 0, 1]);
            #[cfg(target_os = "macos")]
            {
                address.sin_len = std::mem::size_of::<libc::sockaddr_in>() as u8;
            }
            let size = std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t;
            assert_eq!(
                libc::bind(raw, &address as *const _ as *const libc::sockaddr, size),
                0
            );
            let mut bound: libc::sockaddr_in = std::mem::zeroed();
            let mut length = size;
            assert_eq!(
                libc::getsockname(
                    raw,
                    &mut bound as *mut _ as *mut libc::sockaddr,
                    &mut length
                ),
                0
            );
            ReservedPort {
                fd,
                port: u16::from_be(bound.sin_port),
            }
        }
    }

    pub fn listen(self) -> TcpListener {
        use std::os::fd::{AsRawFd, IntoRawFd};
        assert_eq!(unsafe { libc::listen(self.fd.as_raw_fd(), 16) }, 0);
        unsafe { std::os::fd::FromRawFd::from_raw_fd(self.fd.into_raw_fd()) }
    }
}

pub struct HttpServer {
    pub port: u16,
    pub requests: Arc<Mutex<Vec<String>>>,
}

pub enum Reply {
    Status(u16),
    Hang,
}

impl HttpServer {
    pub fn start(mut respond: impl FnMut(usize) -> Reply + Send + 'static) -> HttpServer {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = requests.clone();
        thread::spawn(move || {
            let mut held = Vec::new();
            for (index, stream) in listener.incoming().enumerate() {
                let Ok(mut stream) = stream else { return };
                let request = read_request(&mut stream);
                seen.lock().unwrap().push(request);
                match respond(index) {
                    Reply::Status(status) => {
                        let _ = write!(
                            stream,
                            "HTTP/1.1 {status} Whatever\r\nLocation: /login\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        );
                    }
                    Reply::Hang => held.push(stream),
                }
            }
        });
        HttpServer { port, requests }
    }
}

fn read_request(stream: &mut TcpStream) -> String {
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut text = String::new();
    let mut length = 0usize;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return text;
        }
        if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            length = value.trim().parse().unwrap_or(0);
        }
        text.push_str(&line);
        if line == "\r\n" {
            break;
        }
    }
    let mut body = vec![0u8; length];
    let _ = std::io::Read::read_exact(&mut reader, &mut body);
    text.push_str(&String::from_utf8_lossy(&body));
    text
}

pub fn lines(text: &str) -> Vec<&str> {
    text.lines().collect()
}
