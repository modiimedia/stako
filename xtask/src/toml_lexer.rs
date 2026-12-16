use crate::Comment;

pub fn comments(src: &str) -> Vec<Comment> {
    let bytes = src.as_bytes();
    let mut found = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'#' => {
                let end = crate::comment_end(bytes, i);
                found.push(Comment {
                    start: i,
                    end,
                    doc: false,
                });
                i = end;
            }
            b'"' if bytes[i..].starts_with(b"\"\"\"") => {
                i = multiline_end(bytes, i + 3, b'"', true)
            }
            b'\'' if bytes[i..].starts_with(b"'''") => {
                i = multiline_end(bytes, i + 3, b'\'', false)
            }
            b'"' => i = single_line_end(bytes, i + 1, b'"', true),
            b'\'' => i = single_line_end(bytes, i + 1, b'\'', false),
            _ => i += 1,
        }
    }
    found
}

fn single_line_end(bytes: &[u8], mut i: usize, quote: u8, escapes: bool) -> usize {
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if escapes => i += 2,
            b'\n' => return i,
            b if b == quote => return i + 1,
            _ => i += 1,
        }
    }
    bytes.len()
}

fn multiline_end(bytes: &[u8], mut i: usize, quote: u8, escapes: bool) -> usize {
    let closing = [quote; 3];
    while i < bytes.len() {
        if escapes && bytes[i] == b'\\' {
            i += 2;
        } else if bytes[i..].starts_with(&closing) {
            let mut end = i + 3;
            while end < bytes.len() && bytes[end] == quote && end < i + 5 {
                end += 1;
            }
            return end;
        } else {
            i += 1;
        }
    }
    bytes.len()
}
