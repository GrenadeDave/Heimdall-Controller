//! Port preflight and post-launch ownership checks.
//!
//! **Why the race cannot be closed.** Keen binds its Steam, game and Remote API
//! sockets itself, from configuration, and has no way to inherit a socket from
//! its parent. Any preflight that binds and releases a port leaves a window in
//! which another process can take it before Keen does. Heimdall therefore:
//!
//! 1. refuses to launch when the system listener tables already show an owner
//!    for any of the three ports (any address, IPv4 or IPv6), and also tries
//!    binds on loopback (all three) and on the wildcard address (the TCP
//!    port), never listening; then
//! 2. **detects** a collision after launch: once the world is ready, the
//!    Remote API TCP listener must be owned by the child PID, and any UDP
//!    socket on the Steam or game port must be owned by the child PID. A
//!    foreign owner faults the instance instead of trusting a lookalike.
//!
//! **No firewall prompt.** Windows Defender Firewall asks "Allow access?"
//! for a program the first time it *listens* on a non-loopback address (a
//! TCP `listen`, or a UDP bind there), once for every program path. The
//! preflight therefore binds without listening: the wildcard TCP bind meets
//! the same holders a listen would, and the wildcard UDP bind is left out
//! because the UDP endpoint table above already lists every UDP socket on
//! every address. Only Keen's own server listens on the network.

use std::io::{self, BufRead, BufReader, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
use std::time::Duration;
use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, NO_ERROR};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GetExtendedTcpTable, GetExtendedUdpTable, TCP_TABLE_OWNER_PID_LISTENER, UDP_TABLE_OWNER_PID,
};

const AF_INET: u32 = 2;
const AF_INET6: u32 = 23;
/// The System process, which owns http.sys listeners.
const HTTP_SYS: u32 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    Tcp,
    Udp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Listener {
    pub protocol: Protocol,
    pub port: u16,
    pub pid: u32,
}

/// Every TCP listener and UDP endpoint on the machine with its owning PID.
pub fn listeners() -> io::Result<Vec<Listener>> {
    let mut all = Vec::new();
    // Row sizes of MIB_{TCP,TCP6,UDP,UDP6}ROW_OWNER_PID and the offsets of
    // their local port and owning PID fields.
    for (protocol, family, row, port_at, pid_at) in [
        (Protocol::Tcp, AF_INET, 24, 8, 20),
        (Protocol::Tcp, AF_INET6, 56, 20, 52),
        (Protocol::Udp, AF_INET, 12, 4, 8),
        (Protocol::Udp, AF_INET6, 28, 20, 24),
    ] {
        let table = read_table(protocol, family)?;
        let count = u32::from_ne_bytes(table[..4].try_into().unwrap()) as usize;
        for index in 0..count {
            let base = 4 + index * row;
            let Some(entry) = table.get(base..base + row) else {
                return Err(io::Error::other("truncated listener table"));
            };
            let raw_port = u32::from_ne_bytes(entry[port_at..port_at + 4].try_into().unwrap());
            // The port is stored in network byte order in the low 16 bits.
            let port = u16::from_be_bytes([raw_port as u8, (raw_port >> 8) as u8]);
            let pid = u32::from_ne_bytes(entry[pid_at..pid_at + 4].try_into().unwrap());
            all.push(Listener {
                protocol,
                port,
                pid,
            });
        }
    }
    Ok(all)
}

fn read_table(protocol: Protocol, family: u32) -> io::Result<Vec<u8>> {
    let mut size = 0u32;
    for _ in 0..8 {
        let mut buffer = vec![0u8; size.max(4) as usize];
        // SAFETY: buffer has `size` writable bytes (or 4 for the size probe).
        let status = unsafe {
            match protocol {
                Protocol::Tcp => GetExtendedTcpTable(
                    buffer.as_mut_ptr().cast(),
                    &mut size,
                    0,
                    family,
                    TCP_TABLE_OWNER_PID_LISTENER,
                    0,
                ),
                Protocol::Udp => GetExtendedUdpTable(
                    buffer.as_mut_ptr().cast(),
                    &mut size,
                    0,
                    family,
                    UDP_TABLE_OWNER_PID,
                    0,
                ),
            }
        };
        match status {
            NO_ERROR => return Ok(buffer),
            ERROR_INSUFFICIENT_BUFFER => continue,
            code => return Err(io::Error::from_raw_os_error(code as i32)),
        }
    }
    Err(io::Error::other("the listener table kept growing"))
}

pub struct Ports {
    pub remote: u16,
    pub steam: u16,
    pub game: u16,
}

impl Ports {
    fn all(&self) -> [(Protocol, u16, &'static str); 3] {
        [
            (Protocol::Tcp, self.remote, "native API"),
            (Protocol::Udp, self.steam, "steam"),
            (Protocol::Udp, self.game, "game"),
        ]
    }

    /// Refuse a launch when any port has a current owner.
    pub fn preflight(&self) -> Result<(), String> {
        let table = listeners().map_err(|error| format!("cannot read listener tables: {error}"))?;
        for (protocol, port, label) in self.all() {
            if let Some(owner) = table
                .iter()
                .find(|entry| entry.protocol == protocol && entry.port == port)
            {
                return Err(format!(
                    "{label} port {port} is unavailable: already owned by pid {}",
                    owner.pid
                ));
            }
        }
        for (address, protocol, port, label) in self.bind_probes() {
            probe_bind(protocol, address, port)
                .map_err(|error| format!("{label} port {port} is unavailable: {error}"))?;
        }
        Ok(())
    }

    /// Every bind the preflight tries: the three ports on loopback, and the
    /// TCP port on the wildcard address. No UDP bind on the wildcard (see the
    /// module notes on the firewall prompt).
    fn bind_probes(&self) -> Vec<(Ipv4Addr, Protocol, u16, &'static str)> {
        let all = self.all();
        let loopback = all
            .iter()
            .map(|&(protocol, port, label)| (Ipv4Addr::LOCALHOST, protocol, port, label));
        let wildcard = all
            .iter()
            .filter(|(protocol, _, _)| *protocol == Protocol::Tcp)
            .map(|&(protocol, port, label)| (Ipv4Addr::UNSPECIFIED, protocol, port, label));
        loopback.chain(wildcard).collect()
    }

    /// After launch: the child must own the API listener and no other
    /// process may hold the game or Steam port.
    pub fn verify_owner(&self, child: u32) -> Result<PortOwnership, String> {
        let table = listeners().map_err(|error| format!("cannot read listener tables: {error}"))?;
        let mut ownership = PortOwnership::default();
        for (protocol, port, label) in self.all() {
            let owners: Vec<_> = table
                .iter()
                .filter(|entry| entry.protocol == protocol && entry.port == port)
                .collect();
            // Keen's Remote API is a System.Net.HttpListener, so the kernel
            // HTTP driver (System, PID 4) owns that TCP socket on its behalf.
            let acceptable =
                |pid: u32| pid == child || (protocol == Protocol::Tcp && pid == HTTP_SYS);
            if owners.iter().any(|entry| entry.pid == HTTP_SYS) && protocol == Protocol::Tcp {
                ownership.remote_via_http_sys = true;
            }
            if let Some(foreign) = owners.iter().find(|entry| !acceptable(entry.pid)) {
                return Err(format!(
                    "port collision: {label} port {port} is owned by pid {}, not the child {child}",
                    foreign.pid
                ));
            }
            let owned = !owners.is_empty();
            match protocol {
                Protocol::Tcp if !owned => {
                    return Err(format!(
                        "the child {child} does not own the {label} listener on port {port}"
                    ));
                }
                Protocol::Tcp => ownership.remote = true,
                Protocol::Udp if port == self.steam => ownership.steam = owned,
                Protocol::Udp => ownership.game = owned,
            }
        }
        Ok(ownership)
    }
}

/// What an off-loopback request to Keen's Remote API got.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OffLoopback {
    /// This PC has no non-loopback IPv4 address to try from.
    NoAddress,
    /// Refused, timed out, or http.sys's 400 for a host it doesn't serve.
    Closed(IpAddr),
    /// Something answered for that host: the API is reachable off this PC.
    Answered { address: IpAddr, status: String },
}

/// The address this PC would use to reach the network, if any (see
/// [`crate::policy::lan_ipv4`]: a route lookup, no packet, no bind).
pub fn local_network_address() -> Option<IpAddr> {
    let address = crate::policy::lan_ipv4()?;
    (!address.is_loopback()).then_some(IpAddr::V4(address))
}

/// Bind a socket to `address:port` and close it, never listening. A bind
/// meets the same holders a listen would (`WSAEADDRINUSE`, or `WSAEACCES`
/// for an excluded port range), but only a listen on a non-loopback address
/// raises the firewall prompt. Like std's own binds, no `SO_REUSEADDR`.
fn probe_bind(protocol: Protocol, address: Ipv4Addr, port: u16) -> io::Result<()> {
    use socket2::{Domain, Socket, Type};
    let kind = match protocol {
        Protocol::Tcp => Type::STREAM,
        Protocol::Udp => Type::DGRAM,
    };
    let socket = Socket::new(Domain::IPV4, kind, None)?;
    socket.bind(&SocketAddr::from((address, port)).into())
}

/// Ask the Remote API port on this PC's network address, the way another
/// machine would. Keen's API is a `System.Net.HttpListener`: http.sys
/// accepts TCP on every address for a registered port, so a connection alone
/// proves nothing; what matters is whether a request for that host reaches
/// the application. http.sys answers `400` (invalid hostname) when no
/// registration matches, which is what a loopback-only API gives.
pub fn probe_off_loopback(port: u16, address: Option<IpAddr>) -> OffLoopback {
    let Some(address) = address else {
        return OffLoopback::NoAddress;
    };
    let target = SocketAddr::new(address, port);
    let Ok(mut stream) = TcpStream::connect_timeout(&target, Duration::from_secs(1)) else {
        return OffLoopback::Closed(address);
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    let request = format!(
        "GET /vrageremote/v1/server/ping HTTP/1.1\r\nHost: {target}\r\nConnection: close\r\n\r\n"
    );
    if stream.write_all(request.as_bytes()).is_err() {
        return OffLoopback::Closed(address);
    }
    let mut line = String::new();
    let read = BufReader::new(io::Read::take(&stream, 256)).read_line(&mut line);
    let status = line.split_whitespace().nth(1).unwrap_or("").to_string();
    match read {
        Ok(read) if read > 0 && status != "400" && !status.is_empty() => {
            OffLoopback::Answered { address, status }
        }
        _ => OffLoopback::Closed(address),
    }
}

/// Which of the three ports the child was seen to hold.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct PortOwnership {
    pub remote: bool,
    /// The API listener belongs to http.sys; authenticity then rests on the
    /// HMAC-authenticated readiness check for the expected world.
    pub remote_via_http_sys: bool,
    pub steam: bool,
    pub game: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{TcpListener, UdpSocket};

    fn answer_once(listener: TcpListener, reply: &'static str) -> std::thread::JoinHandle<()> {
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut line = String::new();
                let _ = BufReader::new(&stream).read_line(&mut line);
                let _ = stream.write_all(reply.as_bytes());
            }
        })
    }

    #[test]
    fn the_off_loopback_probe_tells_an_answer_from_http_sys_refusing_the_host() {
        // Played out on two loopback addresses: a listener on this PC's
        // network address would raise the firewall prompt for every new test
        // binary. 127.0.0.2 stands in for "the network address", 127.0.0.1
        // for "this PC only"; the probe treats any address the same.
        let address = IpAddr::V4(Ipv4Addr::new(127, 0, 0, 2));
        assert_eq!(
            probe_off_loopback(1, None),
            OffLoopback::NoAddress,
            "no address, nothing to try"
        );
        // Listening on 127.0.0.1 only: nothing on the other address.
        let local = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = local.local_addr().unwrap().port();
        assert_eq!(
            probe_off_loopback(port, Some(address)),
            OffLoopback::Closed(address)
        );
        // http.sys's answer for a host it has no registration for.
        let refusing = TcpListener::bind((address, 0)).unwrap();
        let port = refusing.local_addr().unwrap().port();
        let server = answer_once(
            refusing,
            "HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n",
        );
        assert_eq!(
            probe_off_loopback(port, Some(address)),
            OffLoopback::Closed(address)
        );
        server.join().unwrap();
        // The application answering (even "forbidden") means it is exposed.
        let open = TcpListener::bind((address, 0)).unwrap();
        let port = open.local_addr().unwrap().port();
        let server = answer_once(open, "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n");
        assert_eq!(
            probe_off_loopback(port, Some(address)),
            OffLoopback::Answered {
                address,
                status: "403".into()
            }
        );
        server.join().unwrap();
    }

    #[test]
    fn reports_this_process_as_owner_of_its_listeners() {
        let tcp = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let udp = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let ports = Ports {
            remote: tcp.local_addr().unwrap().port(),
            steam: udp.local_addr().unwrap().port(),
            game: 1,
        };
        let pid = std::process::id();
        let owned = ports.verify_owner(pid).unwrap();
        assert!(owned.remote && owned.steam && !owned.game);
        assert!(
            ports
                .verify_owner(pid + 4)
                .unwrap_err()
                .contains("port collision")
        );
        assert!(ports.preflight().unwrap_err().contains("already owned"));
        drop(tcp);
        drop(udp);
    }

    /// Three loopback ports, bound and let go: free for the moment.
    fn free_ports() -> Ports {
        let tcp = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let steam = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let game = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        Ports {
            remote: tcp.local_addr().unwrap().port(),
            steam: steam.local_addr().unwrap().port(),
            game: game.local_addr().unwrap().port(),
        }
    }

    #[test]
    fn the_preflight_never_binds_udp_on_the_network_and_leaves_nothing_behind() {
        let ports = free_ports();
        let probes = ports.bind_probes();
        assert_eq!(probes.len(), 4, "{probes:?}");
        for (address, protocol, port, _) in &probes {
            assert!(
                address.is_loopback() || *protocol == Protocol::Tcp,
                "a UDP bind on {address}:{port} can raise the firewall prompt"
            );
        }
        assert!(
            probes.iter().any(|(address, protocol, _, _)| {
                address.is_unspecified() && *protocol == Protocol::Tcp
            }),
            "the TCP port is still checked on the wildcard address"
        );
        ports.preflight().unwrap();
        let table = listeners().unwrap();
        for (protocol, port, _) in ports.all() {
            assert!(
                !table
                    .iter()
                    .any(|entry| entry.protocol == protocol && entry.port == port),
                "{protocol:?} {port} is still held after the preflight"
            );
        }
    }

    #[test]
    fn a_bound_but_not_listening_socket_is_still_a_collision() {
        // It never listens, so it is not in the listener table: only the
        // bind probe can see it.
        use socket2::{Domain, Socket, Type};
        let mut ports = free_ports();
        let held = Socket::new(Domain::IPV4, Type::STREAM, None).unwrap();
        held.bind(&SocketAddr::from((Ipv4Addr::LOCALHOST, 0)).into())
            .unwrap();
        ports.remote = held.local_addr().unwrap().as_socket().unwrap().port();
        let refused = ports.preflight().unwrap_err();
        assert!(
            refused.starts_with(&format!("native API port {} is unavailable", ports.remote)),
            "{refused}"
        );
        drop(held);
        ports.preflight().unwrap();
    }

    #[test]
    fn the_network_address_is_a_route_lookup_and_never_loopback() {
        if let Some(address) = local_network_address() {
            assert!(!address.is_loopback() && !address.is_unspecified());
        }
    }
}
