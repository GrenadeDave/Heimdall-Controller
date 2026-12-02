//! L5-07 LOW: the operator token file's access control.
//!
//! - A token file the Controller creates itself gets its own protected DACL:
//!   full access for this account and SYSTEM, nothing inherited
//!   (`D:P(A;;FA;;;<user>)(A;;FA;;;SY)`, the same rule as L4's bridge file
//!   and `Start-Heimdall.ps1`'s `Protect-File`).
//! - For an existing file, [`readers_beyond_owner`] lists every account
//!   other than this one, SYSTEM and Administrators that may read it. The
//!   Controller warns on startup when the list is not empty (it does not
//!   refuse: lab folders inherit broad ACLs, and the release start script
//!   protects the file itself).

use std::io;
use std::path::Path;

/// SIDs that may always read the token: SYSTEM and the Administrators group
/// (administrators can take ownership of any file anyway).
pub const TRUSTED_SIDS: [&str; 2] = ["S-1-5-18", "S-1-5-32-544"];

/// Create `path` new (it must not exist) readable only by this account and
/// SYSTEM, and write `bytes` to it, flushed.
#[cfg(windows)]
pub fn create_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::FromRawHandle;
    use windows_sys::Win32::Foundation::{GENERIC_WRITE, INVALID_HANDLE_VALUE, LocalFree};
    use windows_sys::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
    use windows_sys::Win32::Storage::FileSystem::{CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_NORMAL};

    let sid = current_user_sid()?;
    let sddl: Vec<u16> = format!("D:P(A;;FA;;;{sid})(A;;FA;;;SY)")
        .encode_utf16()
        .chain([0])
        .collect();
    let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    // SAFETY: sddl is NUL-terminated; descriptor is LocalFree'd below.
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor,
        bInheritHandle: 0,
    };
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: wide is NUL-terminated and attributes holds a valid descriptor.
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            GENERIC_WRITE,
            0,
            &attributes,
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            std::ptr::null_mut(),
        )
    };
    let error = io::Error::last_os_error();
    // SAFETY: descriptor came from the conversion above.
    unsafe { LocalFree(descriptor) };
    if handle == INVALID_HANDLE_VALUE {
        return Err(error);
    }
    // SAFETY: a fresh, owned file handle.
    let mut file = unsafe { std::fs::File::from_raw_handle(handle) };
    file.write_all(bytes)?;
    file.sync_all()
}

#[cfg(not(windows))]
pub fn create_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// Accounts beyond this one, SYSTEM and Administrators that the file's DACL
/// lets read it, as SID strings. A missing (null) DACL lets everyone in and
/// is reported as `S-1-1-0` (Everyone).
#[cfg(windows)]
pub fn readers_beyond_owner(path: &Path) -> io::Result<Vec<String>> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{ERROR_SUCCESS, GENERIC_ALL, GENERIC_READ, LocalFree};
    use windows_sys::Win32::Security::Authorization::{GetNamedSecurityInfoW, SE_FILE_OBJECT};
    use windows_sys::Win32::Security::{
        ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, DACL_SECURITY_INFORMATION, GetAce, INHERIT_ONLY_ACE,
        PSECURITY_DESCRIPTOR,
    };
    use windows_sys::Win32::Storage::FileSystem::FILE_READ_DATA;
    // ACCESS_ALLOWED_ACE_TYPE and MAXIMUM_ALLOWED (winnt.h).
    const ALLOWED: u8 = 0;
    const MAXIMUM_ALLOWED: u32 = 0x0200_0000;

    let owner = current_user_sid()?;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    // SAFETY: wide is NUL-terminated; descriptor is LocalFree'd below and
    // dacl points into it.
    let status = unsafe {
        GetNamedSecurityInfoW(
            wide.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut dacl,
            std::ptr::null_mut(),
            &mut descriptor,
        )
    };
    if status != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    let mut readers = Vec::new();
    if dacl.is_null() {
        readers.push("S-1-1-0".to_string());
    } else {
        // SAFETY: dacl is a valid ACL inside descriptor.
        let count = u32::from(unsafe { (*dacl).AceCount });
        for index in 0..count {
            let mut ace: *mut core::ffi::c_void = std::ptr::null_mut();
            // SAFETY: index is below AceCount.
            if unsafe { GetAce(dacl, index, &mut ace) } == 0 || ace.is_null() {
                continue;
            }
            // SAFETY: every ACE starts with an ACE_HEADER.
            let header = unsafe { &*(ace as *const ACE_HEADER) };
            if header.AceType != ALLOWED || u32::from(header.AceFlags) & INHERIT_ONLY_ACE != 0 {
                continue;
            }
            // SAFETY: an access-allowed ACE has this layout; its SID starts
            // at SidStart and lies within the ACE.
            let allowed = unsafe { &*(ace as *const ACCESS_ALLOWED_ACE) };
            if allowed.Mask & (FILE_READ_DATA | GENERIC_READ | GENERIC_ALL | MAXIMUM_ALLOWED) == 0 {
                continue;
            }
            let sid_ptr = (&allowed.SidStart as *const u32).cast_mut().cast();
            let Ok(sid) = sid_text(sid_ptr) else { continue };
            if sid != owner && !TRUSTED_SIDS.contains(&sid.as_str()) && !readers.contains(&sid) {
                readers.push(sid);
            }
        }
    }
    // SAFETY: descriptor came from GetNamedSecurityInfoW.
    unsafe { LocalFree(descriptor) };
    Ok(readers)
}

#[cfg(not(windows))]
pub fn readers_beyond_owner(path: &Path) -> io::Result<Vec<String>> {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(path)?.permissions().mode();
    Ok(if mode & 0o044 != 0 {
        vec![format!("mode {:o}", mode & 0o777)]
    } else {
        Vec::new()
    })
}

#[cfg(windows)]
fn sid_text(sid: windows_sys::Win32::Security::PSID) -> io::Result<String> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
    let mut text = std::ptr::null_mut();
    // SAFETY: sid is a valid SID; the string is LocalFree'd below.
    if unsafe { ConvertSidToStringSidW(sid, &mut text) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: text is a NUL-terminated wide string from the API.
    let value = unsafe {
        let mut end = 0;
        while *text.add(end) != 0 {
            end += 1;
        }
        let value = String::from_utf16_lossy(std::slice::from_raw_parts(text, end));
        LocalFree(text.cast());
        value
    };
    Ok(value)
}

/// This process's user SID (`S-1-5-21-…`).
#[cfg(windows)]
pub fn current_user_sid() -> io::Result<String> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: the pseudo-handle is always valid; token receives an owned handle.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: token is a fresh owned handle.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    let mut length = 0u32;
    // SAFETY: a size query with a null buffer.
    unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            std::ptr::null_mut(),
            0,
            &mut length,
        )
    };
    let mut buffer = vec![0u64; (length as usize).div_ceil(8).max(1)];
    // SAFETY: buffer has at least `length` bytes and 8-byte alignment.
    if unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            buffer.as_mut_ptr().cast(),
            length,
            &mut length,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the buffer now holds a TOKEN_USER.
    let user = unsafe { &*(buffer.as_ptr() as *const TOKEN_USER) };
    sid_text(user.User.Sid)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> std::path::PathBuf {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "heimdall-token-{name}-{}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn a_created_token_file_is_readable_by_nobody_else_and_create_never_overwrites() {
        let root = scratch("create");
        let path = root.join("operator.token");
        create_private(&path, b"secret").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"secret");
        assert_eq!(readers_beyond_owner(&path).unwrap(), Vec::<String>::new());
        assert!(create_private(&path, b"other").is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"secret");
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(windows)]
    #[test]
    fn a_file_others_can_read_is_reported() {
        let root = scratch("open");
        let path = root.join("operator.token");
        std::fs::write(&path, b"secret").unwrap();
        // Grant Users (S-1-5-32-545) read on the file itself.
        let status = std::process::Command::new("icacls")
            .arg(&path)
            .args(["/grant", "*S-1-5-32-545:R"])
            .output()
            .unwrap();
        assert!(status.status.success());
        let readers = readers_beyond_owner(&path).unwrap();
        assert!(
            readers.iter().any(|sid| sid == "S-1-5-32-545"),
            "{readers:?}"
        );
        let _ = std::fs::remove_dir_all(root);
    }
}
