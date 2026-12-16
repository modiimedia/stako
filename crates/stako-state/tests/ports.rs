mod common;

use std::net::TcpListener;

use common::{paths, plan, range, stack, three_ports};
use stako_state::{
    BUILTIN_EXCLUSIONS, Error, PortHolder, PortPlan, PortRange, Registry, StackEntry, create_stack,
    find_free_block,
};

fn block_of(entry: &StackEntry) -> PortRange {
    let start = entry.ports[0].port;
    PortRange::new(start, start + 99).unwrap()
}

fn first_free_block(plan: &PortPlan, registry: &Registry) -> PortRange {
    find_free_block(registry, plan).unwrap()
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

#[test]
fn default_port_conflicts_between_manifests() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths(dir.path());
    let shared = free_port();
    let only_beta = free_port();
    let any_pool = plan(range(20000, 20999), &[]);
    let alpha = create_stack(
        &paths,
        &any_pool,
        stack("alpha", &[("db", "port", shared)], true),
    )
    .unwrap();
    assert_eq!(alpha.entry.ports[0].port, shared);
    assert!(alpha.entry.default_ports);

    let error = create_stack(
        &paths,
        &any_pool,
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
    assert_eq!(taken.taken.len(), 1, "{error}");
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
    assert!(message.contains(&shared.to_string()), "{message}");

    let pool_start = (shared - shared % 100).min(65000);
    let around_shared = PortPlan::new(range(pool_start, pool_start + 499), &[], None);
    let gamma = create_stack(
        &paths,
        &around_shared,
        stack("gamma", &three_ports(), false),
    )
    .unwrap();
    assert!(!block_of(&gamma.entry).contains(shared));
}

#[test]
fn busy_blocks_are_skipped() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths(dir.path());
    let pool = plan(range(28000, 28999), &[]);
    let mut held = Vec::new();
    let mut addresses = vec!["127.0.0.1", "0.0.0.0"];
    if TcpListener::bind("[::1]:0").is_ok() {
        addresses.extend(["[::1]", "[::]"]);
    }
    for (index, address) in addresses.into_iter().enumerate() {
        let registry = Registry::load(&paths).unwrap();
        let busy_block = first_free_block(&pool, &registry);
        let busy_port = busy_block.start() + 37 + index as u16;
        held.push(TcpListener::bind(format!("{address}:{busy_port}")).unwrap());
        let created = create_stack(&paths, &pool, stack("busy", &three_ports(), false)).unwrap();
        let block = block_of(&created.entry);
        assert!(
            !block.contains(busy_port),
            "{address}:{busy_port} was busy but its block was leased"
        );
        assert!(block.start() > busy_block.start());
    }
}

#[test]
fn excluded_blocks_are_skipped() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths(dir.path());
    let pool = range(29000, 29999);
    let first = first_free_block(&plan(pool, &[]), &Registry::default());
    let exclusion = PortRange::single(first.start() + 50).unwrap();
    let created = create_stack(
        &paths,
        &plan(pool, &[exclusion]),
        stack("ex", &three_ports(), false),
    )
    .unwrap();
    assert!(!block_of(&created.entry).overlaps(&exclusion));
    assert!(block_of(&created.entry).start() > first.start());

    let builtin_plan = plan(range(26800, 27299), &[]);
    for _ in 0..2 {
        let created =
            create_stack(&paths, &builtin_plan, stack("ex", &three_ports(), false)).unwrap();
        let block = block_of(&created.entry);
        assert!(
            BUILTIN_EXCLUSIONS
                .iter()
                .all(|excluded| !excluded.overlaps(&block)),
            "{block} overlaps a built-in exclusion"
        );
    }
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
    assert!(block_of(&created.entry).end() < 32768);

    let machine = PortPlan::for_machine(&stako_state::MachineConfig::default());
    assert!(machine.ephemeral.is_some());
}

#[test]
fn ports_follow_request_order_inside_a_block() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths(dir.path());
    let created = create_stack(
        &paths,
        &plan(range(29500, 29999), &[]),
        stack("order", &three_ports(), false),
    )
    .unwrap();
    let ports = &created.entry.ports;
    let first = ports[0].port;
    assert_eq!(first % 100, 0);
    assert!(range(29500, 29999).contains(first));
    let order: Vec<_> = ports
        .iter()
        .map(|leased| (leased.service.as_str(), leased.port))
        .collect();
    assert_eq!(
        order,
        vec![("api", first), ("db", first + 1), ("web", first + 2)]
    );
}
