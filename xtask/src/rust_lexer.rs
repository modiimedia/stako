use crate::Comment;

pub fn comments(src: &str) -> Vec<Comment> {
    let bytes = src.as_bytes();
    let mut found = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        match b {
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                let end = crate::comment_end(bytes, i);
                let doc = is_line_doc(&bytes[i..end]);
                found.push(Comment { start: i, end, doc });
                i = end;
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                let end = block_comment_end(bytes, i);
                let doc = is_block_doc(&bytes[i..end]);
                found.push(Comment { start: i, end, doc });
                i = end;
            }
            b'"' => i = string_end(bytes, i + 1),
            b'\'' => i = quote_end(src, i),
            b if is_ident_start(b) => i = after_ident(bytes, i),
            _ => i += 1,
        }
    }
    found
}

fn is_line_doc(text: &[u8]) -> bool {
    (text.starts_with(b"///") && !text.starts_with(b"////")) || text.starts_with(b"//!")
}

fn is_block_doc(text: &[u8]) -> bool {
    (text.starts_with(b"/**") && !text.starts_with(b"/***") && text != b"/**/")
        || text.starts_with(b"/*!")
}

fn block_comment_end(bytes: &[u8], from: usize) -> usize {
    let mut depth = 0usize;
    let mut i = from;
    while i < bytes.len() {
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
            depth += 1;
            i += 2;
        } else if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
            depth -= 1;
            i += 2;
            if depth == 0 {
                return i;
            }
        } else {
            i += 1;
        }
    }
    bytes.len()
}

fn string_end(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b'"' => return i + 1,
            _ => i += 1,
        }
    }
    bytes.len()
}

fn raw_string_end(bytes: &[u8], mut i: usize, hashes: usize) -> usize {
    while i < bytes.len() {
        if bytes[i] == b'"' && bytes[i + 1..].iter().take_while(|&&b| b == b'#').count() >= hashes {
            return i + 1 + hashes;
        }
        i += 1;
    }
    bytes.len()
}

fn quote_end(src: &str, start: usize) -> usize {
    let bytes = src.as_bytes();
    let after = start + 1;
    if bytes.get(after) == Some(&b'\\') {
        let mut i = after + 2;
        while i < bytes.len() && bytes[i] != b'\'' && bytes[i] != b'\n' {
            i += 1;
        }
        return (i + 1).min(bytes.len());
    }
    let Some(c) = src[after..].chars().next() else {
        return bytes.len();
    };
    let close = after + c.len_utf8();
    if c != '\'' && bytes.get(close) == Some(&b'\'') {
        close + 1
    } else {
        after
    }
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b >= 0x80
}

fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80
}

fn after_ident(bytes: &[u8], start: usize) -> usize {
    let mut i = start;
    while i < bytes.len() && is_ident_continue(bytes[i]) {
        i += 1;
    }
    let ident = &bytes[start..i];
    match (ident, bytes.get(i)) {
        (b"b" | b"c", Some(b'"')) => string_end(bytes, i + 1),
        (b"r" | b"br" | b"cr", Some(b'"' | b'#')) => {
            let hashes = bytes[i..].iter().take_while(|&&b| b == b'#').count();
            if bytes.get(i + hashes) == Some(&b'"') {
                raw_string_end(bytes, i + hashes + 1, hashes)
            } else {
                i
            }
        }
        _ => i,
    }
}
