use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener};

use crate::config::{BLOCK_SIZE, MachineConfig, PortRange};
use crate::error::{DefaultPortsTaken, Error, NoFreeBlock, PortHolder, Result, TakenPort};
use crate::holder::{self, Os};
use crate::registry::{LeasedPort, Registry};

pub const BUILTIN_EXCLUSIONS: &[PortRange] = &[
    PortRange {
        start: 27017,
        end: 27019,
    },
    PortRange {
        start: 27036,
        end: 27037,
    },
];

const LINUX_DEFAULT_EPHEMERAL: PortRange = PortRange {
    start: 32768,
    end: 60999,
};
const MACOS_DEFAULT_EPHEMERAL: PortRange = PortRange {
    start: 49152,
    end: 65535,
};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PortRequest {
    pub service: String,
    pub name: String,
    pub default: u16,
}

impl PortRequest {
    pub fn new(service: impl Into<String>, name: impl Into<String>, default: u16) -> Self {
        PortRequest {
            service: service.into(),
            name: name.into(),
            default,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortPlan {
    pub pool: PortRange,
    pub exclusions: Vec<PortRange>,
    pub ephemeral: Option<PortRange>,
}

impl PortPlan {
    pub fn for_machine(config: &MachineConfig) -> Self {
        Self::new(
            config.ports.pool,
            &config.ports.exclude,
            Some(os_ephemeral_range()),
        )
    }

    pub fn new(pool: PortRange, exclude: &[PortRange], ephemeral: Option<PortRange>) -> Self {
        let mut exclusions = BUILTIN_EXCLUSIONS.to_vec();
        exclusions.extend_from_slice(exclude);
        PortPlan {
            pool,
            exclusions,
            ephemeral,
        }
    }

    pub fn ephemeral_overlap(&self) -> Option<PortRange> {
        self.ephemeral
            .and_then(|ephemeral| self.pool.intersection(&ephemeral))
    }

    pub fn blocks(&self) -> impl Iterator<Item = PortRange> + '_ {
        let pool = self.pool;
        (u32::from(pool.start)..=u32::from(pool.end))
            .step_by(usize::from(BLOCK_SIZE))
            .map(|start| (start, start + u32::from(BLOCK_SIZE) - 1))
            .take_while(move |(_, end)| *end <= u32::from(pool.end))
            .map(|(start, end)| PortRange {
                start: start as u16,
                end: end as u16,
            })
    }

    pub fn block_is_eligible(&self, block: &PortRange) -> bool {
        let in_ephemeral = self
            .ephemeral
            .is_some_and(|ephemeral| ephemeral.overlaps(block));
        let excluded = self
            .exclusions
            .iter()
            .any(|exclusion| exclusion.overlaps(block));
        !in_ephemeral && !excluded
    }
}

pub fn os_ephemeral_range() -> PortRange {
    read_os_ephemeral_range().unwrap_or(match holder::current_os() {
        Os::Macos => MACOS_DEFAULT_EPHEMERAL,
        _ => LINUX_DEFAULT_EPHEMERAL,
    })
}

#[cfg(target_os = "linux")]
fn read_os_ephemeral_range() -> Option<PortRange> {
    let text = std::fs::read_to_string("/proc/sys/net/ipv4/ip_local_port_range").ok()?;
    parse_linux_range(&text)
}

#[cfg(any(target_os = "linux", test))]
fn parse_linux_range(text: &str) -> Option<PortRange> {
    let mut parts = text.split_whitespace().map(str::parse::<u16>);
    let start = parts.next()?.ok()?;
    let end = parts.next()?.ok()?;
    PortRange::new(start, end)
}

#[cfg(target_os = "macos")]
fn read_os_ephemeral_range() -> Option<PortRange> {
    fn sysctl_int(name: &std::ffi::CStr) -> Option<i64> {
        let mut value: libc::c_int = 0;
        let mut size = std::mem::size_of::<libc::c_int>();
        let status = unsafe {
            libc::sysctlbyname(
                name.as_ptr(),
                (&mut value as *mut libc::c_int).cast(),
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        (status == 0).then_some(i64::from(value))
    }
    let first = sysctl_int(c"net.inet.ip.portrange.first")?;
    let last = sysctl_int(c"net.inet.ip.portrange.last")?;
    PortRange::new(u16::try_from(first).ok()?, u16::try_from(last).ok()?)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn read_os_ephemeral_range() -> Option<PortRange> {
    None
}

fn is_ipv6_unavailable(error: &std::io::Error) -> bool {
    matches!(
        error.raw_os_error(),
        Some(code) if code == libc::EADDRNOTAVAIL
            || code == libc::EAFNOSUPPORT
            || code == libc::EPROTONOSUPPORT
    )
}

pub fn port_is_free(port: u16) -> bool {
    let probes = [
        (IpAddr::V4(Ipv4Addr::LOCALHOST), false),
        (IpAddr::V6(Ipv6Addr::LOCALHOST), true),
        (IpAddr::V4(Ipv4Addr::UNSPECIFIED), false),
    ];
    probes.iter().all(|(address, is_ipv6)| {
        match TcpListener::bind(SocketAddr::new(*address, port)) {
            Ok(_) => true,
            Err(error) => *is_ipv6 && is_ipv6_unavailable(&error),
        }
    })
}

pub fn range_is_free(range: &PortRange) -> bool {
    (range.start..=range.end).all(port_is_free)
}

fn validate_requests(requests: &[PortRequest], default_ports: bool) -> Result<()> {
    if requests.len() > usize::from(BLOCK_SIZE) {
        return Err(Error::InvalidPortRequest(format!(
            "{} ports were requested, but a stack can hold at most {BLOCK_SIZE}",
            requests.len()
        )));
    }
    let mut names = HashSet::new();
    let mut defaults = HashSet::new();
    for request in requests {
        if !names.insert((&request.service, &request.name)) {
            return Err(Error::InvalidPortRequest(format!(
                "port {}.{} was requested twice",
                request.service, request.name
            )));
        }
        if default_ports {
            if request.default == 0 {
                return Err(Error::InvalidPortRequest(format!(
                    "port {}.{} has default port 0",
                    request.service, request.name
                )));
            }
            if !defaults.insert(request.default) {
                return Err(Error::InvalidPortRequest(format!(
                    "default port {} is declared twice",
                    request.default
                )));
            }
        }
    }
    Ok(())
}

pub fn lease_ports(
    registry: &Registry,
    plan: &PortPlan,
    requests: &[PortRequest],
    default_ports: bool,
) -> Result<Vec<LeasedPort>> {
    validate_requests(requests, default_ports)?;
    if requests.is_empty() {
        return Ok(Vec::new());
    }
    if default_ports {
        return claim_default_ports(registry, requests);
    }
    let block = find_free_block(registry, plan)?;
    Ok(requests
        .iter()
        .zip(block.start..=block.end)
        .map(|(request, port)| LeasedPort {
            service: request.service.clone(),
            name: request.name.clone(),
            port,
        })
        .collect())
}

pub fn find_free_block(registry: &Registry, plan: &PortPlan) -> Result<PortRange> {
    let held: Vec<u16> = registry.held_ports().map(|(port, _)| port).collect();
    plan.blocks()
        .filter(|block| plan.block_is_eligible(block))
        .filter(|block| !held.iter().any(|port| block.contains(*port)))
        .find(range_is_free)
        .ok_or(Error::NoFreeBlock(NoFreeBlock {
            pool: plan.pool,
            ephemeral_overlap: plan.ephemeral_overlap(),
        }))
}

fn claim_default_ports(registry: &Registry, requests: &[PortRequest]) -> Result<Vec<LeasedPort>> {
    let mut taken = Vec::new();
    for request in requests {
        let holder = match registry.holder_of(request.default) {
            Some(stack) => Some(PortHolder::Stack {
                id: stack.id.clone(),
                name: stack.name.clone(),
            }),
            None if !port_is_free(request.default) => {
                Some(holder::find_port_holder(request.default))
            }
            None => None,
        };
        if let Some(holder) = holder {
            taken.push(TakenPort {
                service: request.service.clone(),
                name: request.name.clone(),
                port: request.default,
                holder,
            });
        }
    }
    if !taken.is_empty() {
        return Err(Error::DefaultPortsTaken(DefaultPortsTaken { taken }));
    }
    Ok(requests
        .iter()
        .map(|request| LeasedPort {
            service: request.service.clone(),
            name: request.name.clone(),
            port: request.default,
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn range(start: u16, end: u16) -> PortRange {
        PortRange::new(start, end).unwrap()
    }

    #[test]
    fn default_pool_has_127_blocks() {
        let plan = PortPlan::new(crate::config::DEFAULT_POOL, &[], None);
        let blocks: Vec<_> = plan.blocks().collect();
        assert_eq!(blocks.len(), 127);
        assert_eq!(blocks[0], range(20000, 20099));
        assert_eq!(blocks[126], range(32600, 32699));
    }

    #[test]
    fn pool_ending_at_65535_does_not_overflow() {
        let plan = PortPlan::new(range(65400, 65535), &[], None);
        assert_eq!(plan.blocks().collect::<Vec<_>>(), vec![range(65400, 65499)]);
    }

    #[test]
    fn builtin_exclusions_make_blocks_ineligible() {
        let plan = PortPlan::new(crate::config::DEFAULT_POOL, &[], None);
        assert!(!plan.block_is_eligible(&range(27000, 27099)));
        assert!(plan.block_is_eligible(&range(27100, 27199)));
    }

    #[test]
    fn reports_pool_overlapping_the_ephemeral_range() {
        let plan = PortPlan::new(range(30000, 40000), &[], Some(range(32768, 60999)));
        assert_eq!(plan.ephemeral_overlap(), Some(range(32768, 40000)));
        assert!(!plan.block_is_eligible(&range(32700, 32799)));
        assert!(plan.block_is_eligible(&range(32600, 32699)));
        let clear = PortPlan::new(range(20000, 32767), &[], Some(range(32768, 60999)));
        assert_eq!(clear.ephemeral_overlap(), None);
    }

    #[test]
    fn reads_the_ephemeral_range() {
        assert_eq!(
            parse_linux_range("32768\t60999\n"),
            Some(range(32768, 60999))
        );
        assert_eq!(parse_linux_range("garbage"), None);
        let current = os_ephemeral_range();
        assert!(current.start <= current.end);
    }

    #[test]
    fn rejects_bad_requests() {
        let registry = Registry::default();
        let plan = PortPlan::new(range(20000, 20099), &[], None);
        let too_many: Vec<_> = (0..101)
            .map(|i| PortRequest::new("svc", format!("p{i}"), 1000 + i))
            .collect();
        assert!(lease_ports(&registry, &plan, &too_many, false).is_err());
        let duplicate_names = [
            PortRequest::new("a", "http", 8000),
            PortRequest::new("a", "http", 8001),
        ];
        assert!(lease_ports(&registry, &plan, &duplicate_names, false).is_err());
        let duplicate_defaults = [
            PortRequest::new("a", "http", 8000),
            PortRequest::new("b", "http", 8000),
        ];
        assert!(lease_ports(&registry, &plan, &duplicate_defaults, true).is_err());
    }

    #[test]
    fn no_requests_lease_nothing() {
        let plan = PortPlan::new(range(20000, 20099), &[], None);
        assert!(
            lease_ports(&Registry::default(), &plan, &[], false)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn busy_port_is_not_free() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        assert!(!port_is_free(port));
        drop(listener);
    }

    #[test]
    fn no_free_block_mentions_ephemeral_overlap() {
        let plan = PortPlan::new(range(40000, 40099), &[], Some(range(32768, 60999)));
        let error = find_free_block(&Registry::default(), &plan).unwrap_err();
        let text = error.to_string();
        assert!(text.contains("ephemeral"), "{text}");
    }
}
