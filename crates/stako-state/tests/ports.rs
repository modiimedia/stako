mod common;

use std::net::TcpListener;

use common::{paths, plan, range, stack, three_ports};
use stako_state::{Error, PortHolder, PortPlan, create_stack};

#[test]
fn default_port_conflicts_between_manifests() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths(dir.path());
    let pool = range(31500, 31999);
    let shared = 31550;
    let only_beta = 31551;
    let alpha = create_stack(
        &paths,
        &plan(pool, &[]),
        stack("alpha", &[("db", "port", shared)], true),
    )
    .unwrap();
    assert_eq!(alpha.entry.ports[0].port, shared);
    assert!(alpha.entry.default_ports);

    let error = create_stack(
        &paths,
        &plan(pool, &[]),
        stack(
            "beta",
            &[("postgres", "port", shared), ("api", "http", only_beta)],
            true,
        ),
    )
    .unwrap_err();
    let Error::DefaultPortsTaken(taken) = &error else {
        panic!("unexpected error {error}");
    };
    assert_eq!(taken.taken.len(), 1);
    assert_eq!(taken.taken[0].port, shared);
    assert_eq!(taken.taken[0].service, "postgres");
    assert_eq!(
        taken.taken[0].holder,
        PortHolder::Stack {
            id: alpha.entry.id.clone(),
            name: alpha.entry.name.clone(),
        }
    );
    let message = error.to_string();
    assert!(message.contains(&alpha.entry.name), "{message}");
    assert!(message.contains("31550"), "{message}");

    let leased = create_stack(
        &paths,
        &plan(pool, &[]),
        stack("gamma", &three_ports(), false),
    )
    .unwrap();
    assert_eq!(leased.entry.ports[0].port, 31600);
}

fn try_hold(address: &str) -> Option<TcpListener> {
    let listener = TcpListener::bind(address).ok();
    if listener.is_none() {
        eprintln!("{address} is already in use on this machine; skipping");
    }
    listener
}

#[test]
fn busy_blocks_are_skipped() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths(dir.path());
    let pool = range(28000, 28499);
    let Some(_loopback) = try_hold("127.0.0.1:28050") else {
        return;
    };
    let Some(_wildcard) = try_hold("0.0.0.0:28199") else {
        return;
    };
    let first = create_stack(
        &paths,
        &plan(pool, &[]),
        stack("busy", &three_ports(), false),
    )
    .unwrap();
    assert_eq!(first.entry.ports[0].port, 28200);
    let second = create_stack(
        &paths,
        &plan(pool, &[]),
        stack("busy", &three_ports(), false),
    )
    .unwrap();
    assert_eq!(second.entry.ports[0].port, 28300);
}

#[test]
fn excluded_blocks_are_skipped() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths(dir.path());
    let user_plan = plan(
        range(29000, 29499),
        &[range(29000, 29000), range(29150, 29160)],
    );
    let created = create_stack(&paths, &user_plan, stack("ex", &three_ports(), false)).unwrap();
    assert_eq!(created.entry.ports[0].port, 29200);

    let builtin_plan = plan(range(26900, 27199), &[]);
    let first = create_stack(&paths, &builtin_plan, stack("ex", &three_ports(), false)).unwrap();
    let second = create_stack(&paths, &builtin_plan, stack("ex", &three_ports(), false)).unwrap();
    assert_eq!(first.entry.ports[0].port, 26900);
    assert_eq!(second.entry.ports[0].port, 27100);
}

#[test]
fn pool_in_the_ephemeral_range_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths(dir.path());
    let overlapping = PortPlan::new(range(40000, 40999), &[], Some(range(32768, 60999)));
    assert_eq!(overlapping.ephemeral_overlap(), Some(range(40000, 40999)));
    let error =
        create_stack(&paths, &overlapping, stack("eph", &three_ports(), false)).unwrap_err();
    assert!(matches!(error, Error::NoFreeBlock(_)));
    assert!(error.to_string().contains("ephemeral"), "{error}");

    let partial = PortPlan::new(range(32000, 32999), &[], Some(range(32768, 60999)));
    assert_eq!(partial.ephemeral_overlap(), Some(range(32768, 32999)));
    let created = create_stack(&paths, &partial, stack("eph", &three_ports(), false)).unwrap();
    assert!(created.entry.ports[0].port < 32700);

    let machine = PortPlan::for_machine(&stako_state::MachineConfig::default());
    assert!(machine.ephemeral.is_some());
}

#[test]
fn ports_follow_request_order() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths(dir.path());
    let created = create_stack(
        &paths,
        &plan(range(29500, 29999), &[]),
        stack("order", &three_ports(), false),
    )
    .unwrap();
    let ports: Vec<_> = created
        .entry
        .ports
        .iter()
        .map(|leased| (leased.service.as_str(), leased.port))
        .collect();
    assert_eq!(ports, vec![("api", 29500), ("db", 29501), ("web", 29502)]);
}
