use std::io;
use std::mem::size_of;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortProbe {
    Free,
    Busy,
    PermissionDenied,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReuseAddress {
    Off,
    On,
}

const PROBE_ADDRESSES: [IpAddr; 4] = [
    IpAddr::V4(Ipv4Addr::LOCALHOST),
    IpAddr::V6(Ipv6Addr::LOCALHOST),
    IpAddr::V4(Ipv4Addr::UNSPECIFIED),
    IpAddr::V6(Ipv6Addr::UNSPECIFIED),
];

pub fn probe_port(port: u16, reuse: ReuseAddress) -> PortProbe {
    if port == 0 {
        return PortProbe::Busy;
    }
    for address in PROBE_ADDRESSES {
        match try_listen(address, port, reuse) {
            Ok(()) => {}
            Err(error) => match classify(address, &error) {
                PortProbe::Free => {}
                other => return other,
            },
        }
    }
    PortProbe::Free
}

pub fn port_is_free(port: u16) -> bool {
    probe_port(port, ReuseAddress::Off) == PortProbe::Free
}

fn classify(address: IpAddr, error: &io::Error) -> PortProbe {
    match error.raw_os_error() {
        Some(code) if code == libc::EACCES || code == libc::EPERM => PortProbe::PermissionDenied,
        Some(code)
            if address.is_ipv6()
                && (code == libc::EADDRNOTAVAIL
                    || code == libc::EAFNOSUPPORT
                    || code == libc::EPROTONOSUPPORT) =>
        {
            PortProbe::Free
        }
        _ => PortProbe::Busy,
    }
}

fn check(result: libc::c_int) -> io::Result<libc::c_int> {
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result)
    }
}

fn new_socket(domain: libc::c_int) -> io::Result<OwnedFd> {
    #[cfg(target_os = "linux")]
    let raw = check(unsafe { libc::socket(domain, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) })?;
    #[cfg(not(target_os = "linux"))]
    let raw = check(unsafe { libc::socket(domain, libc::SOCK_STREAM, 0) })?;
    let socket = unsafe { OwnedFd::from_raw_fd(raw) };
    #[cfg(not(target_os = "linux"))]
    check(unsafe { libc::fcntl(socket.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) })?;
    Ok(socket)
}

fn set_int_option(
    socket: &OwnedFd,
    level: libc::c_int,
    name: libc::c_int,
    value: libc::c_int,
) -> io::Result<()> {
    check(unsafe {
        libc::setsockopt(
            socket.as_raw_fd(),
            level,
            name,
            (&value as *const libc::c_int).cast(),
            size_of::<libc::c_int>() as libc::socklen_t,
        )
    })
    .map(drop)
}

fn try_listen(address: IpAddr, port: u16, reuse: ReuseAddress) -> io::Result<()> {
    let domain = match address {
        IpAddr::V4(_) => libc::AF_INET,
        IpAddr::V6(_) => libc::AF_INET6,
    };
    let socket = new_socket(domain)?;
    if reuse == ReuseAddress::On {
        set_int_option(&socket, libc::SOL_SOCKET, libc::SO_REUSEADDR, 1)?;
    }
    match address {
        IpAddr::V4(ip) => {
            let mut addr: libc::sockaddr_in = unsafe { std::mem::zeroed() };
            addr.sin_family = libc::AF_INET as libc::sa_family_t;
            addr.sin_port = port.to_be();
            addr.sin_addr = libc::in_addr {
                s_addr: u32::from_ne_bytes(ip.octets()),
            };
            #[cfg(target_os = "macos")]
            {
                addr.sin_len = size_of::<libc::sockaddr_in>() as u8;
            }
            bind(
                &socket,
                (&addr as *const libc::sockaddr_in).cast(),
                size_of::<libc::sockaddr_in>(),
            )?;
        }
        IpAddr::V6(ip) => {
            let mut addr: libc::sockaddr_in6 = unsafe { std::mem::zeroed() };
            addr.sin6_family = libc::AF_INET6 as libc::sa_family_t;
            addr.sin6_port = port.to_be();
            addr.sin6_addr = libc::in6_addr {
                s6_addr: ip.octets(),
            };
            #[cfg(target_os = "macos")]
            {
                addr.sin6_len = size_of::<libc::sockaddr_in6>() as u8;
            }
            bind(
                &socket,
                (&addr as *const libc::sockaddr_in6).cast(),
                size_of::<libc::sockaddr_in6>(),
            )?;
        }
    }
    check(unsafe { libc::listen(socket.as_raw_fd(), 1) }).map(drop)
}

fn bind(socket: &OwnedFd, addr: *const libc::sockaddr, len: usize) -> io::Result<()> {
    check(unsafe { libc::bind(socket.as_raw_fd(), addr, len as libc::socklen_t) }).map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn assert_busy(listener: &TcpListener) {
        let port = listener.local_addr().unwrap().port();
        assert_eq!(probe_port(port, ReuseAddress::Off), PortProbe::Busy);
        assert_eq!(probe_port(port, ReuseAddress::On), PortProbe::Busy);
        assert!(!port_is_free(port));
    }

    #[test]
    fn port_zero_is_never_free() {
        assert!(!port_is_free(0));
        assert_eq!(probe_port(0, ReuseAddress::On), PortProbe::Busy);
    }

    #[test]
    fn listeners_on_any_probed_address_make_a_port_busy() {
        for address in ["127.0.0.1:0", "0.0.0.0:0"] {
            assert_busy(&TcpListener::bind(address).unwrap());
        }
        for address in ["[::1]:0", "[::]:0"] {
            match TcpListener::bind(address) {
                Ok(listener) => assert_busy(&listener),
                Err(_) => eprintln!("IPv6 is unavailable; skipping {address}"),
            }
        }
    }

    #[test]
    fn listener_on_another_local_address_makes_a_port_busy() {
        match TcpListener::bind("127.0.0.2:0") {
            Ok(listener) => assert_busy(&listener),
            Err(_) => eprintln!("127.0.0.2 is not configured; skipping"),
        }
    }

    #[test]
    fn a_free_port_is_free() {
        let probes: Vec<PortProbe> = (0..20)
            .map(|_| {
                let port = {
                    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
                    listener.local_addr().unwrap().port()
                };
                probe_port(port, ReuseAddress::On)
            })
            .collect();
        assert!(
            probes.contains(&PortProbe::Free),
            "no freshly released port probed as free: {probes:?}"
        );
    }

    #[test]
    fn privileged_ports_report_permission_denied() {
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let unprivileged_start =
            std::fs::read_to_string("/proc/sys/net/ipv4/ip_unprivileged_port_start")
                .ok()
                .and_then(|text| text.trim().parse::<u16>().ok())
                .unwrap_or(1024);
        if unprivileged_start <= 1 || cfg!(target_os = "macos") {
            eprintln!("this machine lets any user bind low ports; skipping");
            return;
        }
        assert_eq!(probe_port(1, ReuseAddress::On), PortProbe::PermissionDenied);
    }
}
