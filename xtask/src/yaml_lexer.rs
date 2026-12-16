use crate::Comment;

#[derive(Clone, Copy, PartialEq)]
enum Quote {
    None,
    Double,
    Single,
}

pub fn comments(src: &str) -> Vec<Comment> {
    let bytes = src.as_bytes();
    let mut found = Vec::new();
    let mut quote = Quote::None;
    let mut block_parent: Option<usize> = None;
    let mut line_start = 0;
    while line_start < bytes.len() {
        let line_end = crate::line_end(bytes, line_start);
        let content_end = crate::comment_end(bytes, line_start);
        let line = &bytes[line_start..content_end];
        if let Some(parent) = block_parent {
            if is_blank(line) || indent(line) > parent {
                line_start = line_end + 1;
                continue;
            }
            block_parent = None;
        }
        let mut comment_at = None;
        let mut i = 0;
        while i < line.len() {
            let b = line[i];
            match quote {
                Quote::Double => match b {
                    b'\\' => i += 1,
                    b'"' => quote = Quote::None,
                    _ => {}
                },
                Quote::Single => {
                    if b == b'\'' {
                        if line.get(i + 1) == Some(&b'\'') {
                            i += 1;
                        } else {
                            quote = Quote::None;
                        }
                    }
                }
                Quote::None => {
                    let after_space = i == 0 || matches!(line[i - 1], b' ' | b'\t');
                    if b == b'#' && after_space {
                        comment_at = Some(i);
                        break;
                    }
                    let opens = i == 0 || matches!(line[i - 1], b' ' | b'\t' | b'[' | b'{' | b',');
                    if opens && b == b'"' {
                        quote = Quote::Double;
                    } else if opens && b == b'\'' {
                        quote = Quote::Single;
                    }
                }
            }
            i += 1;
        }
        if let Some(offset) = comment_at {
            found.push(Comment {
                start: line_start + offset,
                end: content_end,
                doc: false,
            });
        }
        if quote == Quote::None {
            let code = &line[..comment_at.unwrap_or(line.len())];
            block_parent = block_scalar_parent(code);
        }
        line_start = line_end + 1;
    }
    found
}

fn is_blank(line: &[u8]) -> bool {
    line.iter().all(|b| b.is_ascii_whitespace())
}

fn indent(line: &[u8]) -> usize {
    line.iter().take_while(|&&b| b == b' ').count()
}

fn block_scalar_parent(code: &[u8]) -> Option<usize> {
    let text = std::str::from_utf8(code).ok()?;
    let mut tokens: Vec<(usize, &str)> = Vec::new();
    let mut offset = 0;
    for token in text.split([' ', '\t']) {
        if !token.is_empty() {
            tokens.push((offset, token));
        }
        offset += token.len() + 1;
    }
    let (_, last) = *tokens.last()?;
    let mut indicator = last.chars();
    if !matches!(indicator.next(), Some('|' | '>'))
        || !indicator.all(|c| c == '-' || c == '+' || c.is_ascii_digit())
    {
        return None;
    }
    let (before_at, before) = *tokens.get(tokens.len().checked_sub(2)?)?;
    if before == "-" {
        return Some(before_at);
    }
    if !before.ends_with(':') {
        return None;
    }
    let key_at = tokens
        .iter()
        .find(|(_, token)| *token != "-")
        .map_or(0, |(at, _)| *at);
    Some(key_at)
}
