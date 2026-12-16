use std::fmt::Write as _;
use std::time::{Duration, SystemTime};

pub fn shell_quote(value: &str) -> String {
    let mut quoted = String::with_capacity(value.len() + 2);
    quoted.push('\'');
    for character in value.chars() {
        if character == '\'' {
            quoted.push_str("'\\''");
        } else {
            quoted.push(character);
        }
    }
    quoted.push('\'');
    quoted
}

pub fn short_duration(duration: Duration) -> String {
    let seconds = duration.as_secs();
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{}m", seconds / 60),
        3600..86400 => format!("{}h", seconds / 3600),
        _ => format!("{}d", seconds / 86400),
    }
}

pub fn age(since: Option<SystemTime>, now: SystemTime) -> String {
    match since {
        Some(time) => short_duration(now.duration_since(time).unwrap_or_default()),
        None => "?".to_owned(),
    }
}

pub fn ago(since: Option<SystemTime>, now: SystemTime) -> String {
    match since {
        Some(time) => {
            let elapsed = now.duration_since(time).unwrap_or_default();
            if elapsed < Duration::from_secs(30) {
                "now".to_owned()
            } else {
                format!("{} ago", short_duration(elapsed))
            }
        }
        None => "?".to_owned(),
    }
}

pub fn rfc3339(time: SystemTime) -> String {
    humantime::format_rfc3339_millis(time).to_string()
}

#[derive(Debug, Default)]
pub struct Table {
    rows: Vec<Vec<String>>,
}

impl Table {
    pub fn new<const N: usize>(header: [&str; N]) -> Table {
        Table {
            rows: vec![header.iter().map(|cell| (*cell).to_owned()).collect()],
        }
    }

    pub fn row(&mut self, cells: Vec<String>) {
        self.rows.push(cells);
    }

    pub fn render(&self) -> String {
        let columns = self.rows.iter().map(Vec::len).max().unwrap_or(0);
        let widths: Vec<usize> = (0..columns)
            .map(|column| {
                self.rows
                    .iter()
                    .filter_map(|row| row.get(column))
                    .map(|cell| cell.chars().count())
                    .max()
                    .unwrap_or(0)
            })
            .collect();
        let mut out = String::new();
        for row in &self.rows {
            let mut line = String::new();
            for (column, cell) in row.iter().enumerate() {
                if column + 1 == row.len() {
                    line.push_str(cell);
                } else {
                    let _ = write!(line, "{cell:<width$}   ", width = widths[column]);
                }
            }
            out.push_str(line.trim_end());
            out.push('\n');
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting_survives_any_text() {
        assert_eq!(shell_quote("plain"), "'plain'");
        assert_eq!(shell_quote(""), "''");
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
        assert_eq!(shell_quote("a b $HOME `x`"), "'a b $HOME `x`'");
    }

    #[test]
    fn durations_are_short() {
        assert_eq!(short_duration(Duration::from_secs(40)), "40s");
        assert_eq!(short_duration(Duration::from_secs(14 * 60 + 5)), "14m");
        assert_eq!(short_duration(Duration::from_secs(7200)), "2h");
        assert_eq!(short_duration(Duration::from_secs(3 * 86400)), "3d");
        let now = SystemTime::now();
        assert_eq!(ago(Some(now), now), "now");
        assert_eq!(ago(Some(now - Duration::from_secs(90)), now), "1m ago");
    }

    #[test]
    fn tables_align_columns() {
        let mut table = Table::new(["NAME", "STATE"]);
        table.row(vec!["a-long-name".to_owned(), "running".to_owned()]);
        assert_eq!(
            table.render(),
            "NAME          STATE\na-long-name   running\n"
        );
    }
}
