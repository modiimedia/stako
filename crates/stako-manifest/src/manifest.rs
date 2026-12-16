use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::error::LoadError;
use crate::load;
use crate::resolve::{self, PortRequest, ResolveError, ResolvedStack, StackFacts};
use crate::spec::{ManifestSpec, StringOrList};
use crate::validate::{after_targets, declared_ports};

#[derive(Debug, Clone)]
pub struct Manifest {
    spec: ManifestSpec,
    path: PathBuf,
    source: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Build {
    pub argv: Vec<String>,
    pub cwd: PathBuf,
    pub targets: Vec<BuildTarget>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildTarget {
    pub service: String,
    pub artifact: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown profile `{name}`; the manifest declares: {}", if known.is_empty() { "no profiles".to_owned() } else { known.join(", ") })]
pub struct UnknownProfile {
    pub name: String,
    pub known: Vec<String>,
}

impl Manifest {
    pub fn find(start: &Path) -> Result<PathBuf, LoadError> {
        load::find(start)
    }

    pub fn discover(start: &Path) -> Result<Manifest, LoadError> {
        Manifest::load(&load::find(start)?)
    }

    pub fn load(path: &Path) -> Result<Manifest, LoadError> {
        let path = load::absolute(path);
        let source = load::read(&path)?;
        Manifest::parse(&source, &path)
    }

    pub fn parse(source: &str, path: &Path) -> Result<Manifest, LoadError> {
        let path = load::absolute(path);
        let spec = load::parse(source, &path)?;
        Ok(Manifest {
            spec,
            path,
            source: source.to_owned(),
        })
    }

    pub fn source(&self) -> &str {
        &self.source
    }

    pub fn name(&self) -> &str {
        &self.spec.name
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn dir(&self) -> &Path {
        self.path.parent().unwrap_or(Path::new("/"))
    }

    pub fn service_names(&self) -> impl Iterator<Item = &str> {
        self.spec.services.keys().map(String::as_str)
    }

    pub fn profile_names(&self) -> impl Iterator<Item = &str> {
        self.spec.profiles().keys().map(String::as_str)
    }

    pub fn uses_compose(&self) -> bool {
        self.spec.compose.is_some()
    }

    pub fn compose_files(&self) -> Vec<PathBuf> {
        let Some(compose) = &self.spec.compose else {
            return Vec::new();
        };
        let files = match &compose.file {
            StringOrList::String(file) => std::slice::from_ref(file),
            StringOrList::List(files) => files.as_slice(),
        };
        files
            .iter()
            .map(|file| load::relative_to(self.dir(), file))
            .collect()
    }

    pub fn compose_command(&self) -> Option<Vec<String>> {
        let compose = self.spec.compose.as_ref()?;
        Some(match &compose.command {
            Some(command) => resolve::plain_argv(command),
            None => resolve::DEFAULT_COMPOSE_COMMAND
                .iter()
                .map(|word| (*word).to_owned())
                .collect(),
        })
    }

    pub fn port_requests(&self) -> Vec<PortRequest> {
        self.spec
            .services
            .iter()
            .flat_map(|(service, spec)| {
                declared_ports(spec)
                    .into_iter()
                    .map(|(name, default)| PortRequest {
                        service: service.clone(),
                        name,
                        default,
                    })
            })
            .collect()
    }

    pub fn profile_services(
        &self,
        profile: Option<&str>,
    ) -> Result<BTreeSet<String>, UnknownProfile> {
        let roots: Vec<String> = match profile {
            None => return Ok(self.spec.services.keys().cloned().collect()),
            Some(name) => {
                self.spec
                    .profiles()
                    .get(name)
                    .cloned()
                    .ok_or_else(|| UnknownProfile {
                        name: name.to_owned(),
                        known: self.spec.profiles().keys().cloned().collect(),
                    })?
            }
        };
        let mut selected = BTreeSet::new();
        let mut pending = roots;
        while let Some(service) = pending.pop() {
            if let Some(spec) = self.spec.services.get(&service)
                && selected.insert(service)
            {
                pending.extend(after_targets(spec));
            }
        }
        Ok(selected)
    }

    pub fn builds(&self) -> Vec<Build> {
        let mut builds: BTreeMap<Vec<String>, Vec<BuildTarget>> = BTreeMap::new();
        for (service, spec) in &self.spec.services {
            if let Some(build) = &spec.build {
                builds
                    .entry(resolve::plain_argv(build))
                    .or_default()
                    .push(BuildTarget {
                        service: service.clone(),
                        artifact: spec
                            .artifact
                            .as_ref()
                            .map(|artifact| load::relative_to(self.dir(), artifact)),
                    });
            }
        }
        builds
            .into_iter()
            .map(|(argv, targets)| Build {
                argv,
                cwd: self.dir().to_path_buf(),
                targets,
            })
            .collect()
    }

    pub fn resolve(
        &self,
        facts: &StackFacts,
        selected: &BTreeSet<String>,
    ) -> Result<ResolvedStack, ResolveError> {
        resolve::resolve(&self.spec, facts, selected)
    }
}
