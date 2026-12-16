use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use stako_manifest::{MANIFEST_FILE, Manifest, Platform, PortKey, ResolvedService, StackFacts};
use stako_state::{StackEntry, lock_artifacts};
use stako_supervisor::{ClientError, StackFile};

use crate::build::{
    artifact_sources, builds_for, clean_old_copies, discard_copies, pin_artifacts, run_builds,
};
use crate::cli::RestartArgs;
use crate::commands::stack::{Action, connect, report};
use crate::context::{Ctx, STATUS_TIMEOUT};
use crate::error::{CliError, Exit, Result};

pub fn restart(ctx: &Ctx, entry: &StackEntry, args: RestartArgs) -> Result<Exit> {
    ctx.check_owner(entry, args.force)?;
    ctx.touch(entry);
    if args.no_rebuild {
        let result = connect(ctx, entry)?.restart(&args.services);
        return report(
            ctx,
            entry,
            Action::Restart,
            &args.services,
            args.json,
            result,
        );
    }
    let _lock = lock_artifacts(&ctx.paths, &entry.id)?;
    let mut client = connect(ctx, entry)?;
    client.set_timeout(Some(STATUS_TIMEOUT))?;
    client.status()?;
    client.set_timeout(None)?;
    let file = StackFile::read(&ctx.paths, &entry.id)?;
    if let Some(unknown) = args
        .services
        .iter()
        .find(|service| !file.stack.services.contains_key(*service))
    {
        let known: Vec<&str> = file.stack.services.keys().map(String::as_str).collect();
        return Err(CliError::usage(format!(
            "this stack has no service `{unknown}`; its services are {}",
            known.join(", ")
        )));
    }
    let manifest = snapshot(ctx, entry)?;
    let named: BTreeSet<String> = args.services.iter().cloned().collect();
    let builds = builds_for(&manifest, &named);
    run_builds(&builds).map_err(|error| {
        CliError::failed(format!(
            "{error}\nNothing was restarted: the running services are unchanged."
        ))
    })?;
    let pinned = pin_artifacts(
        &ctx.paths,
        &entry.id,
        Path::new(&entry.source_dir),
        &artifact_sources(&builds),
    )?;
    let updates = match updated_services(ctx, entry, &manifest, &file, &pinned) {
        Ok(updates) => updates,
        Err(error) => {
            discard_copies(&pinned);
            return Err(error);
        }
    };
    let result = client.restart_with(&args.services, updates);
    match &result {
        Ok(_) => {
            let current = current_artifacts(ctx, entry, pinned.keys());
            clean_old_copies(&ctx.paths, &entry.id, &current);
        }
        Err(ClientError::Rejected(_) | ClientError::VersionMismatch { .. }) => {
            let current = current_artifacts(ctx, entry, pinned.keys());
            let unused: BTreeMap<String, PathBuf> = pinned
                .into_iter()
                .filter(|(service, path)| current.get(service) != Some(path))
                .collect();
            discard_copies(&unused);
        }
        Err(_) => {}
    }
    report(
        ctx,
        entry,
        Action::Restart,
        &args.services,
        args.json,
        result,
    )
}

fn snapshot(ctx: &Ctx, entry: &StackEntry) -> Result<Manifest> {
    let path = ctx.paths.stack_dir(&entry.id)?.join(MANIFEST_FILE);
    let source = std::fs::read_to_string(&path).map_err(|error| {
        CliError::failed(format!(
            "could not read the manifest stack {} was started with, {}: {error}",
            entry.name,
            path.display()
        ))
    })?;
    Manifest::parse(&source, Path::new(&entry.manifest_path)).map_err(|error| {
        CliError::failed(format!(
            "the manifest stack {} was started with, {}, no longer loads: {error}",
            entry.name,
            path.display()
        ))
    })
}

fn updated_services(
    ctx: &Ctx,
    entry: &StackEntry,
    manifest: &Manifest,
    file: &StackFile,
    pinned: &BTreeMap<String, PathBuf>,
) -> Result<BTreeMap<String, ResolvedService>> {
    if pinned.is_empty() {
        return Ok(BTreeMap::new());
    }
    let mut artifacts: BTreeMap<String, PathBuf> = file
        .stack
        .services
        .iter()
        .filter_map(|(name, service)| {
            Some((name.clone(), PathBuf::from(service.artifact.as_ref()?)))
        })
        .collect();
    artifacts.extend(pinned.clone());
    let facts = StackFacts {
        name: entry.name.clone(),
        id: entry.id.clone(),
        dir: ctx.paths.stack_dir(&entry.id)?,
        manifest_dir: PathBuf::from(&entry.source_dir),
        ports: entry
            .ports
            .iter()
            .map(|port| (PortKey::new(&port.service, &port.name), port.port))
            .collect(),
        platform: Platform::current(),
        artifacts,
    };
    let selected: BTreeSet<String> = file.stack.services.keys().cloned().collect();
    let mut resolved = manifest.resolve(&facts, &selected)?;
    Ok(pinned
        .keys()
        .filter_map(|service| Some((service.clone(), resolved.services.remove(service)?)))
        .collect())
}

fn current_artifacts<'a>(
    ctx: &Ctx,
    entry: &StackEntry,
    services: impl Iterator<Item = &'a String>,
) -> BTreeMap<String, PathBuf> {
    let Ok(file) = StackFile::read(&ctx.paths, &entry.id) else {
        return BTreeMap::new();
    };
    services
        .filter_map(|service| {
            let artifact = file.stack.services.get(service)?.artifact.as_ref()?;
            Some((service.clone(), PathBuf::from(artifact)))
        })
        .collect()
}
