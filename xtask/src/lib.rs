mod rust_allow;
mod rust_lexer;
mod shell_lexer;
mod toml_lexer;
mod yaml_lexer;

pub mod files;
pub mod scenarios;
pub mod strip;

pub const ALLOW_MARKER: &str = "stako-allow-comment";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    Rust,
    Toml,
    Yaml,
    Shell,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Comment {
    pub start: usize,
    pub end: usize,
    pub doc: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Found {
    pub comment: Comment,
    pub allowed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Position {
    pub line: usize,
    pub column: usize,
}

impl Language {
    pub fn detect(path: &str, contents: &str) -> Option<Language> {
        let name = path.rsplit('/').next().unwrap_or(path);
        match name.rsplit_once('.').map(|(_, extension)| extension) {
            Some("rs") => Some(Language::Rust),
            Some("toml") => Some(Language::Toml),
            Some("yml" | "yaml") => Some(Language::Yaml),
            Some("sh") => Some(Language::Shell),
            Some(_) => None,
            None if has_shell_shebang(contents) => Some(Language::Shell),
            None => None,
        }
    }
}

fn has_shell_shebang(contents: &str) -> bool {
    let Some(rest) = contents
        .lines()
        .next()
        .and_then(|line| line.strip_prefix("#!"))
    else {
        return false;
    };
    let mut words = rest.split_whitespace();
    let mut program = words.next().map(basename);
    if program == Some("env") {
        program = words.find(|word| !word.starts_with('-')).map(basename);
    }
    matches!(program, Some("sh" | "bash"))
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

pub fn find_comments(language: Language, src: &str) -> Vec<Found> {
    let comments = match language {
        Language::Rust => rust_lexer::comments(src),
        Language::Toml => toml_lexer::comments(src),
        Language::Yaml => yaml_lexer::comments(src),
        Language::Shell => shell_lexer::comments(src),
    };
    let allowed_docs = match language {
        Language::Rust if comments.iter().any(|comment| comment.doc) => {
            rust_allow::allowed_doc_starts(src)
        }
        _ => Default::default(),
    };
    let mut found = Vec::with_capacity(comments.len());
    let mut previous_was_marker = false;
    let mut previous_end = 0;
    for comment in comments {
        let text = &src[comment.start..comment.end];
        let follows_marker =
            previous_was_marker && src[previous_end..comment.start].trim().is_empty();
        let is_marker = text.contains(ALLOW_MARKER);
        let is_shebang = comment.start == 0 && language != Language::Rust && text.starts_with("#!");
        let is_allowed_doc = comment.doc && {
            let position = position(src, comment.start);
            allowed_docs.contains(&(position.line, position.column - 1))
        };
        found.push(Found {
            comment,
            allowed: follows_marker || is_marker || is_shebang || is_allowed_doc,
        });
        previous_was_marker = is_marker && !follows_marker;
        previous_end = comment.end;
    }
    found
}

pub fn position(src: &str, offset: usize) -> Position {
    let before = &src[..offset];
    let line_start = before.rfind('\n').map_or(0, |i| i + 1);
    Position {
        line: before.matches('\n').count() + 1,
        column: before[line_start..].chars().count() + 1,
    }
}

pub(crate) fn comment_end(bytes: &[u8], from: usize) -> usize {
    let end = line_end(bytes, from);
    if end > from && bytes[end - 1] == b'\r' {
        end - 1
    } else {
        end
    }
}

pub(crate) fn line_end(bytes: &[u8], from: usize) -> usize {
    bytes[from..]
        .iter()
        .position(|&b| b == b'\n')
        .map_or(bytes.len(), |offset| from + offset)
}

#[cfg(test)]
mod tests;
