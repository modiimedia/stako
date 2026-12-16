use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, BufRead, BufReader};
use std::path::Path;

use stako_state::Paths;
use stako_supervisor::{log_files, supervisor_log_path};

const TIMESTAMP_LEN: usize = 24;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub service: String,
    pub time: String,
    pub text: String,
}

pub fn split_line(line: &str) -> (&str, &str) {
    let bytes = line.as_bytes();
    if bytes.len() > TIMESTAMP_LEN
        && bytes[TIMESTAMP_LEN] == b' '
        && bytes[..4].iter().all(u8::is_ascii_digit)
        && line.is_char_boundary(TIMESTAMP_LEN)
    {
        (&line[..TIMESTAMP_LEN], &line[TIMESTAMP_LEN + 1..])
    } else if bytes.len() == TIMESTAMP_LEN && bytes[..4].iter().all(u8::is_ascii_digit) {
        (line, "")
    } else {
        ("", line)
    }
}

fn read_lines(path: &Path, mut each: impl FnMut(String)) -> io::Result<()> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    let mut reader = BufReader::new(file);
    let mut buffer = Vec::new();
    loop {
        buffer.clear();
        if reader.read_until(b'\n', &mut buffer)? == 0 {
            return Ok(());
        }
        if buffer.last() == Some(&b'\n') {
            buffer.pop();
        }
        each(String::from_utf8_lossy(&buffer).into_owned());
    }
}

pub fn service_entries(
    paths: &Paths,
    id: &str,
    service: &str,
    since: Option<&str>,
    limit: Option<usize>,
) -> io::Result<Vec<Entry>> {
    let mut kept: VecDeque<Entry> = VecDeque::new();
    let mut last_time = String::new();
    let files = log_files(paths, id, service).map_err(io::Error::other)?;
    for path in files {
        read_lines(&path, |line| {
            let (time, text) = split_line(&line);
            if !time.is_empty() {
                last_time = time.to_owned();
            }
            if since.is_some_and(|since| last_time.as_str() < since) {
                return;
            }
            if limit == Some(0) {
                return;
            }
            kept.push_back(Entry {
                service: service.to_owned(),
                time: last_time.clone(),
                text: text.to_owned(),
            });
            if limit.is_some_and(|limit| kept.len() > limit) {
                kept.pop_front();
            }
        })?;
    }
    Ok(kept.into())
}

pub fn merged_entries(
    paths: &Paths,
    id: &str,
    services: &[String],
    since: Option<&str>,
    limit: Option<usize>,
) -> io::Result<Vec<Entry>> {
    let mut all = Vec::new();
    for service in services {
        all.extend(service_entries(paths, id, service, since, limit)?);
    }
    all.sort_by(|a, b| a.time.cmp(&b.time));
    if let Some(limit) = limit
        && all.len() > limit
    {
        all.drain(..all.len() - limit);
    }
    Ok(all)
}

pub fn last_lines(paths: &Paths, id: &str, service: &str, count: usize) -> Vec<String> {
    service_entries(paths, id, service, None, Some(count))
        .map(|entries| {
            entries
                .into_iter()
                .map(|entry| format!("{} {}", entry.time, entry.text))
                .collect()
        })
        .unwrap_or_default()
}

pub fn last_supervisor_lines(paths: &Paths, id: &str, count: usize) -> Vec<String> {
    let Ok(path) = supervisor_log_path(paths, id) else {
        return Vec::new();
    };
    let mut kept = VecDeque::new();
    let _ = read_lines(&path, |line| {
        kept.push_back(line);
        if kept.len() > count {
            kept.pop_front();
        }
    });
    kept.into()
}

pub fn logged_services(paths: &Paths, id: &str) -> Vec<String> {
    let Ok(dir) = stako_supervisor::logs_dir(paths, id) else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut services: Vec<String> = entries
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let service = name.split_once(".log")?.0;
            Some(service.to_owned())
        })
        .collect();
    services.sort();
    services.dedup();
    services
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_split_at_the_timestamp() {
        assert_eq!(
            split_line("2026-12-16T12:00:00.123Z listening on 4000"),
            ("2026-12-16T12:00:00.123Z", "listening on 4000")
        );
        assert_eq!(
            split_line("2026-12-16T12:00:00.123Z"),
            ("2026-12-16T12:00:00.123Z", "")
        );
        assert_eq!(split_line("no time"), ("", "no time"));
    }
}
