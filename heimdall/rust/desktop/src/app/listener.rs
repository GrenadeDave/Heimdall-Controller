//! Who is listening on a loopback port, before the operator token goes there
//! (L5-07 security review, MEDIUM).
//!
//! The app sends `Authorization: Bearer <operator token>` to 127.0.0.1. If the
//! Controller or supervisor is down, another local user could bind that port
//! and log the token. So before sending it, the app checks the listener:
//! - it must be owned by a process running as **the same Windows user** as
//!   this app (another account's process cannot be opened for its token, or
//!   has a different user SID);
//! - for the supervisor's operator API it must also be **the process that
//!   `control.json` names**.
//!
//! The token itself never leaves this process unless both hold.

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GetExtendedTcpTable, MIB_TCPROW_OWNER_PID, TCP_TABLE_OWNER_PID_LISTENER,
};
use windows_sys::Win32::Networking::WinSock::AF_INET;
use windows_sys::Win32::Security::{
    EqualSid, GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
};

/// The PID that owns a TCP listener on 127.0.0.1:`port` (or 0.0.0.0:`port`).
pub fn owner_pid(port: u16) -> Option<u32> {
    let mut size = 0u32;
    // SAFETY: first call sizes the buffer; the second fills it. The table is
    // read only within `size` bytes, as a header u32 and then rows.
    unsafe {
        GetExtendedTcpTable(
            std::ptr::null_mut(),
            &mut size,
            0,
            AF_INET as u32,
            TCP_TABLE_OWNER_PID_LISTENER,
            0,
        );
        if size == 0 {
            return None;
        }
        let mut buf = vec![0u8; size as usize + 256];
        size = buf.len() as u32;
        if GetExtendedTcpTable(
            buf.as_mut_ptr().cast(),
            &mut size,
            0,
            AF_INET as u32,
            TCP_TABLE_OWNER_PID_LISTENER,
            0,
        ) != 0
        {
            return None;
        }
        let count = u32::from_ne_bytes(buf[0..4].try_into().ok()?) as usize;
        let row = std::mem::size_of::<MIB_TCPROW_OWNER_PID>();
        for i in 0..count {
            let at = 4 + i * row;
            if at + row > buf.len() {
                break;
            }
            let r: MIB_TCPROW_OWNER_PID = std::ptr::read_unaligned(buf.as_ptr().add(at).cast());
            // Port: network byte order in the low 16 bits. Address: network order.
            let p = u16::from_be((r.dwLocalPort & 0xffff) as u16);
            let addr = u32::from_be(r.dwLocalAddr);
            if p == port && (addr == 0x7f00_0001 || addr == 0) {
                return Some(r.dwOwningPid);
            }
        }
    }
    None
}

struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: a handle this module opened.
        unsafe { CloseHandle(self.0) };
    }
}

/// The user SID bytes of a process's token, if it can be read.
fn user_sid(process: HANDLE) -> Option<Vec<u8>> {
    // SAFETY: token opened and closed here; the buffer is sized by the first call.
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(process, TOKEN_QUERY, &mut token) == 0 {
            return None;
        }
        let token = Handle(token);
        let mut len = 0u32;
        GetTokenInformation(token.0, TokenUser, std::ptr::null_mut(), 0, &mut len);
        if len == 0 {
            return None;
        }
        let mut buf = vec![0u8; len as usize];
        if GetTokenInformation(token.0, TokenUser, buf.as_mut_ptr().cast(), len, &mut len) == 0 {
            return None;
        }
        Some(buf)
    }
}

/// True when `pid` runs as the same Windows user as this app.
pub fn same_user(pid: u32) -> bool {
    // SAFETY: handles opened and closed here; the SIDs point into buffers
    // that live until EqualSid returns.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return false;
        }
        let process = Handle(process);
        let (Some(theirs), Some(ours)) = (user_sid(process.0), user_sid(GetCurrentProcess()))
        else {
            return false;
        };
        let theirs = (*(theirs.as_ptr() as *const TOKEN_USER)).User.Sid;
        let ours = (*(ours.as_ptr() as *const TOKEN_USER)).User.Sid;
        EqualSid(theirs, ours) != 0
    }
}

/// May the operator token be sent to 127.0.0.1:`port`? `expected_pid` is the
/// process that must own the listener (the supervisor's, from control.json).
pub fn check(port: u16, expected_pid: Option<u32>) -> Result<(), String> {
    let Some(pid) = owner_pid(port) else {
        // Nothing listens: the request would fail anyway; don't dial.
        return Err(crate::app::http::Error::NotReachable.describe().into());
    };
    if let Some(expected) = expected_pid
        && pid != expected
    {
        return Err(format!(
            "not sending the operator token: port {port} belongs to process {pid}, not the supervisor's ({expected})"
        ));
    }
    if !same_user(pid) {
        return Err(format!(
            "not sending the operator token: port {port} belongs to another Windows user's process ({pid})"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn a_listener_in_this_process_is_trusted_and_a_free_port_is_not_dialled() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        assert_eq!(owner_pid(port), Some(std::process::id()));
        assert!(same_user(std::process::id()));
        assert!(check(port, None).is_ok());
        assert!(check(port, Some(std::process::id())).is_ok());
        assert!(
            check(port, Some(4))
                .unwrap_err()
                .contains("not the supervisor's")
        );
        drop(listener);
        assert_eq!(
            check(port, None).unwrap_err(),
            crate::app::http::Error::NotReachable.describe()
        );
    }
}
