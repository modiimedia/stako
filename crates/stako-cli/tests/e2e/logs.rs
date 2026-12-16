use std::io::{BufRead, BufReader};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use stako_cli::output::LogOutput;

use crate::support::{Fixture, eventually};

const CHATTY: &str = r#"version: 1
name: chatty
services:
  counter:
    run: ["sh", "-c", "i=1; while [ $i -le 250 ]; do echo count $i; i=$((i+1)); done; echo counted; exec sleep 300"]
    health: { log: "counted" }
  other:
    run: ["sh", "-c", "echo other says hi; exec sleep 300"]
    health: { log: "says hi" }
"#;

fn lines(text: &str) -> Vec<&str> {
    text.lines().collect()
}

#[test]
fn logs_tail_all_and_merge() {
    let fixture = Fixture::new(CHATTY);
    fixture.up(&["--name", "chat"]);
    let default = fixture.stako(&["chat", "logs", "counter"]);
    default.ok();
    let default = lines(&default.stdout);
    assert_eq!(default.len(), 200);
    assert!(default[198].ends_with(" counted"), "{default:?}");
    assert!(
        default[199].ends_with(" [stako] health check passed"),
        "{default:?}"
    );

    let tail = fixture.stako(&["chat", "logs", "counter", "--tail", "3"]);
    let tail = lines(&tail.stdout);
    assert_eq!(tail.len(), 3);
    assert!(tail[0].ends_with(" count 250"), "{tail:?}");

    let all = fixture.stako(&["chat", "logs", "counter", "--all"]);
    let all = lines(&all.stdout);
    assert!(all.len() > 250, "{}", all.len());
    assert!(all.iter().any(|line| line.ends_with(" count 1")));

    let merged = fixture.stako(&["chat", "logs", "--all"]);
    merged.ok();
    assert!(
        merged.stdout.contains(" other    other says hi"),
        "{}",
        merged.stdout
    );
    assert!(
        merged.stdout.contains(" counter  count 7\n"),
        "{}",
        merged.stdout
    );
    let times: Vec<&str> = merged.stdout.lines().map(|line| &line[..24]).collect();
    let mut sorted = times.clone();
    sorted.sort();
    assert_eq!(times, sorted);

    let json = fixture.stako(&["chat", "logs", "other", "--json", "--tail", "1"]);
    let line: LogOutput = arri::json::from_str(json.stdout.trim()).unwrap();
    assert_eq!(line.service, "other");

    let unknown = fixture.stako(&["chat", "logs", "nope"]);
    assert_eq!(unknown.code(), 2);
    assert!(
        unknown.stderr.contains("counter, other"),
        "{}",
        unknown.stderr
    );
}

#[test]
fn logs_since_filters_by_time() {
    let fixture = Fixture::new(CHATTY);
    fixture.up(&["--name", "since"]);
    let recent = fixture.stako(&["since", "logs", "--since", "10m"]);
    recent.ok();
    assert!(recent.stdout.contains("other says hi"));
    thread::sleep(Duration::from_millis(1500));
    let none = fixture.stako(&["since", "logs", "--since", "1s", "--all"]);
    none.ok();
    assert_eq!(none.stdout, "", "{}", none.stdout);
    let invalid = fixture.stako(&["since", "logs", "--since", "yesterday-ish"]);
    assert_eq!(invalid.code(), 2);
    let past = fixture.stako(&["since", "logs", "--since", "2000-01-01T02:00:00+02:00"]);
    past.ok();
    assert!(past.stdout.contains("other says hi"), "{}", past.stdout);
    let future = fixture.stako(&["since", "logs", "--since", "2999-01-01T00:00:00Z", "--all"]);
    future.ok();
    assert_eq!(future.stdout, "");
}

#[test]
fn logs_of_a_crashed_stack_are_still_readable() {
    let fixture = Fixture::new(CHATTY);
    let up = fixture.up(&["--name", "broken"]);
    let supervisor = fixture.supervisor_pid(&up.id).expect("a supervisor");
    unsafe {
        libc::kill(supervisor, libc::SIGKILL);
    }
    fixture.wait_until_crashed(&up.id);
    let logs = fixture.stako(&["broken", "logs", "other"]);
    logs.ok();
    assert!(logs.stdout.contains("other says hi"), "{}", logs.stdout);
    let follow = fixture.stako(&["broken", "logs", "other", "-f"]);
    assert_eq!(follow.code(), 1, "{follow:#?}");
    assert!(follow.stdout.contains("other says hi"), "{}", follow.stdout);
    assert!(follow.stderr.contains("isn't running"), "{}", follow.stderr);
}

#[test]
fn logs_follow_streams_new_lines() {
    let manifest = r#"version: 1
name: ticker
services:
  ticker:
    run: ["sh", "-c", "echo ready; i=0; while true; do i=$((i+1)); echo tick $i; sleep 0.2; done"]
    health: { log: "ready" }
"#;
    let fixture = Fixture::new(manifest);
    fixture.up(&["--name", "tick"]);
    let mut follow =
        fixture.spawn(fixture.command(&["tick", "logs", "ticker", "-f", "--tail", "1"]));
    let stdout = follow.0.stdout.take().unwrap();
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if sender.send(line).is_err() {
                break;
            }
        }
    });
    let mut seen = Vec::new();
    assert!(eventually(Duration::from_secs(10), || {
        while let Ok(line) = receiver.try_recv() {
            if line.contains(" tick ") {
                seen.push(line);
            }
        }
        seen.len() >= 6
    }));
    let numbers: Vec<u32> = seen
        .iter()
        .filter_map(|line| line.rsplit_once("tick ").and_then(|(_, n)| n.parse().ok()))
        .collect();
    assert_eq!(numbers.len(), seen.len(), "{seen:?}");
    for pair in numbers.windows(2) {
        assert_eq!(pair[1], pair[0] + 1, "no gaps or repeats: {seen:?}");
    }
    fixture.stako(&["tick", "down"]).ok();
    let output = follow.wait_with_timeout(Duration::from_secs(20));
    assert!(output.status.success(), "{output:#?}");
}
