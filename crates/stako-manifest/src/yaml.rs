use std::collections::{BTreeSet, HashMap};

use arri::PathSegment;
use saphyr::{MarkedYaml, ScalarStyle, YamlData, YamlLoader};
use saphyr_parser::{Parser, ScanError};

use crate::error::Problem;

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Node {
    pub line: usize,
    pub kind: NodeKind,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum NodeKind {
    Null,
    Scalar(String),
    List(Vec<Node>),
    Map(Vec<Entry>),
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Entry {
    pub key: String,
    pub line: usize,
    pub value: Node,
}

impl Node {
    pub(crate) fn describe(&self) -> &'static str {
        match self.kind {
            NodeKind::Null => "an empty value",
            NodeKind::Scalar(_) => "a single value",
            NodeKind::List(_) => "a list",
            NodeKind::Map(_) => "a map",
        }
    }
}

const STR_TAG_SUFFIX: &str = "str";
const NULL_SPELLINGS: &[&str] = &["", "~", "null", "Null", "NULL"];

pub(crate) fn parse(source: &str) -> Result<Node, Vec<Problem>> {
    let documents = match load(source, false) {
        Ok(documents) => documents,
        Err(error) if error.info().contains("duplicated key") => {
            return Err(vec![duplicate_key_problem(source, &error)]);
        }
        Err(error) => {
            return Err(vec![Problem::at_line(
                error.marker().line(),
                format!("invalid YAML: {}", error.info()),
            )]);
        }
    };
    let mut documents = documents.into_iter();
    let Some(root) = documents.next() else {
        return Err(vec![Problem::at_line(1, "the file is empty")]);
    };
    if let Some(second) = documents.next() {
        return Err(vec![Problem::at_line(
            second.span.start.line(),
            "a manifest is one YAML document, but this file has more than one",
        )]);
    }
    let mut problems = Vec::new();
    let node = convert(&root, &mut Vec::new(), &mut problems);
    if problems.is_empty() {
        Ok(node)
    } else {
        Err(problems)
    }
}

fn load(source: &str, allow_duplicate_keys: bool) -> Result<Vec<MarkedYaml<'_>>, ScanError> {
    let mut loader: YamlLoader<'_, MarkedYaml<'_>> = YamlLoader::default();
    loader.early_parse(false);
    loader.allow_duplicate_keys(allow_duplicate_keys);
    let mut parser = Parser::new_from_str(source);
    let parsed = parser.load(&mut loader, true);
    if let Some(error) = loader.error() {
        return Err(error.clone());
    }
    parsed?;
    Ok(loader.into_documents())
}

fn convert(
    yaml: &MarkedYaml<'_>,
    path: &mut Vec<PathSegment>,
    problems: &mut Vec<Problem>,
) -> Node {
    let line = yaml.span.start.line();
    let kind = match &yaml.data {
        YamlData::Representation(text, style, tag) => {
            let tagged_string = tag
                .as_ref()
                .is_some_and(|tag| tag.is_yaml_core_schema() && tag.suffix == STR_TAG_SUFFIX);
            if *style == ScalarStyle::Plain
                && !tagged_string
                && NULL_SPELLINGS.contains(&text.as_ref())
            {
                NodeKind::Null
            } else {
                NodeKind::Scalar(text.to_string())
            }
        }
        YamlData::Sequence(items) => NodeKind::List(
            items
                .iter()
                .enumerate()
                .map(|(position, item)| {
                    path.push(PathSegment::Index(position));
                    let node = convert(item, path, problems);
                    path.pop();
                    node
                })
                .collect(),
        ),
        YamlData::Mapping(mapping) => {
            let mut seen = BTreeSet::new();
            let mut entries = Vec::new();
            for (key, value) in mapping {
                let key_line = key.span.start.line();
                let key_text = match &key.data {
                    YamlData::Representation(text, _, _) => text.to_string(),
                    _ => {
                        problems.push(Problem::at(
                            path,
                            Some(key_line),
                            "keys must be plain text, not lists or maps",
                        ));
                        continue;
                    }
                };
                path.push(PathSegment::Key(key_text.clone()));
                if !seen.insert(key_text.clone()) {
                    problems.push(Problem::at(
                        path,
                        Some(key_line),
                        format!("duplicate key `{key_text}`"),
                    ));
                }
                let value = convert(value, path, problems);
                path.pop();
                entries.push(Entry {
                    key: key_text,
                    line: key_line,
                    value,
                });
            }
            NodeKind::Map(entries)
        }
        YamlData::Tagged(_, inner) => return convert(inner, path, problems),
        YamlData::Value(_) | YamlData::Alias(_) | YamlData::BadValue => NodeKind::Null,
    };
    Node { line, kind }
}

fn duplicate_key_problem(source: &str, error: &ScanError) -> Problem {
    let marker = error.marker();
    let key = key_text_at(source, marker.index());
    let mut path = load(source, true)
        .ok()
        .and_then(|documents| documents.into_iter().next())
        .map(|root| mapping_path_at(&root, marker.index()))
        .unwrap_or_default();
    path.push(PathSegment::Key(key.clone()));
    Problem::at(&path, Some(marker.line()), format!("duplicate key `{key}`"))
}

fn mapping_path_at(yaml: &MarkedYaml<'_>, index: usize) -> Vec<PathSegment> {
    let contains =
        |node: &MarkedYaml<'_>| node.span.start.index() <= index && index < node.span.end.index();
    match &yaml.data {
        YamlData::Mapping(mapping) => {
            for (key, value) in mapping {
                if let YamlData::Representation(text, _, _) = &key.data
                    && contains(value)
                    && matches!(value.data, YamlData::Mapping(_) | YamlData::Sequence(_))
                {
                    let mut path = vec![PathSegment::Key(text.to_string())];
                    path.extend(mapping_path_at(value, index));
                    return path;
                }
            }
            Vec::new()
        }
        YamlData::Sequence(items) => {
            for (position, item) in items.iter().enumerate() {
                if contains(item)
                    && matches!(item.data, YamlData::Mapping(_) | YamlData::Sequence(_))
                {
                    let mut path = vec![PathSegment::Index(position)];
                    path.extend(mapping_path_at(item, index));
                    return path;
                }
            }
            Vec::new()
        }
        YamlData::Tagged(_, inner) => mapping_path_at(inner, index),
        _ => Vec::new(),
    }
}

fn key_text_at(source: &str, char_index: usize) -> String {
    let rest: String = source.chars().skip(char_index).collect();
    let mut chars = rest.chars();
    match chars.next() {
        Some(quote @ ('"' | '\'')) => chars.take_while(|c| *c != quote).collect(),
        _ => rest
            .split([':', '\n', ',', '}'])
            .next()
            .unwrap_or_default()
            .trim()
            .to_owned(),
    }
}

pub(crate) fn display_path(path: &[PathSegment]) -> String {
    let mut text = String::new();
    for segment in path {
        match segment {
            PathSegment::Index(position) => text.push_str(&format!("[{position}]")),
            PathSegment::Key(key) => {
                if !text.is_empty() {
                    text.push('.');
                }
                if key.is_empty() || key.contains(['.', '[', ']', '"']) {
                    text.push_str(&format!("{key:?}"));
                } else {
                    text.push_str(key);
                }
            }
        }
    }
    text
}

#[derive(Debug, Default)]
pub(crate) struct LineIndex {
    lines: HashMap<String, usize>,
}

impl LineIndex {
    pub(crate) fn new(root: &Node) -> LineIndex {
        let mut index = LineIndex::default();
        index.record(&mut Vec::new(), root, root.line);
        index
    }

    fn record(&mut self, path: &mut Vec<PathSegment>, node: &Node, line: usize) {
        self.lines.insert(display_path(path), line);
        match &node.kind {
            NodeKind::Map(entries) => {
                for entry in entries {
                    path.push(PathSegment::Key(entry.key.clone()));
                    self.record(path, &entry.value, entry.line);
                    path.pop();
                }
            }
            NodeKind::List(items) => {
                for (position, item) in items.iter().enumerate() {
                    path.push(PathSegment::Index(position));
                    self.record(path, item, item.line);
                    path.pop();
                }
            }
            NodeKind::Null | NodeKind::Scalar(_) => {}
        }
    }

    pub(crate) fn line_of(&self, path: &str) -> Option<usize> {
        let mut current = path;
        loop {
            if let Some(line) = self.lines.get(current) {
                return Some(*line);
            }
            if current.is_empty() {
                return None;
            }
            current = &current[..current.rfind(['.', '[']).unwrap_or(0)];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root(source: &str) -> Node {
        parse(source).unwrap_or_else(|problems| panic!("{problems:?}"))
    }

    fn value<'a>(node: &'a Node, key: &str) -> &'a Node {
        match &node.kind {
            NodeKind::Map(entries) => &entries.iter().find(|entry| entry.key == key).unwrap().value,
            other => panic!("not a map: {other:?}"),
        }
    }

    #[test]
    fn plain_scalars_keep_their_text() {
        let node = root("a: y\nb: yes\nc: 0755\nd: 1.50\ne: 'quoted'\nf: \"x\"\ng: !!str 12\n");
        for (key, text) in [
            ("a", "y"),
            ("b", "yes"),
            ("c", "0755"),
            ("d", "1.50"),
            ("e", "quoted"),
            ("f", "x"),
            ("g", "12"),
        ] {
            assert_eq!(
                value(&node, key).kind,
                NodeKind::Scalar(text.to_owned()),
                "{key}"
            );
        }
    }

    #[test]
    fn null_spellings_are_null_unless_quoted() {
        let node = root("a:\nb: ~\nc: null\nd: NULL\ne: '~'\nf: \"null\"\n");
        for key in ["a", "b", "c", "d"] {
            assert_eq!(value(&node, key).kind, NodeKind::Null, "{key}");
        }
        assert_eq!(value(&node, "e").kind, NodeKind::Scalar("~".into()));
        assert_eq!(value(&node, "f").kind, NodeKind::Scalar("null".into()));
    }

    #[test]
    fn duplicate_keys_report_their_nested_path_and_line() {
        let problems = parse("a:\n  b:\n    - c: 1\n      c: 2\n").unwrap_err();
        assert_eq!(problems.len(), 1);
        assert_eq!(problems[0].path, "a.b[0].c");
        assert_eq!(problems[0].line, Some(4));
        assert!(problems[0].message.contains("duplicate key `c`"));
    }

    #[test]
    fn keys_that_differ_only_in_quoting_are_duplicates() {
        let problems = parse("services:\n  api: {}\n  'api': {}\n").unwrap_err();
        assert_eq!(problems[0].path, "services.api");
        assert_eq!(problems[0].line, Some(3));
    }

    #[test]
    fn multiple_documents_are_rejected() {
        let problems = parse("a: 1\n---\nb: 2\n").unwrap_err();
        assert!(problems[0].message.contains("more than one"));
    }

    #[test]
    fn empty_files_are_rejected() {
        assert!(parse("").unwrap_err()[0].message.contains("empty"));
    }

    #[test]
    fn syntax_errors_carry_a_line() {
        let problems = parse("a: 1\nb: [\n").unwrap_err();
        assert!(problems[0].line.is_some());
        assert!(problems[0].message.starts_with("invalid YAML"));
    }

    #[test]
    fn paths_quote_keys_that_would_be_ambiguous() {
        let path = [
            PathSegment::Key("services".into()),
            PathSegment::Key("a.b".into()),
            PathSegment::Index(2),
        ];
        assert_eq!(display_path(&path), "services.\"a.b\"[2]");
    }
}
