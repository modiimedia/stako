use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Segment {
    Text(String),
    Ref(Reference),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Subject {
    This,
    Service(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Reference {
    Port { subject: Subject, port: String },
    Url(Subject),
    Artifact,
    Env(String),
    StackName,
    StackId,
    StackDir,
    ManifestDir,
}

pub(crate) const MAIN_PORT: &str = "main";

impl fmt::Display for Subject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Subject::This => f.write_str("self"),
            Subject::Service(name) => f.write_str(name),
        }
    }
}

impl fmt::Display for Reference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            Reference::Port { subject, port } if port == MAIN_PORT => format!("{subject}.port"),
            Reference::Port { subject, port } => format!("{subject}.ports.{port}"),
            Reference::Url(subject) => format!("{subject}.url"),
            Reference::Artifact => "self.artifact".to_owned(),
            Reference::Env(name) => format!("env.{name}"),
            Reference::StackName => "stack.name".to_owned(),
            Reference::StackId => "stack.id".to_owned(),
            Reference::StackDir => "stack.dir".to_owned(),
            Reference::ManifestDir => "manifest.dir".to_owned(),
        };
        write!(f, "{{{{ {text} }}}}")
    }
}

pub(crate) fn parse(text: &str) -> Result<Vec<Segment>, String> {
    let mut segments = Vec::new();
    let mut literal = String::new();
    let mut rest = text;
    while let Some(ch) = rest.chars().next() {
        if let Some(after) = rest.strip_prefix("\\{{") {
            literal.push_str("{{");
            rest = after;
        } else if let Some(after) = rest.strip_prefix("{{") {
            let end = after.find("}}").filter(|end| !after[..*end].contains("{{"));
            let Some(end) = end else {
                return Err(
                    "`{{` is never closed: close it with `}}`, or write `\\{{` for a literal `{{`"
                        .to_owned(),
                );
            };
            if !literal.is_empty() {
                segments.push(Segment::Text(std::mem::take(&mut literal)));
            }
            segments.push(Segment::Ref(parse_reference(after[..end].trim())?));
            rest = &after[end + 2..];
        } else {
            literal.push(ch);
            rest = &rest[ch.len_utf8()..];
        }
    }
    if !literal.is_empty() {
        segments.push(Segment::Text(literal));
    }
    Ok(segments)
}

pub(crate) fn has_references(segments: &[Segment]) -> bool {
    segments
        .iter()
        .any(|segment| matches!(segment, Segment::Ref(_)))
}

fn parse_reference(inner: &str) -> Result<Reference, String> {
    let unknown = || {
        format!(
            "unknown reference `{{{{ {inner} }}}}`: see the Templates section of the manifest docs for what can be referenced"
        )
    };
    if inner.is_empty() {
        return Err("empty template `{{ }}`: write `\\{{` for a literal `{{`".to_owned());
    }
    let parts: Vec<&str> = inner.split('.').collect();
    if parts
        .iter()
        .any(|part| part.is_empty() || part.contains(char::is_whitespace))
    {
        return Err(unknown());
    }
    let subject = |name: &str| {
        if name == "self" {
            Subject::This
        } else {
            Subject::Service(name.to_owned())
        }
    };
    let reference = match parts.as_slice() {
        ["env", name] => Reference::Env((*name).to_owned()),
        ["stack", "name"] => Reference::StackName,
        ["stack", "id"] => Reference::StackId,
        ["stack", "dir"] => Reference::StackDir,
        ["manifest", "dir"] => Reference::ManifestDir,
        ["env" | "stack" | "manifest", ..] => return Err(unknown()),
        ["self", "artifact"] => Reference::Artifact,
        [_, "artifact"] => {
            return Err(format!(
                "unknown reference `{{{{ {inner} }}}}`: a service can only reference its own artifact, as `{{{{ self.artifact }}}}`"
            ));
        }
        [service, "port"] => Reference::Port {
            subject: subject(service),
            port: MAIN_PORT.to_owned(),
        },
        [service, "ports", port] => Reference::Port {
            subject: subject(service),
            port: (*port).to_owned(),
        },
        [service, "url"] => Reference::Url(subject(service)),
        _ => return Err(unknown()),
    };
    Ok(reference)
}

const PLACEHOLDER_OPEN: char = '\u{E000}';
const PLACEHOLDER_CLOSE: char = '\u{E001}';

pub(crate) fn split_command_line(segments: &[Segment]) -> Result<Vec<Vec<Segment>>, String> {
    let mut line = String::new();
    let mut references = Vec::new();
    for segment in segments {
        match segment {
            Segment::Text(text) => {
                if text.contains([PLACEHOLDER_OPEN, PLACEHOLDER_CLOSE]) {
                    return Err("contains the reserved characters U+E000 or U+E001".to_owned());
                }
                line.push_str(text);
            }
            Segment::Ref(reference) => {
                line.push(PLACEHOLDER_OPEN);
                line.push_str(&references.len().to_string());
                line.push(PLACEHOLDER_CLOSE);
                references.push(reference.clone());
            }
        }
    }
    let words = shell_words::split(&line).map_err(|_| {
        "has a quote that is never closed: close it, or write the command as a list".to_owned()
    })?;
    if words.is_empty() {
        return Err("is empty".to_owned());
    }
    Ok(words
        .into_iter()
        .map(|word| restore_references(&word, &references))
        .collect())
}

fn restore_references(word: &str, references: &[Reference]) -> Vec<Segment> {
    let mut segments = Vec::new();
    let mut literal = String::new();
    let mut rest = word;
    while let Some(ch) = rest.chars().next() {
        rest = &rest[ch.len_utf8()..];
        if ch != PLACEHOLDER_OPEN {
            literal.push(ch);
            continue;
        }
        let end = rest.find(PLACEHOLDER_CLOSE).unwrap_or(rest.len());
        let index: usize = rest[..end].parse().unwrap_or(usize::MAX);
        if let Some(reference) = references.get(index) {
            if !literal.is_empty() {
                segments.push(Segment::Text(std::mem::take(&mut literal)));
            }
            segments.push(Segment::Ref(reference.clone()));
        }
        rest = rest.get(end + PLACEHOLDER_CLOSE.len_utf8()..).unwrap_or("");
    }
    if !literal.is_empty() || segments.is_empty() {
        segments.push(Segment::Text(literal));
    }
    segments
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(value: &str) -> Segment {
        Segment::Text(value.to_owned())
    }

    fn port(service: &str) -> Segment {
        Segment::Ref(Reference::Port {
            subject: Subject::Service(service.to_owned()),
            port: MAIN_PORT.to_owned(),
        })
    }

    #[test]
    fn plain_text_has_no_references() {
        assert_eq!(parse("hello").unwrap(), vec![text("hello")]);
        assert_eq!(parse("").unwrap(), vec![]);
    }

    #[test]
    fn spaces_inside_braces_are_optional() {
        for source in ["{{api.port}}", "{{ api.port }}", "{{   api.port\t}}"] {
            assert_eq!(parse(source).unwrap(), vec![port("api")], "{source}");
        }
    }

    #[test]
    fn references_mix_with_text() {
        assert_eq!(
            parse("http://127.0.0.1:{{ api.port }}/x").unwrap(),
            vec![text("http://127.0.0.1:"), port("api"), text("/x")]
        );
    }

    #[test]
    fn single_braces_are_plain_text() {
        let body = r#"{"query":"{ __typename }"}"#;
        assert_eq!(parse(body).unwrap(), vec![text(body)]);
    }

    #[test]
    fn json_bodies_can_hold_references() {
        assert_eq!(
            parse(r#"{"port":{{ api.port }}}"#).unwrap(),
            vec![text(r#"{"port":"#), port("api"), text("}")]
        );
    }

    #[test]
    fn backslash_escapes_double_braces() {
        assert_eq!(
            parse(r"\{{ api.port }}").unwrap(),
            vec![text("{{ api.port }}")]
        );
        assert_eq!(
            parse(r"a \{{ b {{ api.port }}").unwrap(),
            vec![text("a {{ b "), port("api")]
        );
    }

    #[test]
    fn other_backslashes_are_plain_text() {
        assert_eq!(parse(r"a\b \{ c").unwrap(), vec![text(r"a\b \{ c")]);
    }

    #[test]
    fn closing_braces_alone_are_plain_text() {
        assert_eq!(parse("a }} b").unwrap(), vec![text("a }} b")]);
    }

    #[test]
    fn unclosed_template_is_an_error() {
        let error = parse("x {{ api.port").unwrap_err();
        assert!(error.contains("never closed"), "{error}");
    }

    #[test]
    fn empty_template_is_an_error() {
        assert!(parse("{{ }}").unwrap_err().contains("empty template"));
    }

    #[test]
    fn every_reference_form_parses() {
        let cases = [
            ("self.port", "{{ self.port }}"),
            ("self.ports.http", "{{ self.ports.http }}"),
            ("self.url", "{{ self.url }}"),
            ("self.artifact", "{{ self.artifact }}"),
            ("api.port", "{{ api.port }}"),
            ("api.ports.admin", "{{ api.ports.admin }}"),
            ("api.url", "{{ api.url }}"),
            ("env.DATABASE_URL", "{{ env.DATABASE_URL }}"),
            ("stack.name", "{{ stack.name }}"),
            ("stack.id", "{{ stack.id }}"),
            ("stack.dir", "{{ stack.dir }}"),
            ("manifest.dir", "{{ manifest.dir }}"),
        ];
        for (inner, display) in cases {
            let segments = parse(&format!("{{{{{inner}}}}}")).unwrap();
            let [Segment::Ref(reference)] = segments.as_slice() else {
                panic!("{inner} did not parse to one reference");
            };
            assert_eq!(reference.to_string(), display);
        }
    }

    #[test]
    fn malformed_references_are_errors() {
        for inner in [
            "api",
            "api.ports",
            "api.port.x",
            "api.host",
            "env",
            "env.A.B",
            "stack.host",
            "manifest.path",
            "a..b",
            "api.artifact",
            "a b.port",
        ] {
            let source = format!("{{{{ {inner} }}}}");
            assert!(parse(&source).is_err(), "{inner} should be rejected");
        }
    }

    #[test]
    fn command_lines_split_with_quotes_and_keep_references_whole() {
        let segments = parse(r#"{{ self.port }} --name "a b" '{{ api.url }}/x' plain"#).unwrap();
        let words = split_command_line(&segments).unwrap();
        assert_eq!(words.len(), 5);
        assert_eq!(
            words[0],
            vec![Segment::Ref(Reference::Port {
                subject: Subject::This,
                port: MAIN_PORT.to_owned()
            })]
        );
        assert_eq!(words[1], vec![text("--name")]);
        assert_eq!(words[2], vec![text("a b")]);
        assert_eq!(
            words[3],
            vec![
                Segment::Ref(Reference::Url(Subject::Service("api".to_owned()))),
                text("/x")
            ]
        );
        assert_eq!(words[4], vec![text("plain")]);
    }

    #[test]
    fn command_lines_keep_empty_quoted_arguments() {
        let words = split_command_line(&parse(r#"echo """#).unwrap()).unwrap();
        assert_eq!(words, vec![vec![text("echo")], vec![text("")]]);
    }

    #[test]
    fn unbalanced_quotes_are_an_error() {
        let error = split_command_line(&parse("echo 'oops").unwrap()).unwrap_err();
        assert!(error.contains("never closed"), "{error}");
    }

    #[test]
    fn empty_command_lines_are_an_error() {
        assert_eq!(
            split_command_line(&parse("   ").unwrap()).unwrap_err(),
            "is empty"
        );
    }
}
