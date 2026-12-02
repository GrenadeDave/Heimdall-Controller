//! Is a server's UDP port taken?
//!
//! Answered from the system's UDP endpoint table, the way the host's port
//! preflight does (`host/src/ports.rs`). Binding `0.0.0.0:<port>` to find out
//! made Windows Firewall ask the owner to allow `heimdall-migrate.exe` and left
//! a rule behind for every port it tried (L6-09).

use std::io;
use std::net::{Ipv4Addr, UdpSocket};

/// True when any UDP endpoint, IPv4 or IPv6, on any address, holds `port`.
/// Port 0 means "no port configured" and is never in use.
pub fn udp_port_in_use(port: u16) -> bool {
    if port == 0 {
        return false;
    }
    match udp_ports() {
        Ok(ports) => ports.contains(&port),
        // Table unreadable: fall back to a loopback bind, which never makes
        // Windows Firewall prompt. It cannot see a socket bound only to another
        // address, which is why it is the fallback and not the check.
        Err(_) => UdpSocket::bind((Ipv4Addr::LOCALHOST, port)).is_err(),
    }
}

/// Local ports of every UDP endpoint on the machine.
#[cfg(windows)]
fn udp_ports() -> io::Result<Vec<u16>> {
    const AF_INET: u32 = 2;
    const AF_INET6: u32 = 23;
    let mut ports = Vec::new();
    // Row sizes of MIB_UDPROW_OWNER_PID and MIB_UDP6ROW_OWNER_PID and the
    // offset of their local port field.
    for (family, row, port_at) in [(AF_INET, 12, 4), (AF_INET6, 28, 20)] {
        let table = read_udp_table(family)?;
        let count = u32::from_ne_bytes(table[..4].try_into().unwrap()) as usize;
        for index in 0..count {
            let base = 4 + index * row;
            let Some(entry) = table.get(base..base + row) else {
                return Err(io::Error::other("truncated UDP table"));
            };
            let raw = u32::from_ne_bytes(entry[port_at..port_at + 4].try_into().unwrap());
            // Network byte order in the low 16 bits.
            ports.push(u16::from_be_bytes([raw as u8, (raw >> 8) as u8]));
        }
    }
    Ok(ports)
}

#[cfg(windows)]
fn read_udp_table(family: u32) -> io::Result<Vec<u8>> {
    use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, NO_ERROR};
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetExtendedUdpTable, UDP_TABLE_OWNER_PID,
    };
    let mut size = 0u32;
    for _ in 0..8 {
        let mut buffer = vec![0u8; size.max(4) as usize];
        // SAFETY: `buffer` has `size` writable bytes (4 for the size probe),
        // and `size` tells the call how many.
        let status = unsafe {
            GetExtendedUdpTable(
                buffer.as_mut_ptr().cast(),
                &mut size,
                0,
                family,
                UDP_TABLE_OWNER_PID,
                0,
            )
        };
        match status {
            NO_ERROR => return Ok(buffer),
            ERROR_INSUFFICIENT_BUFFER => continue,
            code => return Err(io::Error::from_raw_os_error(code as i32)),
        }
    }
    Err(io::Error::other("the UDP table kept growing"))
}

#[cfg(not(windows))]
fn udp_ports() -> io::Result<Vec<u16>> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "UDP table is read on Windows only",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_port_held_on_loopback_is_in_use_and_free_once_released() {
        // Loopback only: binding it never makes Windows Firewall prompt.
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = socket.local_addr().unwrap().port();
        assert!(udp_port_in_use(port), "held port {port} reads as free");
        #[cfg(windows)]
        assert!(udp_ports().unwrap().contains(&port), "table misses {port}");
        drop(socket);
        assert!(
            !udp_port_in_use(port),
            "released port {port} reads as taken"
        );
    }

    #[test]
    fn no_configured_port_is_never_in_use() {
        assert!(!udp_port_in_use(0));
    }
}
