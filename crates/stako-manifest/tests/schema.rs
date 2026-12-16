use serde_json::Value;
use stako_manifest::json_schema;

fn errors(yaml: &str) -> Vec<String> {
    let document: Value = serde_saphyr::from_str(yaml).unwrap();
    let schema = json_schema();
    let validator = jsonschema::validator_for(&schema).unwrap();
    validator
        .iter_errors(&document)
        .map(|error| format!("{error} at {}", error.instance_path()))
        .collect()
}

#[test]
fn the_schema_is_a_2020_12_schema_with_a_title() {
    let schema = json_schema();
    assert_eq!(
        schema["$schema"],
        "https://json-schema.org/draft/2020-12/schema"
    );
    assert_eq!(schema["title"], "stako manifest");
    assert_eq!(
        schema["properties"]["version"]["description"],
        "Schema version. Only `1` exists."
    );
}

#[test]
fn every_shorthand_is_accepted() {
    let yaml = "version: 1\nname: x\ncompose:\n  file: [a.yml, b.yml]\n  command: [podman, compose]\nenv:\n  N: 1\n  B: true\n  S: \"{{ api.url }}\"\nservices:\n  api:\n    run: [\"{{ self.artifact }}\", --flag]\n    build: cargo build\n    artifact: target/api\n    port: 4000\n    url: \"http://127.0.0.1:{{ self.port }}\"\n    after: [db]\n    health:\n      http:\n        path: /graphql\n        method: POST\n        headers: { Content-Type: application/json }\n        body: '{\"query\":\"{ __typename }\"}'\n        expect: [200, 204]\n      interval: 500ms\n      timeout: 2m\n    stop: { signal: SIGINT, timeout: 30s }\n    restart: always\n    platform:\n      linux:\n        run: \"{{ self.artifact }} --io-uring\"\n        cwd: sub\n        env: { A: b }\n  db:\n    compose: db\n    ports: { main: 5432, admin: 9000 }\n    health: { tcp: \"{{ self.port }}\" }\n  web:\n    run: npm run dev\n    after: { api: started, migrate: completed }\n    health: { http: /healthz }\n    url: http://127.0.0.1:3000\n  other:\n    run: x\n    health: { tcp: 7000, timeout: 1h }\n  migrate:\n    kind: task\n    run: migrate\nprofiles:\n  test: [db, migrate]\n";
    assert!(errors(yaml).is_empty(), "{:#?}", errors(yaml));
}

#[test]
fn unknown_fields_are_rejected_by_the_schema() {
    for (yaml, place) in [
        (
            "version: 1\nname: x\nbogus: 1\nservices:\n  a:\n    run: x\n",
            "",
        ),
        (
            "version: 1\nname: x\nservices:\n  a:\n    run: x\n    prot: 1\n",
            "/services/a",
        ),
        (
            "version: 1\nname: x\nservices:\n  a:\n    run: x\n    platform:\n      linux:\n        port: 5\n",
            "/services/a/platform/linux",
        ),
        (
            "version: 1\nname: x\nservices:\n  a:\n    run: x\n    platform:\n      windows: {}\n",
            "/services/a/platform",
        ),
        (
            "version: 1\nname: x\nservices:\n  a:\n    run: x\n    health:\n      http:\n        path: /x\n        verb: GET\n",
            "/services/a/health/http",
        ),
    ] {
        let found = errors(yaml);
        let near_place = |error: &String| {
            error
                .rsplit_once(" at ")
                .is_some_and(|(_, path)| place.starts_with(path))
        };
        assert!(found.iter().any(near_place), "{yaml}\n{found:#?}");
    }
}

#[test]
fn wrong_values_are_rejected_by_the_schema() {
    for yaml in [
        "version: 2\nname: x\nservices:\n  a:\n    run: x\n",
        "version: 1\nname: Bad\nservices:\n  a:\n    run: x\n",
        "version: 1\nname: x\nservices:\n  a:\n    run: x\n    port: 0\n",
        "version: 1\nname: x\nservices:\n  a:\n    run: x\n    kind: daemon\n",
        "version: 1\nname: x\nservices:\n  a:\n    run: x\n    health:\n      log: x\n      interval: 5\n",
        "version: 1\nname: x\nservices:\n  a:\n    run: x\n    stop:\n      signal: SIGFOO\n",
    ] {
        assert!(!errors(yaml).is_empty(), "{yaml}");
    }
}
