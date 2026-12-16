mod support;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use stako_manifest::{
    Check, Condition, Driver, LoadError, Manifest, Platform, ResolvedStack, StackFacts,
};

fn example_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/shopfront")
}

fn example() -> Manifest {
    Manifest::load(&example_dir().join("stako.yaml")).unwrap_or_else(|error| panic!("{error}"))
}

fn example_facts(manifest: &Manifest, artifacts: bool) -> StackFacts {
    let mut facts = support::facts(manifest, Platform::current());
    facts.manifest_dir = manifest.dir().to_path_buf();
    if artifacts {
        for target in manifest.builds().iter().flat_map(|build| &build.targets) {
            facts.artifacts.insert(
                target.service.clone(),
                facts
                    .dir
                    .join("artifacts")
                    .join(format!("{}.1", target.service)),
            );
        }
    }
    facts
}

fn dir_text(manifest: &Manifest) -> String {
    manifest.dir().to_string_lossy().into_owned()
}

#[test]
fn the_example_loads() {
    let manifest = example();
    assert_eq!(manifest.name(), "shopfront");
    assert!(manifest.uses_compose());
    assert_eq!(
        manifest.service_names().collect::<Vec<_>>(),
        ["api", "migrate", "postgres", "redis", "worker"]
    );
    assert_eq!(manifest.dir(), example_dir().canonicalize().unwrap());
}

#[test]
fn the_example_is_found_from_a_subdirectory() {
    let found = Manifest::find(&example_dir().join("src/bin")).unwrap();
    assert_eq!(
        found,
        example_dir().canonicalize().unwrap().join("stako.yaml")
    );
    let manifest = Manifest::discover(&example_dir().join("migrations")).unwrap();
    assert_eq!(manifest.name(), "shopfront");
}

#[test]
fn the_example_reports_its_compose_settings() {
    let manifest = example();
    assert_eq!(
        manifest.compose_files(),
        [example_dir()
            .canonicalize()
            .unwrap()
            .join("docker-compose.yml")]
    );
    assert_eq!(
        manifest.compose_command(),
        Some(vec!["docker".to_owned(), "compose".to_owned()])
    );
    let plain = Manifest::parse(
        "version: 1\nname: plain\nservices:\n  a:\n    run: sleep 1\n",
        Path::new("/work/stako.yaml"),
    )
    .unwrap();
    assert!(plain.compose_files().is_empty());
    assert_eq!(plain.compose_command(), None);
}

#[test]
fn a_missing_manifest_is_reported() {
    let error = Manifest::find(Path::new("/")).unwrap_err();
    assert!(matches!(error, LoadError::NotFound { .. }), "{error}");
    assert!(error.to_string().contains("no stako.yaml found"));
}

#[test]
fn the_example_resolves_in_full() {
    let manifest = example();
    let all = manifest.profile_services(None).unwrap();
    assert_eq!(all.len(), 5);
    let stack: ResolvedStack = manifest
        .resolve(&example_facts(&manifest, true), &all)
        .unwrap();
    assert_eq!(stack.services.len(), 5);

    let ports: Vec<(String, String, u16)> = manifest
        .port_requests()
        .into_iter()
        .map(|request| (request.service, request.name, request.default))
        .collect();
    assert_eq!(
        ports,
        vec![
            ("api".into(), "main".into(), 4000),
            ("postgres".into(), "main".into(), 5432),
            ("redis".into(), "main".into(), 6379),
        ]
    );

    let env = &stack.client_env;
    assert_eq!(env["POSTGRES_PORT"], "20001");
    assert_eq!(env["REDIS_PORT"], "20002");
    assert_eq!(
        env["DATABASE_URL"],
        "postgres://postgres:dev@127.0.0.1:20001/shop"
    );
    assert_eq!(env["REDIS_URL"], "redis://127.0.0.1:20002");
    assert_eq!(env["API_URL"], "http://127.0.0.1:20000");
    assert_eq!(env["COMPOSE_PROJECT_NAME"], "stako-ab12cd34");
    assert_eq!(
        env["COMPOSE_FILE"],
        format!("{}/docker-compose.yml", dir_text(&manifest))
    );

    let api = &stack.services["api"];
    assert_eq!(api.url.as_deref(), Some("http://127.0.0.1:20000"));
    assert_eq!(api.env["PORT"], "20000");
    assert_eq!(api.env["DATABASE_URL"], env["DATABASE_URL"]);
    assert_eq!(
        api.driver,
        Driver::Run {
            argv: vec!["/state/stacks/ab12cd34/artifacts/api.1".to_owned()],
            cwd: dir_text(&manifest),
        }
    );
    assert_eq!(
        api.after,
        BTreeMap::from([
            ("migrate".to_owned(), Condition::Completed),
            ("redis".to_owned(), Condition::Healthy)
        ])
    );
    let health = api.health.as_ref().unwrap();
    assert!(
        matches!(&health.check, Check::Http { url, .. } if url == "http://127.0.0.1:20000/healthz")
    );
    assert_eq!(health.interval_ms, 500);

    let redis = &stack.services["redis"];
    assert_eq!(
        redis.driver,
        Driver::Compose {
            service: "redis".into()
        }
    );
    assert_eq!(
        redis.health.as_ref().unwrap().check,
        Check::Tcp { port: 20002 }
    );

    match &stack.services["postgres"].health.as_ref().unwrap().check {
        Check::Cmd { argv, cwd } => {
            assert_eq!(argv[..4], ["docker", "compose", "exec", "-T"]);
            assert_eq!(cwd, &dir_text(&manifest));
        }
        other => panic!("{other:?}"),
    }

    let builds = manifest.builds();
    assert_eq!(builds.len(), 2);
    let api_artifact = builds
        .iter()
        .flat_map(|build| &build.targets)
        .find(|target| target.service == "api")
        .and_then(|target| target.artifact.clone())
        .unwrap();
    assert!(api_artifact.ends_with("target/debug/shopfront-api"));
    assert!(!api_artifact.to_string_lossy().contains(".."));
}

#[test]
fn the_example_resolves_with_the_test_profile_without_artifacts() {
    let manifest = example();
    let selected = manifest.profile_services(Some("test")).unwrap();
    assert_eq!(
        selected.iter().collect::<Vec<_>>(),
        ["migrate", "postgres", "redis"]
    );
    let facts = example_facts(&manifest, false);
    assert!(facts.artifacts.is_empty());
    let stack = manifest.resolve(&facts, &selected).unwrap();
    assert_eq!(
        stack.services.keys().collect::<Vec<_>>(),
        ["migrate", "postgres", "redis"]
    );
    assert_eq!(stack.client_env["API_URL"], "http://127.0.0.1:20000");
    assert_eq!(
        stack.services["postgres"].env["API_URL"],
        "http://127.0.0.1:20000"
    );
}
