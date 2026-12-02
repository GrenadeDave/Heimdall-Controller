//! Log housekeeping: size-capped rotation, tails for incident reports, and
//! `heimdall-host launch`, which starts a program with no window and its
//! output appended to a log file.
//!
//! Rotation is copy-then-truncate. It is safe only because every writer
//! opens its log in append mode (`FILE_APPEND_DATA` without
//! `FILE_WRITE_DATA`): after the truncation each writer's next write lands
//! at the new end of the file, not at its old offset. `launch` and the
//! supervisor's Keen stdout both open their logs that way.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Opens (creating) `path` for appending only.
pub fn open_append(path: &Path) -> std::io::Result<File> {
    OpenOptions::new().create(true).append(true).open(path)
}

/// `x.log` → `x.<n>.log`; `stdout.txt` → `stdout.<n>.txt`.
fn numbered(path: &Path, n: usize) -> PathBuf {
    let stem = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    let name = match path.extension() {
        Some(extension) => format!("{stem}.{n}.{}", extension.to_string_lossy()),
        None => format!("{stem}.{n}"),
    };
    path.with_file_name(name)
}

/// A file this module produced by rotation (`name.<digits>.ext`).
fn is_rotated(path: &Path) -> bool {
    path.file_stem()
        .and_then(|stem| stem.to_str())
        .and_then(|stem| stem.rsplit_once('.'))
        .is_some_and(|(_, tail)| !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit()))
}

/// If `path` is larger than `max_bytes`, keep its content as `name.1.ext`
/// (older copies shift up to `name.<keep>.ext`; the oldest is dropped) and
/// empty the live file. Returns whether it rotated.
pub fn rotate_if_large(path: &Path, max_bytes: u64, keep: usize) -> std::io::Result<bool> {
    let size = match fs::metadata(path) {
        Ok(metadata) => metadata.len(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    if size <= max_bytes {
        return Ok(false);
    }
    if keep > 0 {
        let _ = fs::remove_file(numbered(path, keep));
        for n in (1..keep).rev() {
            let from = numbered(path, n);
            if from.exists() {
                fs::rename(&from, numbered(path, n + 1))?;
            }
        }
        fs::copy(path, numbered(path, 1))?;
    }
    OpenOptions::new().write(true).open(path)?.set_len(0)?;
    Ok(true)
}

/// Rotates every live `*.log` directly under `dir`. Returns the rotated files.
pub fn sweep(dir: &Path, max_bytes: u64, keep: usize) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut rotated = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let is_log = path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("log"));
        if is_log
            && !is_rotated(&path)
            && entry.file_type().is_ok_and(|kind| kind.is_file())
            && rotate_if_large(&path, max_bytes, keep).unwrap_or(false)
        {
            rotated.push(path);
        }
    }
    rotated
}

/// The last `lines` lines of a text file, reading at most its last 64 KiB.
pub fn tail(path: &Path, lines: usize) -> Vec<String> {
    let Ok(mut file) = File::open(path) else {
        return Vec::new();
    };
    let size = file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
    let start = size.saturating_sub(64 * 1024);
    if file.seek(SeekFrom::Start(start)).is_err() {
        return Vec::new();
    }
    let mut bytes = Vec::new();
    let _ = file.take(64 * 1024).read_to_end(&mut bytes);
    let text = String::from_utf8_lossy(&bytes);
    let mut all: Vec<String> = text
        .lines()
        .skip(usize::from(start > 0))
        .map(|line| line.trim_end().to_string())
        .filter(|line| !line.is_empty())
        .collect();
    let keep_from = all.len().saturating_sub(lines);
    all.drain(..keep_from);
    all
}

/// `heimdall-host launch <log> <exe> [args…]`: start `exe` with no console
/// window, stdin closed, stdout and stderr appended to `log`, outside this
/// process's job where that is allowed. Prints `pid=<n>` and returns at once.
pub fn launch(log: &Path, exe: &Path, args: &[String]) -> Result<u32, String> {
    if let Some(parent) = log.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
    }
    let out =
        open_append(log).map_err(|error| format!("cannot open {}: {error}", log.display()))?;
    let err = out.try_clone().map_err(|error| error.to_string())?;
    let build = |flags: u32| {
        let mut command = Command::new(exe);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(
                out.try_clone()
                    .map(Stdio::from)
                    .unwrap_or_else(|_| Stdio::null()),
            )
            .stderr(
                err.try_clone()
                    .map(Stdio::from)
                    .unwrap_or_else(|_| Stdio::null()),
            );
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(flags);
        }
        #[cfg(not(windows))]
        let _ = flags;
        command
    };
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    let base = CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP;
    // Our own stdin/stdout/stderr are usually the caller's pipes, inherited
    // as inheritable handles. CreateProcess (bInheritHandles = TRUE) would pass
    // them on, and the caller (PowerShell capturing `pid=`) would then wait
    // for end-of-output until the long-lived child exits. Keep them to us.
    disinherit_std_handles();
    // A Task Scheduler task runs in a job; leave it if allowed so Heimdall
    // outlives the task. If the job forbids breakaway, start inside it.
    let child = build(base | CREATE_BREAKAWAY_FROM_JOB)
        .spawn()
        .or_else(|_| build(base).spawn())
        .map_err(|error| format!("cannot start {}: {error}", exe.display()))?;
    Ok(child.id())
}

#[cfg(windows)]
fn disinherit_std_handles() {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};
    let handles = [
        std::io::stdin().as_raw_handle(),
        std::io::stdout().as_raw_handle(),
        std::io::stderr().as_raw_handle(),
    ];
    for handle in handles {
        if !handle.is_null() {
            // SAFETY: a handle of this process; failure (no console, invalid
            // handle) only means there is nothing to disinherit.
            unsafe { SetHandleInformation(handle as _, HANDLE_FLAG_INHERIT, 0) };
        }
    }
}

#[cfg(not(windows))]
fn disinherit_std_handles() {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "heimdall-logs-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn rotates_under_an_open_append_writer_and_keeps_n_copies() {
        let dir = scratch("rotate");
        let live = dir.join("supervisor-1.log");
        let mut writer = open_append(&live).unwrap();
        for round in 1..=4u8 {
            writer.write_all(&vec![b'0' + round; 2000]).unwrap();
            writer.flush().unwrap();
            assert_eq!(sweep(&dir, 1000, 2), vec![live.clone()]);
            assert_eq!(fs::metadata(&live).unwrap().len(), 0);
        }
        // The writer keeps appending at the (new) end, not its old offset.
        writer.write_all(b"after\n").unwrap();
        writer.flush().unwrap();
        assert_eq!(fs::read(&live).unwrap(), b"after\n");
        // Newest copy is .1, older .2; the two before that were dropped.
        assert_eq!(
            fs::read(dir.join("supervisor-1.1.log")).unwrap(),
            vec![b'4'; 2000]
        );
        assert_eq!(
            fs::read(dir.join("supervisor-1.2.log")).unwrap(),
            vec![b'3'; 2000]
        );
        assert!(!dir.join("supervisor-1.3.log").exists());
        // Rotated copies are never rotated again, and small files are left alone.
        assert!(sweep(&dir, 1000, 2).is_empty());
        assert!(is_rotated(&dir.join("stdout.1.txt")));
        assert!(!is_rotated(&dir.join("controller-20261128-101010.log")));
        assert_eq!(
            numbered(&dir.join("stdout.txt"), 3),
            dir.join("stdout.3.txt")
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn tails_the_last_lines() {
        let dir = scratch("tail");
        let file = dir.join("x.log");
        let text: String = (1..=100).map(|n| format!("line {n}\n")).collect();
        fs::write(&file, text).unwrap();
        assert_eq!(tail(&file, 3), vec!["line 98", "line 99", "line 100"]);
        assert!(tail(&dir.join("missing.log"), 3).is_empty());
        let _ = fs::remove_dir_all(dir);
    }
}
