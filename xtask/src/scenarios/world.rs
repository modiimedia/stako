use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use arri::Decode;
use stako_cli::output::{StackInfo, StackList, UpOutput};

pub type Result<T = ()> = std::result::Result<T, String>;

pub fn ensure(condition: bool, message: impl FnOnce() -> String) -> Result {
    if condition { Ok(()) } else { Err(message()) }
}

pub struct World {
    pub root: PathBuf,
    pub stako: PathBuf,
    pub home: PathBuf,
    pub scratch: PathBuf,
    pub copies_target: PathBuf,
    pub measurements: Vec<(String, String)>,
}

pub struct Ran {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl Ran {
    fn from_output(output: Output) -> Ran {
        Ran {
            code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
    }

    pub fn ok(self, what: &str) -> Result<Ran> {
        ensure(self.code == 0, || {
            format!(
                "`{what}` exited with {}\nstdout:\n{}\nstderr:\n{}",
                self.code,
                self.stdout.trim_end(),
                self.stderr.trim_end()
            )
        })?;
        Ok(self)
    }

    pub fn json<T: Decode>(&self, what: &str) -> Result<T> {
        arri::json::from_str(self.stdout.trim()).map_err(|error| {
            format!(
                "`{what}` printed JSON stako's types reject: {error:?}\n{}",
                self.stdout
            )
        })
    }
}

#[derive(Clone, Copy)]
pub enum Owner<'a> {
    Person,
    Named(&'a str),
}

impl World {
    pub fn shopfront(&self) -> PathBuf {
        self.root.join("examples/shopfront")
    }

    pub fn command(&self, owner: Owner<'_>, cwd: &Path, args: &[&str]) -> Command {
        let mut command = Command::new(&self.stako);
        command
            .args(args)
            .current_dir(cwd)
            .env("CARGO_TARGET_DIR", checkout_target(cwd))
            .env("STAKO_HOME", &self.home)
            .env_remove("STAKO_STACK")
            .env_remove("STAKO_STACK_ID")
            .env_remove("STAKO_STACK_DIR")
            .stdin(Stdio::null());
        match owner {
            Owner::Person => command.env_remove("STAKO_OWNER"),
            Owner::Named(name) => command.env("STAKO_OWNER", name),
        };
        command
    }

    pub fn stako_in(&self, owner: Owner<'_>, cwd: &Path, args: &[&str]) -> Result<Ran> {
        let output = self
            .command(owner, cwd, args)
            .output()
            .map_err(|error| format!("cannot run stako: {error}"))?;
        Ok(Ran::from_output(output))
    }

    pub fn stako(&self, owner: Owner<'_>, args: &[&str]) -> Result<Ran> {
        self.stako_in(owner, &self.shopfront(), args)
    }

    pub fn up_in(
        &self,
        owner: Owner<'_>,
        cwd: &Path,
        args: &[&str],
    ) -> Result<(UpOutput, Duration)> {
        let mut full = vec!["up", "--json"];
        full.extend_from_slice(args);
        let started = Instant::now();
        let ran = self.stako_in(owner, cwd, &full)?;
        let took = started.elapsed();
        let shown = format!("stako {}", full.join(" "));
        let up: UpOutput = ran.json(&shown)?;
        ensure(ran.code == 0 && up.failure.is_none(), || {
            format!(
                "`{shown}` failed ({}): {:?}\n{}",
                ran.code,
                up.failure,
                ran.stderr.trim_end()
            )
        })?;
        Ok((up, took))
    }

    pub fn up(&self, owner: Owner<'_>, args: &[&str]) -> Result<UpOutput> {
        Ok(self.up_in(owner, &self.shopfront(), args)?.0)
    }

    pub fn status(&self, stack: &str) -> Result<StackInfo> {
        let ran = self
            .stako(Owner::Person, &[stack, "status", "--json"])?
            .ok("stako status")?;
        ran.json("stako status --json")
    }

    pub fn list(&self) -> Result<Vec<StackInfo>> {
        let ran = self
            .stako(Owner::Person, &["ls", "--json"])?
            .ok("stako ls")?;
        Ok(ran.json::<StackList>("stako ls --json")?.stacks)
    }

    pub fn down(&self, owner: Owner<'_>, stack: &str) -> Result {
        self.stako(owner, &[stack, "down"])?
            .ok(&format!("stako {stack} down"))
            .map(drop)
    }

    pub fn record(&mut self, name: &str, value: String) {
        println!("    {name}: {value}");
        self.measurements.push((name.to_owned(), value));
    }

    pub fn remove_every_stack(&self) {
        let Ok(stacks) = self.list() else { return };
        for stack in stacks {
            let _ = self.stako(Owner::Person, &[&stack.name, "down", "--force"]);
        }
    }
}

pub fn checkout_target(dir: &Path) -> PathBuf {
    dir.ancestors()
        .find(|ancestor| ancestor.join("Cargo.lock").is_file())
        .unwrap_or(dir)
        .join("target")
}

pub fn spawn_capturing(mut command: Command) -> Result<Child> {
    command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("cannot start {:?}: {error}", command.get_program()))
}

pub fn wait_capturing(mut child: Child, limit: Duration) -> Result<Ran> {
    let mut stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");
    let out = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = stdout.read_to_string(&mut text);
        text
    });
    let err = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = stderr.read_to_string(&mut text);
        text
    });
    let deadline = Instant::now() + limit;
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|error| error.to_string())? {
            break status;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("still running after {limit:?}"));
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let stdout = join_before(out, deadline, "stdout")?;
    let stderr = join_before(err, deadline, "stderr")?;
    Ok(Ran {
        code: status.code().unwrap_or(-1),
        stdout,
        stderr,
    })
}

fn join_before(
    reader: std::thread::JoinHandle<String>,
    deadline: Instant,
    what: &str,
) -> Result<String> {
    while !reader.is_finished() {
        if Instant::now() > deadline {
            return Err(format!(
                "the command exited, but its {what} stayed open: something it started kept the pipe"
            ));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(reader.join().unwrap_or_default())
}

pub fn eventually(limit: Duration, mut condition: impl FnMut() -> Result<bool>) -> Result<bool> {
    let deadline = Instant::now() + limit;
    loop {
        if condition()? {
            return Ok(true);
        }
        if Instant::now() > deadline {
            return Ok(false);
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

pub fn run_tool<I, S>(program: &str, args: I) -> Result<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let output = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("cannot run {program}: {error}"))?;
    ensure(output.status.success(), || {
        format!(
            "{program} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )
    })?;
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

pub fn docker_lines(args: &[&str]) -> Result<BTreeSet<String>> {
    Ok(run_tool("docker", args)?
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect())
}

pub fn compose_containers(stack_id: &str) -> Result<BTreeSet<String>> {
    let filter = format!("label=com.docker.compose.project=stako-{stack_id}");
    docker_lines(&["ps", "-a", "-q", "--filter", &filter])
}

pub fn compose_volumes(stack_id: &str) -> Result<BTreeSet<String>> {
    let filter = format!("label=com.docker.compose.project=stako-{stack_id}");
    docker_lines(&["volume", "ls", "-q", "--filter", &filter])
}

pub fn compose_networks(stack_id: &str) -> Result<BTreeSet<String>> {
    let filter = format!("label=com.docker.compose.project=stako-{stack_id}");
    docker_lines(&["network", "ls", "-q", "--filter", &filter])
}

pub fn process_exists(pid: u32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

pub fn executable_of(pid: u32) -> Result<PathBuf> {
    if cfg!(target_os = "linux") {
        std::fs::read_link(format!("/proc/{pid}/exe"))
            .map_err(|error| format!("cannot read the executable of {pid}: {error}"))
    } else {
        let comm = run_tool("ps", ["-o", "comm=", "-p", &pid.to_string()])?;
        Ok(PathBuf::from(comm.trim()))
    }
}

pub fn resident_kib(pids: &[u32]) -> u64 {
    pids.iter()
        .filter_map(|pid| run_tool("ps", ["-o", "rss=", "-p", &pid.to_string()]).ok())
        .filter_map(|rss| rss.trim().parse::<u64>().ok())
        .sum()
}

pub fn container_memory_kib(stack_id: &str) -> Result<u64> {
    let ids = compose_containers(stack_id)?;
    if ids.is_empty() {
        return Ok(0);
    }
    let mut args = vec!["stats", "--no-stream", "--format", "{{.MemUsage}}"];
    args.extend(ids.iter().map(String::as_str));
    let mut total = 0;
    for line in docker_lines(&args)? {
        let used = line.split('/').next().unwrap_or_default().trim();
        total += parse_size_kib(used).unwrap_or(0);
    }
    Ok(total)
}

fn parse_size_kib(text: &str) -> Option<u64> {
    let split = text.find(|c: char| c.is_ascii_alphabetic())?;
    let (number, unit) = text.split_at(split);
    let number: f64 = number.trim().parse().ok()?;
    let factor = match unit.trim() {
        "B" => 1.0 / 1024.0,
        "KiB" | "kB" | "KB" => 1.0,
        "MiB" | "MB" => 1024.0,
        "GiB" | "GB" => 1024.0 * 1024.0,
        _ => return None,
    };
    Some((number * factor) as u64)
}

pub struct Http {
    pub status: u16,
    pub body: String,
}

pub fn http(base_url: &str, method: &str, path: &str, body: Option<&str>) -> Result<Http> {
    let authority = base_url
        .strip_prefix("http://")
        .and_then(|rest| rest.split('/').next())
        .ok_or_else(|| format!("not an http:// URL: {base_url}"))?;
    let failed = |error: std::io::Error| format!("{method} {base_url}{path}: {error}");
    let mut stream = TcpStream::connect(authority).map_err(failed)?;
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .map_err(failed)?;
    let body = body.unwrap_or_default();
    write!(
        stream,
        "{method} {path} HTTP/1.1\r\nHost: {authority}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .map_err(failed)?;
    let mut raw = String::new();
    stream.read_to_string(&mut raw).map_err(failed)?;
    let (head, rest) = raw
        .split_once("\r\n\r\n")
        .ok_or_else(|| format!("{method} {path}: incomplete response"))?;
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .ok_or_else(|| format!("{method} {path}: bad status line"))?;
    let chunked = head
        .lines()
        .any(|line| line.eq_ignore_ascii_case("transfer-encoding: chunked"));
    let body = if chunked {
        dechunk(rest)
    } else {
        rest.to_owned()
    };
    Ok(Http { status, body })
}

fn dechunk(mut rest: &str) -> String {
    let mut body = String::new();
    while let Some((size, after)) = rest.split_once("\r\n") {
        let Ok(size) = usize::from_str_radix(size.trim(), 16) else {
            break;
        };
        if size == 0 || after.len() < size {
            break;
        }
        body.push_str(&after[..size]);
        rest = after.get(size + 2..).unwrap_or_default();
    }
    body
}

pub fn copy_checkout(root: &Path, to: &Path, target: &Path) -> Result {
    let listing = Command::new("git")
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ])
        .current_dir(root)
        .output()
        .map_err(|error| format!("cannot run git: {error}"))?;
    ensure(listing.status.success(), || {
        "git ls-files failed".to_owned()
    })?;
    for name in listing
        .stdout
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
    {
        let name = String::from_utf8_lossy(name);
        let from = root.join(name.as_ref());
        if !from.is_file() {
            continue;
        }
        let target = to.join(name.as_ref());
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        if from.is_symlink() {
            let link = std::fs::read_link(&from).map_err(|error| error.to_string())?;
            std::os::unix::fs::symlink(link, &target).map_err(|error| error.to_string())?;
        } else {
            std::fs::copy(&from, &target)
                .map_err(|error| format!("cannot copy {}: {error}", from.display()))?;
            std::fs::File::options()
                .write(true)
                .open(&target)
                .and_then(|file| file.set_modified(std::time::SystemTime::now()))
                .map_err(|error| format!("cannot touch {}: {error}", target.display()))?;
        }
    }
    std::fs::create_dir_all(target).map_err(|error| error.to_string())?;
    std::os::unix::fs::symlink(target, to.join("target"))
        .map_err(|error| format!("cannot link the shared target directory: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn docker_sizes_are_read_in_kib() {
        assert_eq!(parse_size_kib("12.5MiB"), Some(12800));
        assert_eq!(parse_size_kib("1GiB"), Some(1048576));
        assert_eq!(parse_size_kib("512KiB"), Some(512));
        assert_eq!(parse_size_kib("0B"), Some(0));
        assert_eq!(parse_size_kib("lots"), None);
    }

    #[test]
    fn chunked_bodies_are_joined() {
        assert_eq!(dechunk("3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n"), "abcde");
    }
}
