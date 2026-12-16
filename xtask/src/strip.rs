use crate::Language;

pub fn strip(language: Language, src: &str) -> String {
    let found = crate::find_comments(language, src);
    remove(
        src,
        found
            .iter()
            .filter(|found| !found.allowed)
            .map(|f| f.comment),
    )
}

fn remove(src: &str, comments: impl Iterator<Item = crate::Comment>) -> String {
    let mut out = String::with_capacity(src.len());
    let mut touched = Vec::new();
    let mut copied_to = 0;
    for comment in comments {
        out.push_str(&src[copied_to..comment.start]);
        let before = src[..comment.start].chars().next_back();
        let after = src[comment.end..].chars().next();
        if before.is_some_and(|c| !c.is_whitespace()) && after.is_some_and(|c| !c.is_whitespace()) {
            out.push(' ');
        }
        touched.push(out.len());
        copied_to = comment.end;
    }
    out.push_str(&src[copied_to..]);
    if touched.is_empty() {
        return out;
    }
    tidy_lines(&out, &touched)
}

fn tidy_lines(text: &str, touched: &[usize]) -> String {
    let mut result = String::with_capacity(text.len());
    let mut touched = touched.iter().peekable();
    let mut line_start = 0;
    for line in text.split_inclusive('\n') {
        let line_end = line_start + line.len();
        let mut was_touched = false;
        while let Some(&&offset) = touched.peek() {
            if offset >= line_end && !(offset == text.len() && line_end == text.len()) {
                break;
            }
            was_touched = true;
            touched.next();
        }
        line_start = line_end;
        if !was_touched {
            result.push_str(line);
            continue;
        }
        let (content, ending) = split_ending(line);
        let content = content.trim_end_matches([' ', '\t']);
        if content.is_empty() {
            continue;
        }
        result.push_str(content);
        result.push_str(ending);
    }
    result
}

fn split_ending(line: &str) -> (&str, &str) {
    if let Some(content) = line.strip_suffix("\r\n") {
        (content, "\r\n")
    } else if let Some(content) = line.strip_suffix('\n') {
        (content, "\n")
    } else {
        (line, "")
    }
}
