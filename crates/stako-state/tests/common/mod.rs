use std::path::{Path, PathBuf};

use stako_state::{NewStack, PortPlan, PortRange, PortRequest};

pub fn range(start: u16, end: u16) -> PortRange {
    PortRange::new(start, end).unwrap()
}

pub fn plan(pool: PortRange, exclude: &[PortRange]) -> PortPlan {
    PortPlan::new(pool, exclude, None)
}

pub fn paths(root: &Path) -> stako_state::Paths {
    stako_state::Paths::for_root(root).unwrap()
}

pub fn stack(manifest: &str, requests: &[(&str, &str, u16)], default_ports: bool) -> NewStack {
    NewStack {
        manifest_name: manifest.to_string(),
        manifest_path: PathBuf::from(format!("/src/{manifest}/stako.yaml")),
        source_dir: PathBuf::from(format!("/src/{manifest}")),
        port_requests: requests
            .iter()
            .map(|(service, name, port)| PortRequest::new(*service, *name, *port))
            .collect(),
        default_ports,
        owner: "tester".to_string(),
        ..NewStack::default()
    }
}

pub fn three_ports() -> Vec<(&'static str, &'static str, u16)> {
    vec![
        ("api", "http", 8080),
        ("db", "port", 5432),
        ("web", "http", 3000),
    ]
}
