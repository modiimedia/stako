use crate::Comment;

struct Heredoc {
    delimiter: String,
    strip_tabs: bool,
}

pub fn comments(src: &str) -> Vec<Comment> {
    let bytes = src.as_bytes();
    let mut found = Vec::new();
    let mut pending: Vec<Heredoc> = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        match b {
            b'\n' => {
                i += 1;
                for heredoc in pending.drain(..) {
                    i = heredoc_body_end(bytes, i, &heredoc);
                }
            }
            b'\\' => i += 2,
            b'\'' => i = until(bytes, i + 1, b'\'', false),
            b'"' => i = until(bytes, i + 1, b'"', true),
            b'$' => i = after_dollar(bytes, i),
            b'#' if i == 0 || matches!(bytes[i - 1], b' ' | b'\t' | b'\n') => {
                let end = crate::comment_end(bytes, i);
                found.push(Comment {
                    start: i,
                    end,
                    doc: false,
                });
                i = end;
            }
            b'<' if bytes[i..].starts_with(b"<<<") => i += 3,
            b'<' if bytes[i..].starts_with(b"<<") => {
                let (heredoc, next) = heredoc_start(bytes, i + 2);
                if let Some(heredoc) = heredoc {
                    pending.push(heredoc);
                }
                i = next;
            }
            _ => i += 1,
        }
    }
    found
}

fn until(bytes: &[u8], mut i: usize, close: u8, escapes: bool) -> usize {
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if escapes => i += 2,
            b if b == close => return i + 1,
            _ => i += 1,
        }
    }
    bytes.len()
}

fn after_dollar(bytes: &[u8], i: usize) -> usize {
    match bytes.get(i + 1) {
        Some(b'#') => i + 2,
        Some(b'\'') => until(bytes, i + 2, b'\'', true),
        Some(b'{') => {
            let mut depth = 0usize;
            let mut j = i + 1;
            while j < bytes.len() {
                match bytes[j] {
                    b'\\' => j += 1,
                    b'{' => depth += 1,
                    b'}' => {
                        depth -= 1;
                        if depth == 0 {
                            return j + 1;
                        }
                    }
                    _ => {}
                }
                j += 1;
            }
            bytes.len()
        }
        _ => i + 1,
    }
}

fn heredoc_start(bytes: &[u8], mut i: usize) -> (Option<Heredoc>, usize) {
    let strip_tabs = bytes.get(i) == Some(&b'-');
    if strip_tabs {
        i += 1;
    }
    while matches!(bytes.get(i), Some(b' ' | b'\t')) {
        i += 1;
    }
    let mut delimiter = Vec::new();
    while let Some(&b) = bytes.get(i) {
        match b {
            b'\'' | b'"' => {
                let end = until(bytes, i + 1, b, false);
                delimiter.extend_from_slice(&bytes[i + 1..end.saturating_sub(1).max(i + 1)]);
                i = end;
            }
            b'\\' => {
                if let Some(&escaped) = bytes.get(i + 1) {
                    delimiter.push(escaped);
                }
                i += 2;
            }
            b if b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.' => {
                delimiter.push(b);
                i += 1;
            }
            _ => break,
        }
    }
    let starts_like_word = delimiter
        .first()
        .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_');
    if !starts_like_word {
        return (None, i);
    }
    let delimiter = String::from_utf8_lossy(&delimiter).into_owned();
    (
        Some(Heredoc {
            delimiter,
            strip_tabs,
        }),
        i,
    )
}

fn heredoc_body_end(bytes: &[u8], mut line_start: usize, heredoc: &Heredoc) -> usize {
    while line_start < bytes.len() {
        let line_end = crate::line_end(bytes, line_start);
        let mut line = &bytes[line_start..line_end];
        if heredoc.strip_tabs {
            while let [b'\t', rest @ ..] = line {
                line = rest;
            }
        }
        let next = (line_end + 1).min(bytes.len());
        if line == heredoc.delimiter.as_bytes() {
            return next;
        }
        line_start = next;
    }
    bytes.len()
}
