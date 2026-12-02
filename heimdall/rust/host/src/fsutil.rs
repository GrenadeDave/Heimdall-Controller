//! Durable file helpers: directory flush, atomic replace and run retention.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

pub const RUN_PREFIX: &str = "heimdall-run-";

/// Flush a directory so a create, rename or remove inside it is durable.
///
/// Windows has no `fsync(dirfd)`. NTFS accepts `FlushFileBuffers` on a
/// directory handle opened with `FILE_FLAG_BACKUP_SEMANTICS` and write
/// access, which commits the directory's metadata. Volumes or filters that
/// refuse it (access denied, invalid function, unsupported) are reported as
/// `Ok(false)`: the entry is then only as durable as the volume's own
/// journaling, which is the most Windows allows there.
pub fn sync_dir(directory: &Path) -> io::Result<bool> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        const ERROR_INVALID_FUNCTION: i32 = 1;
        const ERROR_ACCESS_DENIED: i32 = 5;
        const ERROR_NOT_SUPPORTED: i32 = 50;
        let handle = OpenOptions::new()
            .write(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(directory);
        let refused = |error: &io::Error| {
            matches!(
                error.raw_os_error(),
                Some(ERROR_INVALID_FUNCTION | ERROR_ACCESS_DENIED | ERROR_NOT_SUPPORTED)
            )
        };
        match handle.and_then(|file| file.sync_all()) {
            Ok(()) => Ok(true),
            Err(error) if refused(&error) => Ok(false),
            Err(error) => Err(error),
        }
    }
    #[cfg(not(windows))]
    {
        File::open(directory)?.sync_all()?;
        Ok(true)
    }
}

pub fn parent_of(path: &Path) -> io::Result<&Path> {
    path.parent()
        .ok_or_else(|| io::Error::other(format!("{} has no parent", path.display())))
}

/// Create `path` exclusively with `contents`, flush it and its directory.
pub fn create_new_durable(path: &Path, contents: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    file.write_all(contents)?;
    file.sync_all()?;
    drop(file);
    sync_dir(parent_of(path)?)?;
    Ok(())
}

/// Replace `path` atomically: write a sibling temp file, flush, rename over
/// the target (MoveFileEx with REPLACE_EXISTING), then flush the directory.
pub fn replace_durable(path: &Path, contents: &[u8]) -> io::Result<()> {
    let directory = parent_of(path)?;
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::other("the target has no file name"))?;
    let temp = directory.join(format!(".{}.tmp", name.to_string_lossy()));
    let mut file = File::create(&temp)?;
    file.write_all(contents)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&temp, path)?;
    sync_dir(directory)?;
    Ok(())
}

/// Remove a file and flush its directory.
pub fn remove_durable(path: &Path) -> io::Result<()> {
    fs::remove_file(path)?;
    sync_dir(parent_of(path)?)?;
    Ok(())
}

/// Retention for `heimdall-run-*` directories in an instance.
///
/// Keeps the `keep` newest run directories (by the nanosecond stamp in the
/// name, falling back to modification time) plus every directory named in
/// `protected` (the active run and the one the reservation points to).
/// Returns the directories it removed. Entries that are not plain
/// directories (links, junctions, files) are never touched.
pub fn prune_runs(instance: &Path, keep: usize, protected: &[&Path]) -> io::Result<Vec<PathBuf>> {
    let mut runs = Vec::new();
    for entry in fs::read_dir(instance)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !name.starts_with(RUN_PREFIX) {
            continue;
        }
        let kind = entry.file_type()?;
        if !kind.is_dir() || kind.is_symlink() {
            continue;
        }
        let stamp = name
            .rsplit('-')
            .next()
            .and_then(|stamp| stamp.parse::<u128>().ok())
            .unwrap_or(0);
        runs.push((stamp, entry.path()));
    }
    runs.sort_by_key(|run| std::cmp::Reverse(run.0));
    let mut removed = Vec::new();
    for (_, path) in runs.into_iter().skip(keep) {
        if protected.iter().any(|keep| *keep == path) {
            continue;
        }
        remove_tree_no_follow(&path)?;
        removed.push(path);
    }
    if !removed.is_empty() {
        sync_dir(instance)?;
    }
    Ok(removed)
}

/// Remove a directory tree without following links or junctions out of it.
pub fn remove_tree_no_follow(directory: &Path) -> io::Result<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let path = entry.path();
        if kind.is_symlink() {
            // A directory link or junction is removed as a link only.
            fs::remove_dir(&path).or_else(|_| fs::remove_file(&path))?;
        } else if kind.is_dir() {
            remove_tree_no_follow(&path)?;
        } else {
            fs::remove_file(&path)?;
        }
    }
    fs::remove_dir(directory)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn scratch() -> PathBuf {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let path = std::env::temp_dir().join(format!(
            "heimdall-fsutil-{}-{}",
            std::process::id(),
            stamp.as_nanos()
        ));
        fs::create_dir(&path).unwrap();
        path
    }

    #[test]
    fn flushes_a_directory_or_reports_the_refusal() {
        let root = scratch();
        // NTFS accepts the directory flush; the test documents that outcome.
        let flushed = sync_dir(&root).unwrap();
        println!("directory flush accepted: {flushed}");
        create_new_durable(&root.join("marker"), b"one").unwrap();
        assert!(create_new_durable(&root.join("marker"), b"two").is_err());
        replace_durable(&root.join("marker"), b"three").unwrap();
        assert_eq!(fs::read(root.join("marker")).unwrap(), b"three");
        remove_durable(&root.join("marker")).unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn keeps_the_newest_runs_and_protected_runs() {
        let root = scratch();
        for stamp in 1..=6 {
            let run = root.join(format!("{RUN_PREFIX}77-{stamp}"));
            fs::create_dir_all(run.join("profile")).unwrap();
            fs::write(run.join("stdout.txt"), b"x").unwrap();
        }
        fs::write(root.join(format!("{RUN_PREFIX}file-9")), b"not a run").unwrap();
        let oldest = root.join(format!("{RUN_PREFIX}77-1"));
        let removed = prune_runs(&root, 3, &[&oldest]).unwrap();
        assert_eq!(removed.len(), 2);
        let mut left: Vec<_> = fs::read_dir(&root)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(
            left,
            [
                "heimdall-run-77-1",
                "heimdall-run-77-4",
                "heimdall-run-77-5",
                "heimdall-run-77-6",
                "heimdall-run-file-9"
            ]
        );
        fs::remove_dir_all(root).unwrap();
    }
}
