use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::PathBuf;
use windows_sys::Win32::Foundation::{ERROR_INVALID_PARAMETER, FILETIME, HANDLE};
use windows_sys::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    pub pid: u32,
    pub creation_time: u64,
    pub executable: PathBuf,
}

pub fn inspect(pid: u32) -> io::Result<Option<Identity>> {
    if pid == 0 {
        return Ok(None);
    }
    // SAFETY: OpenProcess takes a numeric PID. Transfer its single handle to RAII.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        let error = io::Error::last_os_error();
        return if error.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) {
            Ok(None)
        } else {
            Err(error)
        };
    }
    let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
    read_identity(pid, handle.as_raw_handle())
}

/// Identity read through a handle Heimdall already holds, so a reused PID
/// cannot be confused with the owned process.
pub fn of_owned(child: &crate::job::OwnedProcess) -> io::Result<Option<Identity>> {
    read_identity(child.pid(), child.raw())
}

fn read_identity(pid: u32, raw: HANDLE) -> io::Result<Option<Identity>> {
    let mut creation = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    // SAFETY: The handle remains owned and each output points to a live FILETIME.
    if unsafe { GetProcessTimes(raw, &mut creation, &mut exit, &mut kernel, &mut user) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if exit.dwHighDateTime != 0 || exit.dwLowDateTime != 0 {
        return Ok(None);
    }
    let mut path = vec![0u16; 32_768];
    let mut length = path.len() as u32;
    // SAFETY: The output buffer can hold the number of UTF-16 units passed to the API.
    if unsafe { QueryFullProcessImageNameW(raw, 0, path.as_mut_ptr(), &mut length) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(Some(Identity {
        pid,
        creation_time: (u64::from(creation.dwHighDateTime) << 32)
            | u64::from(creation.dwLowDateTime),
        executable: PathBuf::from(OsString::from_wide(&path[..length as usize])).canonicalize()?,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinguishes_reused_pid_from_the_recorded_process() {
        let mut recorded = inspect(std::process::id()).unwrap().unwrap();
        assert_eq!(
            recorded.executable,
            std::env::current_exe().unwrap().canonicalize().unwrap()
        );
        assert_eq!(inspect(recorded.pid).unwrap().as_ref(), Some(&recorded));
        recorded.creation_time -= 1;
        assert_ne!(inspect(recorded.pid).unwrap().as_ref(), Some(&recorded));
    }
}
