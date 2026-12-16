use std::fs;

use regex::Regex;
use stako_supervisor::log_files;

use crate::support::Fixture;

#[test]
fn logs_are_timestamped_and_rotated() {
    let mut fixture = Fixture::new();
    fixture.log_max_bytes = Some(4000);
    let mut stack = fixture.launch(
        r#"
version: 1
name: spam
services:
  spam:
    kind: task
    run: [sh, -c, "i=0; while [ $i -lt 300 ]; do echo line-$i-xxxxxxxxxxxxxxxxxxxxxxxx; i=$((i+1)); done"]
"#,
    );
    stack.ready();
    let files = log_files(&stack.paths, &stack.id, "spam").unwrap();
    let names: Vec<String> = files
        .iter()
        .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, ["spam.log.2", "spam.log.1", "spam.log"]);
    let line = Regex::new(r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{3}Z .+$").unwrap();
    let mut all = String::new();
    for file in &files {
        let text = fs::read_to_string(file).unwrap();
        assert!(
            text.len() <= 4000,
            "{} is {} bytes",
            file.display(),
            text.len()
        );
        for entry in text.lines() {
            assert!(line.is_match(entry), "{entry:?}");
        }
        all.push_str(&text);
    }
    assert!(all.contains(" line-299-"));
    assert!(
        !all.contains(" line-0-"),
        "the oldest lines were rotated away"
    );
    let mut times: Vec<&str> = all.lines().map(|entry| &entry[..24]).collect();
    let sorted = {
        let mut sorted = times.clone();
        sorted.sort();
        sorted
    };
    assert_eq!(times, sorted);
    times.clear();
    assert!(stack.service_log("spam").contains("[stako] process "));
}

#[test]
fn overlong_output_lines_are_split() {
    let fixture = Fixture::new();
    let mut stack = fixture.launch(
        r#"
version: 1
name: wide
services:
  wide:
    kind: task
    run: [sh, -c, "head -c 150000 /dev/zero | tr '\\0' x; echo; echo after"]
"#,
    );
    stack.ready();
    let log = stack.service_log("wide");
    let mut xs = 0;
    for entry in log.lines() {
        assert!(
            entry.len() <= stako_supervisor::MAX_LOG_LINE + 25,
            "{}",
            entry.len()
        );
        let text = &entry[25..];
        if !text.starts_with(stako_supervisor::SUPERVISOR_LINE_PREFIX) {
            xs += text.bytes().filter(|byte| *byte == b'x').count();
        }
    }
    assert_eq!(xs, 150000);
    assert!(log.contains(" after\n"));
}
