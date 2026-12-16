use std::collections::{BTreeMap, VecDeque};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use stako_state::Paths;
use stako_supervisor::{log_files, log_path, supervisor_log_path};

const TIMESTAMP_LEN: usize = 24;
const CHUNK: u64 = 64 * 1024;
const TIMESTAMP_SHAPE: &[u8; TIMESTAMP_LEN] = b"dddd-dd-ddTdd:dd:dd.dddZ";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub service: String,
    pub time: String,
    pub text: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LastRead {
    pub time: String,
    pub texts: Vec<String>,
}

fn is_timestamp(bytes: &[u8]) -> bool {
    bytes.len() == TIMESTAMP_LEN
        && bytes
            .iter()
            .zip(TIMESTAMP_SHAPE)
            .all(|(byte, shape)| match shape {
                b'd' => byte.is_ascii_digit(),
                other => byte == other,
            })
}

pub fn split_line(line: &str) -> (&str, &str) {
    let bytes = line.as_bytes();
    if bytes.len() >= TIMESTAMP_LEN && is_timestamp(&bytes[..TIMESTAMP_LEN]) {
        match bytes.get(TIMESTAMP_LEN) {
            None => return (line, ""),
            Some(b' ') => return (&line[..TIMESTAMP_LEN], &line[TIMESTAMP_LEN + 1..]),
            Some(_) => {}
        }
    }
    ("", line)
}

fn identity(file: &File) -> io::Result<(u64, u64)> {
    let metadata = file.metadata()?;
    Ok((metadata.dev(), metadata.ino()))
}

fn open_existing(path: &Path) -> io::Result<Option<File>> {
    match File::open(path) {
        Ok(file) => Ok(Some(file)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub fn open_newest_first(paths: &Paths, id: &str, service: &str) -> io::Result<Vec<File>> {
    let mut opened: Vec<File> = Vec::new();
    let mut seen = Vec::new();
    let mut listed = log_files(paths, id, service).map_err(io::Error::other)?;
    listed.reverse();
    for path in listed {
        if let Some(file) = open_existing(&path)? {
            let key = identity(&file)?;
            if !seen.contains(&key) {
                seen.push(key);
                opened.push(file);
            }
        }
    }
    let current = log_path(paths, id, service).map_err(io::Error::other)?;
    if let Some(file) = open_existing(&current)? {
        let key = identity(&file)?;
        if !seen.contains(&key) {
            opened.insert(0, file);
        }
    }
    Ok(opened)
}

fn lines_backward(file: &mut File, mut each: impl FnMut(&[u8]) -> bool) -> io::Result<bool> {
    let length = file.seek(SeekFrom::End(0))?;
    let mut position = length;
    let mut carry: Vec<u8> = Vec::new();
    let mut at_end = true;
    while position > 0 {
        let size = CHUNK.min(position);
        position -= size;
        file.seek(SeekFrom::Start(position))?;
        let mut chunk = vec![0; usize::try_from(size).unwrap_or(usize::MAX)];
        match file.read_exact(&mut chunk) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(true),
            Err(error) => return Err(error),
        }
        chunk.extend_from_slice(&carry);
        let mut end = chunk.len();
        if at_end {
            at_end = false;
            if chunk.last() == Some(&b'\n') {
                end -= 1;
            }
        }
        while let Some(newline) = chunk[..end].iter().rposition(|byte| *byte == b'\n') {
            if !each(&chunk[newline + 1..end]) {
                return Ok(false);
            }
            end = newline;
        }
        chunk.truncate(end);
        carry = chunk;
    }
    if length > 0 {
        return Ok(each(&carry));
    }
    Ok(true)
}

pub fn service_entries(
    paths: &Paths,
    id: &str,
    service: &str,
    since: Option<&str>,
    limit: Option<usize>,
) -> io::Result<Vec<Entry>> {
    let mut newest_first: Vec<(Option<String>, String)> = Vec::new();
    if limit == Some(0) {
        return Ok(Vec::new());
    }
    for mut file in open_newest_first(paths, id, service)? {
        let more = lines_backward(&mut file, |bytes| {
            let line = String::from_utf8_lossy(bytes);
            let (time, text) = split_line(&line);
            if let Some(since) = since
                && !time.is_empty()
                && time < since
            {
                return false;
            }
            newest_first.push(((!time.is_empty()).then(|| time.to_owned()), text.to_owned()));
            limit.is_none_or(|limit| newest_first.len() < limit)
        })?;
        if !more {
            break;
        }
    }
    let mut entries = Vec::with_capacity(newest_first.len());
    let mut last_time = String::new();
    for (time, text) in newest_first.into_iter().rev() {
        if let Some(time) = time {
            last_time = time;
        }
        entries.push(Entry {
            service: service.to_owned(),
            time: last_time.clone(),
            text,
        });
    }
    Ok(entries)
}

fn last_read(entries: &[Entry]) -> Option<LastRead> {
    let last = entries.last()?;
    let texts = entries
        .iter()
        .rev()
        .take_while(|entry| entry.time == last.time)
        .map(|entry| entry.text.clone())
        .collect();
    Some(LastRead {
        time: last.time.clone(),
        texts,
    })
}

pub struct Merged {
    pub entries: Vec<Entry>,
    pub last_read: BTreeMap<String, LastRead>,
}

pub fn merged_entries(
    paths: &Paths,
    id: &str,
    services: &[String],
    since: Option<&str>,
    limit: Option<usize>,
) -> io::Result<Merged> {
    let mut all = Vec::new();
    let mut last = BTreeMap::new();
    for service in services {
        let entries = service_entries(paths, id, service, since, limit)?;
        if let Some(read) = last_read(&entries) {
            last.insert(service.clone(), read);
        }
        all.extend(entries);
    }
    all.sort_by(|a, b| a.time.cmp(&b.time));
    if let Some(limit) = limit
        && all.len() > limit
    {
        all.drain(..all.len() - limit);
    }
    Ok(Merged {
        entries: all,
        last_read: last,
    })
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
    let Ok(Some(mut file)) = open_existing(&path) else {
        return Vec::new();
    };
    let mut kept = VecDeque::new();
    let _ = lines_backward(&mut file, |line| {
        kept.push_front(String::from_utf8_lossy(line).into_owned());
        kept.len() < count
    });
    kept.into()
}

fn service_of_log(name: &str) -> Option<&str> {
    let (service, suffix) = name.split_once(".log")?;
    let rotated = suffix.is_empty()
        || suffix
            .strip_prefix('.')
            .is_some_and(|number| number.parse::<u32>().is_ok());
    (!service.is_empty() && rotated).then_some(service)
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
            service_of_log(&name).map(str::to_owned)
        })
        .collect();
    services.sort();
    services.dedup();
    services
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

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
        assert_eq!(
            split_line("2026 is a year and this line is long"),
            ("", "2026 is a year and this line is long")
        );
        assert_eq!(
            split_line("2026-12-16T12:00:00.123Zx"),
            ("", "2026-12-16T12:00:00.123Zx")
        );
    }

    #[test]
    fn log_names_are_matched_exactly() {
        assert_eq!(service_of_log("web.log"), Some("web"));
        assert_eq!(service_of_log("web.log.2"), Some("web"));
        assert_eq!(service_of_log(".log"), None);
        assert_eq!(service_of_log("web.log.bak"), None);
        assert_eq!(service_of_log("supervisor"), None);
    }

    fn backward(content: &[u8], chunk_stop: Option<usize>) -> Vec<String> {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(content).unwrap();
        let mut lines = Vec::new();
        lines_backward(&mut file, |line| {
            lines.push(String::from_utf8_lossy(line).into_owned());
            chunk_stop.is_none_or(|stop| lines.len() < stop)
        })
        .unwrap();
        lines
    }

    #[test]
    fn entries_are_read_across_rotated_files() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::for_root(dir.path()).unwrap();
        let logs = stako_supervisor::logs_dir(&paths, "ab12cd34").unwrap();
        std::fs::create_dir_all(&logs).unwrap();
        let line = |second: u32, text: &str| format!("2026-12-16T12:00:{second:02}.000Z {text}\n");
        let write = |name: &str, lines: &[String]| {
            std::fs::write(logs.join(name), lines.concat()).unwrap();
        };
        write("web.log.2", &[line(1, "one"), line(2, "two")]);
        write("web.log.1", &[line(3, "three"), "continued\n".to_owned()]);
        write("web.log", &[line(4, "four"), line(5, "five")]);
        let texts = |entries: Vec<Entry>| -> Vec<String> {
            entries.into_iter().map(|entry| entry.text).collect()
        };
        let all = service_entries(&paths, "ab12cd34", "web", None, None).unwrap();
        assert_eq!(all[3].time, "2026-12-16T12:00:03.000Z");
        assert_eq!(
            texts(all),
            ["one", "two", "three", "continued", "four", "five"]
        );
        let tail = service_entries(&paths, "ab12cd34", "web", None, Some(3)).unwrap();
        assert_eq!(texts(tail), ["continued", "four", "five"]);
        let since = service_entries(
            &paths,
            "ab12cd34",
            "web",
            Some("2026-12-16T12:00:02.500Z"),
            None,
        )
        .unwrap();
        assert_eq!(texts(since), ["three", "continued", "four", "five"]);
        assert_eq!(logged_services(&paths, "ab12cd34"), ["web"]);
    }

    #[test]
    fn lines_are_read_from_the_end() {
        assert_eq!(backward(b"a\n\nb\n", None), ["b", "", "a"]);
        assert_eq!(backward(b"a\nb", None), ["b", "a"]);
        assert_eq!(backward(b"\n", None), [""]);
        assert!(backward(b"", None).is_empty());
        assert_eq!(backward(b"a\nb\nc\n", Some(2)), ["c", "b"]);
        let long: Vec<u8> = (0..20_000)
            .flat_map(|n| format!("line {n}\n").into_bytes())
            .collect();
        let lines = backward(&long, None);
        assert_eq!(lines.len(), 20_000);
        assert_eq!(lines[0], "line 19999");
        assert_eq!(lines[19_999], "line 0");
    }
}
