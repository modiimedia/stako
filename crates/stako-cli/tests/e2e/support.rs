use std::ffi::OsStr;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use arri::Decode;
use stako_state::{Paths, Registry, StackEntry};
use stako_supervisor::{Client, stop_leftover_processes};

pub const LISTEN_ENV: &str = "STAKO_TEST_LISTEN";
pub const OWNER: &str = "tester";
const COMMAND_TIMEOUT: Duration = Duration::from_secs(60);
const POOL_SIZE: u16 = 500;
const POOL_BASE: u16 = 20000;
const POOL_SLOTS: u16 = 25;
const POOL_WAIT: Duration = Duration::from_secs(300);

static NEXT_POOL: AtomicU16 = AtomicU16::new(0);

pub struct PoolSlot {
    _lock: fs::File,
    pub range: (u16, u16),
}

pub fn claim_pool() -> PoolSlot {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("stako-e2e-pools");
    fs::create_dir_all(&dir).expect("the pool lock directory");
    let offset = NEXT_POOL.fetch_add(1, Ordering::SeqCst) + (std::process::id() % 997) as u16;
    let deadline = Instant::now() + POOL_WAIT;
    loop {
        for step in 0..POOL_SLOTS {
            let slot = (offset + step) % POOL_SLOTS;
            let lock = fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(dir.join(format!("{slot}.lock")))
                .expect("a pool lock file");
            if lock.try_lock().is_ok() {
                let start = POOL_BASE + slot * POOL_SIZE;
                return PoolSlot {
                    _lock: lock,
                    range: (start, start + POOL_SIZE - 1),
                };
            }
        }
        assert!(
            Instant::now() < deadline,
            "no test port pool came free within {POOL_WAIT:?}"
        );
        thread::sleep(Duration::from_millis(100));
    }
}

pub fn run_listener_harness() {
    let Ok(port) = std::env::var(LISTEN_ENV) else {
        return;
    };
    let listener = TcpListener::bind(("127.0.0.1", port.parse::<u16>().expect("a port")))
        .expect("the port is free");
    println!("listening on {port}");
    let _ = std::io::stdout().flush();
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        let port = port.clone();
        thread::spawn(move || answer(stream, &port));
    }
}

fn answer(mut stream: std::net::TcpStream, body: &str) {
    let mut reader = BufReader::new(stream.try_clone().expect("clone"));
    let mut line = String::new();
    while reader
        .read_line(&mut line)
        .map(|read| read > 2)
        .unwrap_or(false)
    {
        line.clear();
    }
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    if stream.write_all(response.as_bytes()).is_err() {
        return;
    }
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut rest = Vec::new();
    let _ = reader.read_to_end(&mut rest);
}

pub fn listener_command() -> String {
    let exe = std::env::current_exe().expect("the test binary");
    format!(
        "[{:?}, \"--exact\", \"listener_harness\", \"--nocapture\", \"--test-threads=1\"]",
        exe.to_string_lossy()
    )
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

#[derive(Debug)]
pub struct Output {
    pub status: ExitStatus,
    pub stdout: String,
    pub stderr: String,
}

impl Output {
    pub fn code(&self) -> i32 {
        self.status.code().unwrap_or(-1)
    }

    pub fn ok(&self) -> &Output {
        assert!(self.status.success(), "command failed: {self:#?}");
        self
    }

    pub fn json<T: Decode>(&self) -> T {
        arri::json::from_str(self.stdout.trim())
            .unwrap_or_else(|error| panic!("stdout is not the expected JSON: {error}\n{self:#?}"))
    }
}

pub struct KillOnDrop(pub Child);

impl KillOnDrop {
    pub fn pid(&self) -> i32 {
        i32::try_from(self.0.id()).expect("a pid")
    }

    pub fn wait_with_timeout(mut self, timeout: Duration) -> Output {
        let stdout = self.0.stdout.take();
        let stderr = self.0.stderr.take();
        let out = read_in_background(stdout);
        let err = read_in_background(stderr);
        let deadline = Instant::now() + timeout;
        let status = loop {
            if let Some(status) = self.0.try_wait().expect("waiting") {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = self.0.kill();
                let _ = self.0.wait();
                panic!(
                    "command did not finish within {timeout:?}\nstdout:\n{}\nstderr:\n{}",
                    out.recv_timeout(Duration::from_secs(1)).unwrap_or_default(),
                    err.recv_timeout(Duration::from_secs(1)).unwrap_or_default()
                );
            }
            thread::sleep(Duration::from_millis(20));
        };
        Output {
            status,
            stdout: out.recv().unwrap_or_default(),
            stderr: err.recv().unwrap_or_default(),
        }
    }
}

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn read_in_background(source: Option<impl Read + Send + 'static>) -> mpsc::Receiver<String> {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let mut text = String::new();
        if let Some(mut source) = source {
            let mut bytes = Vec::new();
            let _ = source.read_to_end(&mut bytes);
            text = String::from_utf8_lossy(&bytes).into_owned();
        }
        let _ = sender.send(text);
    });
    receiver
}

pub struct Fixture {
    _dir: tempfile::TempDir,
    _pool: PoolSlot,
    pub home: PathBuf,
    pub work: PathBuf,
    pub config: PathBuf,
    pub paths: Paths,
}

impl Fixture {
    pub fn new(manifest: &str) -> Fixture {
        let slot = claim_pool();
        let pool = slot.range;
        let dir = tempfile::tempdir().expect("a temporary directory");
        let home = dir.path().join("home");
        let work = dir.path().join("work");
        fs::create_dir_all(&work).expect("work dir");
        let config = dir.path().join("config.toml");
        fs::write(
            &config,
            format!("[ports]\npool = \"{}-{}\"\n", pool.0, pool.1),
        )
        .expect("config");
        fs::write(work.join("stako.yaml"), manifest).expect("manifest");
        let paths = Paths::for_root(&home).expect("paths");
        Fixture {
            _dir: dir,
            _pool: slot,
            home,
            work,
            config,
            paths,
        }
    }

    pub fn command(&self, args: &[&str]) -> Command {
        self.command_in(&self.work, args)
    }

    pub fn command_in(&self, cwd: &Path, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_stako"));
        command
            .args(args)
            .current_dir(cwd)
            .env("STAKO_HOME", &self.home)
            .env("STAKO_CONFIG", &self.config)
            .env("STAKO_OWNER", OWNER)
            .env_remove("STAKO_STACK")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        unsafe {
            command.pre_exec(|| {
                for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
                    libc::signal(signal, libc::SIG_DFL);
                }
                Ok(())
            });
        }
        command
    }

    pub fn spawn(&self, mut command: Command) -> KillOnDrop {
        KillOnDrop(command.spawn().expect("stako starts"))
    }

    pub fn output(&self, command: Command) -> Output {
        self.spawn(command).wait_with_timeout(COMMAND_TIMEOUT)
    }

    pub fn stako(&self, args: &[&str]) -> Output {
        self.output(self.command(args))
    }

    pub fn stako_with<K: AsRef<OsStr>, V: AsRef<OsStr>>(
        &self,
        args: &[&str],
        env: &[(K, V)],
    ) -> Output {
        let mut command = self.command(args);
        for (key, value) in env {
            command.env(key, value);
        }
        self.output(command)
    }

    pub fn up(&self, args: &[&str]) -> stako_cli::output::UpOutput {
        let mut all = vec!["up", "--json"];
        all.extend_from_slice(args);
        let output = self.stako(&all);
        output.ok();
        output.json()
    }

    pub fn registry(&self) -> Registry {
        Registry::load(&self.paths).expect("registry")
    }

    pub fn entry(&self, name: &str) -> Option<StackEntry> {
        self.registry().by_name(name).cloned()
    }

    pub fn wait_until_crashed(&self, id: &str) {
        assert!(
            eventually(Duration::from_secs(10), || {
                stako_state::is_crashed(&self.paths, id).unwrap_or(false)
            }),
            "stack {id} still looks alive"
        );
    }

    pub fn supervisor_pid(&self, id: &str) -> Option<i32> {
        let mut client = Client::connect(&self.paths, id).ok()?;
        client.set_timeout(Some(Duration::from_secs(5))).ok()?;
        client
            .status()
            .ok()
            .and_then(|status| i32::try_from(status.supervisor_pid).ok())
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for entry in self.registry().stacks {
            if let Some(pid) = self.supervisor_pid(&entry.id) {
                unsafe {
                    libc::kill(pid, libc::SIGKILL);
                }
                eventually(Duration::from_secs(5), || !process_exists(pid));
            }
            let _ = stop_leftover_processes(&self.paths, &entry.id, Duration::from_secs(2));
        }
        let _ = fs::remove_dir_all(self.paths.socket_dir());
    }
}
