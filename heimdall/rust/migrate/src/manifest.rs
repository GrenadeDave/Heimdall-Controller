//! A manifest of a world folder (relative path, size, SHA-256 of every file)
//! taken before a migration, and a check that the folder still matches it.
//! This proves the original world was never touched.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

pub const MANIFEST_SCHEMA: &str = "heimdall.migrate.manifest/1";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Manifest {
    pub schema: String,
    pub root: String,
    pub files: Vec<FileEntry>,
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ManifestCheck {
    pub files: usize,
    pub changed: Vec<String>,
    pub missing: Vec<String>,
    pub added: Vec<String>,
    pub ok: bool,
}

fn walk(root: &Path, dir: &Path, out: &mut Vec<FileEntry>) -> Result<(), String> {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .flatten()
        .collect();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        let kind = entry
            .file_type()
            .map_err(|e| format!("{}: {e}", path.display()))?;
        if kind.is_symlink() {
            // Never follow links (a junction could lead into the Keen install).
            continue;
        }
        if kind.is_dir() {
            walk(root, &path, out)?;
        } else {
            let mut file = File::open(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            let mut hasher = Sha256::new();
            let mut buf = vec![0u8; 1 << 20];
            let mut size = 0u64;
            loop {
                let n = file
                    .read(&mut buf)
                    .map_err(|e| format!("{}: {e}", path.display()))?;
                if n == 0 {
                    break;
                }
                size += n as u64;
                hasher.update(&buf[..n]);
            }
            let relative = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            let sha256 = hasher
                .finalize()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            out.push(FileEntry {
                path: relative,
                size,
                sha256,
            });
        }
    }
    Ok(())
}

pub fn manifest(root: &Path) -> Result<Manifest, String> {
    let mut files = Vec::new();
    walk(root, root, &mut files)?;
    Ok(Manifest {
        schema: MANIFEST_SCHEMA.into(),
        root: root.display().to_string(),
        files,
    })
}

pub fn verify_manifest(root: &Path, recorded: &Manifest) -> Result<ManifestCheck, String> {
    let now = manifest(root)?;
    let mut check = ManifestCheck {
        files: recorded.files.len(),
        ..ManifestCheck::default()
    };
    for entry in &recorded.files {
        match now.files.iter().find(|f| f.path == entry.path) {
            None => check.missing.push(entry.path.clone()),
            Some(found) if found != entry => check.changed.push(entry.path.clone()),
            Some(_) => {}
        }
    }
    for entry in &now.files {
        if !recorded.files.iter().any(|f| f.path == entry.path) {
            check.added.push(entry.path.clone());
        }
    }
    check.ok = check.changed.is_empty() && check.missing.is_empty() && check.added.is_empty();
    Ok(check)
}
