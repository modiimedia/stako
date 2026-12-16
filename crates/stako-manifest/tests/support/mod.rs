#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use stako_manifest::{
    LoadError, Manifest, Platform, Problem, ResolvedService, ResolvedStack, StackFacts,
};

pub const MANIFEST_DIR: &str = "/work/project";

pub fn manifest_path() -> PathBuf {
    Path::new(MANIFEST_DIR).join("stako.yaml")
}

pub fn parse(yaml: &str) -> Result<Manifest, Vec<Problem>> {
    match Manifest::parse(yaml, &manifest_path()) {
        Ok(manifest) => Ok(manifest),
        Err(LoadError::Invalid { problems, .. }) => Err(problems),
        Err(other) => panic!("unexpected error: {other}"),
    }
}

pub fn valid(yaml: &str) -> Manifest {
    match parse(yaml) {
        Ok(manifest) => manifest,
        Err(problems) => panic!("expected a valid manifest, got:\n{}", render(&problems)),
    }
}

pub fn problems(yaml: &str) -> Vec<Problem> {
    match parse(yaml) {
        Ok(_) => panic!("expected the manifest to be invalid:\n{yaml}"),
        Err(problems) => problems,
    }
}

pub fn render(problems: &[Problem]) -> String {
    problems
        .iter()
        .map(|problem| format!("{:?}: {problem}", problem.line))
        .collect::<Vec<_>>()
        .join("\n")
}

#[track_caller]
pub fn assert_problem(yaml: &str, path: &str, fragment: &str) {
    let problems = problems(yaml);
    assert!(
        problems
            .iter()
            .any(|problem| problem.path == path && problem.message.contains(fragment)),
        "expected a problem at `{path}` containing `{fragment}`, got:\n{}",
        render(&problems)
    );
}

pub fn facts(manifest: &Manifest, platform: Platform) -> StackFacts {
    StackFacts {
        name: "test-stack".to_owned(),
        id: "ab12cd34".to_owned(),
        dir: PathBuf::from("/state/stacks/ab12cd34"),
        manifest_dir: PathBuf::from(MANIFEST_DIR),
        ports: manifest
            .port_requests()
            .iter()
            .enumerate()
            .map(|(position, request)| (request.key(), 20000 + position as u16))
            .collect(),
        platform,
        artifacts: BTreeMap::new(),
    }
}

pub fn resolve(yaml: &str) -> ResolvedStack {
    let manifest = valid(yaml);
    manifest
        .resolve(&facts(&manifest, Platform::Linux), &all_services(&manifest))
        .expect("the manifest should resolve")
}

pub fn service<'a>(stack: &'a ResolvedStack, name: &str) -> &'a ResolvedService {
    stack
        .services
        .get(name)
        .unwrap_or_else(|| panic!("no service `{name}`"))
}

pub fn manifest_with(services: &str) -> String {
    format!("version: 1\nname: test\nservices:\n{services}")
}

pub fn all_services(manifest: &Manifest) -> BTreeSet<String> {
    manifest.profile_services(None).unwrap()
}
