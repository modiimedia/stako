use arri::PathSegment;

use crate::error::Problem;
use crate::yaml::{Node, NodeKind};

const TOP_LEVEL: &[&str] = &["version", "name", "compose", "services", "env", "profiles"];
const COMPOSE: &[&str] = &["file", "command"];
const SERVICE: &[&str] = &[
    "run", "compose", "kind", "cwd", "build", "artifact", "port", "ports", "url", "env", "after",
    "health", "restart", "stop", "platform",
];
const HEALTH: &[&str] = &["http", "tcp", "cmd", "log", "interval", "timeout"];
const HTTP: &[&str] = &["path", "url", "method", "headers", "body", "expect"];
const STOP: &[&str] = &["signal", "timeout"];
const PLATFORMS: &[&str] = &["macos", "linux"];
const PLATFORM_BLOCK: &[&str] = &["run", "cwd", "env"];

pub(crate) fn unknown_fields(root: &Node) -> Vec<Problem> {
    let mut walk = Walk {
        path: Vec::new(),
        problems: Vec::new(),
    };
    walk.fields(root, TOP_LEVEL, |walk, field, value| match field {
        "compose" => walk.fields(value, COMPOSE, |_, _, _| {}),
        "services" => walk.entries(value, |walk, service| walk.service(service)),
        _ => {}
    });
    walk.problems
}

struct Walk {
    path: Vec<PathSegment>,
    problems: Vec<Problem>,
}

impl Walk {
    fn entries(&mut self, node: &Node, mut visit: impl FnMut(&mut Walk, &Node)) {
        let NodeKind::Map(entries) = &node.kind else {
            return;
        };
        for entry in entries {
            self.path.push(PathSegment::Key(entry.key.clone()));
            visit(self, &entry.value);
            self.path.pop();
        }
    }

    fn fields(
        &mut self,
        node: &Node,
        known: &[&str],
        mut visit: impl FnMut(&mut Walk, &str, &Node),
    ) {
        let NodeKind::Map(entries) = &node.kind else {
            return;
        };
        for entry in entries {
            self.path.push(PathSegment::Key(entry.key.clone()));
            if known.contains(&entry.key.as_str()) {
                visit(self, &entry.key, &entry.value);
            } else {
                self.problems.push(Problem::at(
                    &self.path,
                    Some(entry.line),
                    unknown_message(&entry.key, known),
                ));
            }
            self.path.pop();
        }
    }

    fn service(&mut self, service: &Node) {
        self.fields(service, SERVICE, |walk, field, value| match field {
            "health" => walk.fields(value, HEALTH, |walk, field, value| {
                if field == "http" {
                    walk.fields(value, HTTP, |_, _, _| {});
                }
            }),
            "stop" => walk.fields(value, STOP, |_, _, _| {}),
            "platform" => walk.fields(value, PLATFORMS, |walk, _, block| {
                walk.fields(block, PLATFORM_BLOCK, |_, _, _| {});
            }),
            _ => {}
        });
    }
}

fn unknown_message(field: &str, known: &[&str]) -> String {
    if known == PLATFORMS {
        return format!("unknown platform `{field}`: platforms are `macos` and `linux`");
    }
    if known == PLATFORM_BLOCK {
        return format!(
            "unknown field `{field}`: a platform block may only set `run`, `cwd` and `env`"
        );
    }
    let list: Vec<String> = known.iter().map(|name| format!("`{name}`")).collect();
    format!(
        "unknown field `{field}`, expected one of {}",
        list.join(", ")
    )
}
