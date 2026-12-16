use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use stako_manifest::{Build, Manifest};
use stako_state::{Paths, pin_artifact, remove_artifact_copy, remove_old_copies};

use crate::environment::without_outside_stack;
use crate::error::{CliError, Result};

pub fn builds_for(manifest: &Manifest, services: &BTreeSet<String>) -> Vec<Build> {
    manifest
        .builds()
        .into_iter()
        .filter_map(|mut build| {
            build
                .targets
                .retain(|target| services.contains(&target.service));
            (!build.targets.is_empty()).then_some(build)
        })
        .collect()
}

pub fn artifact_sources(builds: &[Build]) -> BTreeMap<String, PathBuf> {
    builds
        .iter()
        .flat_map(|build| &build.targets)
        .filter_map(|target| Some((target.service.clone(), target.artifact.clone()?)))
        .collect()
}

pub fn shown(build: &Build) -> String {
    build.argv.join(" ")
}

pub fn run_builds(builds: &[Build]) -> Result<()> {
    for build in builds {
        run_build(build)?;
    }
    Ok(())
}

fn run_build(build: &Build) -> Result<()> {
    let shown = shown(build);
    let services: Vec<&str> = build
        .targets
        .iter()
        .map(|target| target.service.as_str())
        .collect();
    eprintln!("Building {}: {shown}", services.join(", "));
    let stdout = io::stderr()
        .as_fd()
        .try_clone_to_owned()
        .map_err(|error| CliError::failed(format!("running `{shown}`: {error}")))?;
    let mut command = Command::new(&build.argv[0]);
    command
        .args(&build.argv[1..])
        .current_dir(&build.cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::inherit());
    without_outside_stack(&mut command);
    let status = command.status().map_err(|error| {
        let reason = if error.kind() == io::ErrorKind::NotFound && !build.cwd.is_dir() {
            format!(
                "its directory {} does not exist; was the stack's source directory moved or deleted?",
                build.cwd.display()
            )
        } else if error.kind() == io::ErrorKind::NotFound {
            format!("`{}` was not found", build.argv[0])
        } else {
            error.to_string()
        };
        CliError::failed(format!(
            "the build `{shown}` for {} could not run: {reason}",
            services.join(", ")
        ))
    })?;
    if status.success() {
        return Ok(());
    }
    let ended = match (
        status.code(),
        std::os::unix::process::ExitStatusExt::signal(&status),
    ) {
        (Some(code), _) => format!("exited with status {code}"),
        (None, Some(signal)) => format!("was killed by signal {signal}"),
        (None, None) => "failed".to_owned(),
    };
    Err(CliError::failed(format!(
        "the build `{shown}` for {} {ended}; its output is above",
        services.join(", ")
    )))
}

pub fn pin_artifacts(
    paths: &Paths,
    id: &str,
    manifest_dir: &Path,
    sources: &BTreeMap<String, PathBuf>,
) -> Result<BTreeMap<String, PathBuf>> {
    let mut pinned = BTreeMap::new();
    for (service, source) in sources {
        let copied = check_outside_manifest_dir(service, source, manifest_dir)
            .and_then(|()| pin_artifact(paths, id, service, source).map_err(CliError::from));
        match copied {
            Ok(copy) => {
                pinned.insert(service.clone(), copy.path);
            }
            Err(error) => {
                discard_copies(&pinned);
                return Err(error);
            }
        }
    }
    Ok(pinned)
}

fn check_outside_manifest_dir(service: &str, source: &Path, manifest_dir: &Path) -> Result<()> {
    let (Ok(source), Ok(dir)) = (source.canonicalize(), manifest_dir.canonicalize()) else {
        return Ok(());
    };
    if dir.starts_with(&source) {
        return Err(CliError::failed(format!(
            "service `{service}`'s artifact {} is the manifest's directory or contains it; name the file or directory the build produces",
            source.display()
        )));
    }
    Ok(())
}

pub fn discard_copies(copies: &BTreeMap<String, PathBuf>) {
    for path in copies.values() {
        let _ = remove_artifact_copy(path);
    }
}

pub fn clean_old_copies(paths: &Paths, id: &str, current: &BTreeMap<String, PathBuf>) {
    for (service, path) in current {
        if let Err(error) = remove_old_copies(paths, id, service, path) {
            eprintln!("stako: could not remove old copies of {service}'s artifact: {error}");
        }
    }
}
