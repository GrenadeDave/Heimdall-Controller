//! Install channel: which versioned dedicated-server install instances use.
//!
//! An instance spec may name `install_channel = "<channel.toml>"` instead of
//! a fixed `install`. The channel holds `current` (used by every launch),
//! `previous` (the rollback target) and `rejected` builds. Updates never
//! write into an install a server uses: a new build is staged into a new
//! directory, proven on a canary, and promotion or rollback only rewrites
//! this file (atomically). Instances pick the change up at their next launch.

use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

pub const APP_ID: u32 = 298_740;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Channel {
    pub schema: u32,
    pub current: PathBuf,
    pub previous: Option<PathBuf>,
    #[serde(default)]
    pub rejected: Vec<PathBuf>,
}

impl Channel {
    pub fn load(path: &Path) -> Result<Self, String> {
        let mut text = String::new();
        fs::File::open(path)
            .and_then(|file| file.take(64 * 1024).read_to_string(&mut text))
            .map_err(|error| {
                format!(
                    "cannot read the install channel {}: {error}",
                    path.display()
                )
            })?;
        let channel: Self = toml::from_str(text.trim_start_matches('\u{feff}'))
            .map_err(|error| format!("invalid install channel: {}", error.message()))?;
        if channel.schema != 1 {
            return Err(format!(
                "unsupported install channel schema {}",
                channel.schema
            ));
        }
        if !channel.current.is_absolute()
            || channel
                .previous
                .as_ref()
                .is_some_and(|previous| !previous.is_absolute())
        {
            return Err("install channel paths must be absolute".into());
        }
        Ok(channel)
    }

    pub fn store(&self, path: &Path) -> Result<(), String> {
        let text = toml::to_string(self).map_err(|error| error.to_string())?;
        crate::fsutil::replace_durable(path, text.as_bytes())
            .map_err(|error| format!("cannot write the install channel: {error}"))
    }
}

const RUNTIME_MARKER: &str = ".heimdall-runtime";
/// The runtime's seal (L9-01 #12): SHA-256 of every code file at
/// materialize time, checked before each launch.
const RUNTIME_SEAL: &str = ".heimdall-runtime-seal";

/// Files Keen loads as code. These must keep their sealed content and none
/// may be added; anything else (Keen's logs and Steam's config files next to
/// the executable) may change.
fn is_code(relative: &str) -> bool {
    let lower = relative.to_ascii_lowercase();
    [".dll", ".exe", ".config"]
        .iter()
        .any(|extension| lower.ends_with(extension))
}

type CodeFiles = Vec<(String, u64, String)>;

#[derive(Serialize, Deserialize)]
struct RuntimeSeal {
    schema: u32,
    source: String,
    files: CodeFiles,
}

/// Code files under `directory`, as paths relative to `base` with `/`.
/// At the top of a runtime, the `Content` junction and Heimdall's markers are
/// skipped; any other link is refused.
fn walk_code(base: &Path, directory: &Path, files: &mut CodeFiles) -> Result<(), String> {
    for entry in
        fs::read_dir(directory).map_err(|error| format!("{}: {error}", directory.display()))?
    {
        let entry = entry.map_err(|error| error.to_string())?;
        let path = entry.path();
        let kind = entry.file_type().map_err(|error| error.to_string())?;
        let relative = path
            .strip_prefix(base)
            .map_err(|error| error.to_string())?
            .to_string_lossy()
            .replace('\\', "/");
        if directory == base && relative == "Content" {
            continue;
        }
        if kind.is_symlink() {
            return Err(format!("{} is a link", path.display()));
        }
        if kind.is_dir() {
            walk_code(base, &path, files)?;
        } else if is_code(&relative) {
            let size = entry.metadata().map_err(|error| error.to_string())?.len();
            let digest = crate::plugins::sha256_file(&path)
                .map_err(|error| format!("{relative}: {error}"))?;
            files.push((relative, size, digest));
        }
    }
    Ok(())
}

fn runtime_code(runtime: &Path) -> Result<CodeFiles, String> {
    let mut files = Vec::new();
    walk_code(runtime, runtime, &mut files)?;
    files.sort();
    Ok(files)
}

/// The code files a runtime made from `source` must hold: what
/// `materialize` copies (`DedicatedServer64` and the top-level DLLs).
fn source_code(source: &Path) -> Result<CodeFiles, String> {
    let mut files = Vec::new();
    walk_code(source, &source.join("DedicatedServer64"), &mut files)?;
    for entry in fs::read_dir(source).map_err(|error| error.to_string())? {
        let entry = entry.map_err(|error| error.to_string())?;
        let name = entry.file_name().to_string_lossy().to_string();
        if entry.file_type().is_ok_and(|kind| kind.is_file())
            && name.to_ascii_lowercase().ends_with(".dll")
        {
            let size = entry.metadata().map_err(|error| error.to_string())?.len();
            let digest = crate::plugins::sha256_file(&entry.path())
                .map_err(|error| format!("{name}: {error}"))?;
            files.push((name, size, digest));
        }
    }
    files.sort();
    Ok(files)
}

fn write_seal(runtime: &Path, source: &Path, files: CodeFiles) -> Result<(), String> {
    let seal = RuntimeSeal {
        schema: 1,
        source: source.display().to_string(),
        files,
    };
    let bytes = serde_json::to_vec(&seal).map_err(|error| error.to_string())?;
    crate::fsutil::replace_durable(&runtime.join(RUNTIME_SEAL), &bytes)
        .map_err(|error| format!("cannot seal the runtime: {error}"))
}

/// The runtime's code files are exactly the sealed ones (before a launch).
pub fn check_runtime(runtime: &Path) -> Result<(), String> {
    let name = runtime
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_default();
    let mut text = Vec::new();
    fs::File::open(runtime.join(RUNTIME_SEAL))
        .and_then(|file| file.take(16 << 20).read_to_end(&mut text))
        .map_err(|error| format!("runtime {name} has no seal: {error}"))?;
    let seal: RuntimeSeal = serde_json::from_slice(&text)
        .map_err(|_| format!("runtime {name}'s seal is unreadable"))?;
    let actual = runtime_code(runtime)?;
    if actual != seal.files {
        let changed = actual
            .iter()
            .filter(|file| !seal.files.contains(file))
            .map(|file| file.0.clone())
            .chain(
                seal.files
                    .iter()
                    .filter(|file| !actual.contains(file))
                    .map(|file| format!("missing:{}", file.0)),
            )
            .take(5)
            .collect::<Vec<_>>();
        return Err(format!(
            "runtime {name} no longer matches its seal {changed:?}; remove {} and Heimdall makes a fresh copy",
            runtime.display()
        ));
    }
    Ok(())
}

/// A per-instance runtime for `source` under `root`, created on first use:
/// a copy of `DedicatedServer64`, the top-level DLLs and the app manifest,
/// plus a `Content` junction to the source install. Keen's embedded Steam
/// client writes `DedicatedServer64\logs` and `config` next to the
/// executable, so a server must never run from a shared or sealed install
/// directly; it runs from this copy and only reads the install's content.
pub fn materialize(source: &Path, root: &Path) -> Result<PathBuf, String> {
    let source = crate::resolve(source, "source install", true)?;
    let name = source
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("the source install has no directory name")?
        .to_string();
    fs::create_dir_all(root).map_err(|error| format!("cannot create the runtime root: {error}"))?;
    let target = root.join(&name);
    if target.join(RUNTIME_MARKER).is_file() {
        let recorded = fs::read_to_string(target.join(RUNTIME_MARKER)).unwrap_or_default();
        if recorded.trim() != source.display().to_string() {
            return Err(format!("runtime {name} was made from a different install"));
        }
        if target.join(RUNTIME_SEAL).is_file() {
            check_runtime(&target)?;
        } else {
            // Made before runtimes were sealed: seal it only if its code is
            // exactly the install's.
            let expected = source_code(&source)?;
            if runtime_code(&target)? != expected {
                return Err(format!(
                    "runtime {name} has no seal and differs from its install; remove {} and Heimdall makes a fresh copy",
                    target.display()
                ));
            }
            write_seal(&target, &source, expected)?;
        }
        return Ok(target);
    }
    if target.exists() {
        return Err(format!(
            "runtime {} is incomplete; remove it",
            target.display()
        ));
    }
    let partial = root.join(format!(".{name}.partial-{}", std::process::id()));
    if partial.exists() {
        fs::remove_dir_all(&partial).map_err(|error| error.to_string())?;
    }
    let build = (|| {
        copy_tree(
            &source.join("DedicatedServer64"),
            &partial.join("DedicatedServer64"),
        )?;
        for entry in fs::read_dir(&source).map_err(|error| error.to_string())? {
            let entry = entry.map_err(|error| error.to_string())?;
            let file = entry.path();
            if entry.file_type().is_ok_and(|kind| kind.is_file())
                && file
                    .extension()
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("dll"))
            {
                fs::copy(&file, partial.join(entry.file_name()))
                    .map_err(|error| error.to_string())?;
            }
        }
        let manifest = source
            .join("steamapps")
            .join(format!("appmanifest_{APP_ID}.acf"));
        if manifest.is_file() {
            fs::create_dir_all(partial.join("steamapps")).map_err(|error| error.to_string())?;
            fs::copy(
                &manifest,
                partial
                    .join("steamapps")
                    .join(manifest.file_name().unwrap()),
            )
            .map_err(|error| error.to_string())?;
        }
        if source.join("Content").is_dir() {
            junction(&partial.join("Content"), &source.join("Content"))?;
        }
        // Seal what was copied (the install's own code; checked below).
        let sealed = runtime_code(&partial)?;
        if sealed != source_code(&source)? {
            return Err("the copy differs from the install; it changed while copying".into());
        }
        write_seal(&partial, &source, sealed)?;
        fs::write(partial.join(RUNTIME_MARKER), source.display().to_string())
            .map_err(|error| error.to_string())?;
        fs::rename(&partial, &target).map_err(|error| error.to_string())
    })();
    if let Err(error) = build {
        // Unlink the junction before removing the partial copy.
        let _ = fs::remove_dir(partial.join("Content"));
        let _ = fs::remove_dir_all(&partial);
        return Err(format!("cannot materialize the runtime: {error}"));
    }
    let _ = crate::fsutil::sync_dir(root);
    Ok(target)
}

const LAST_USED: &str = ".heimdall-last-used";

/// Record that `runtime` is being launched (for pruning).
pub fn touch_runtime(runtime: &Path) {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    let _ = fs::write(runtime.join(LAST_USED), stamp.to_string());
}

/// Keep the `keep` most recently launched runtimes under `root` (always
/// including `in_use`) and delete the rest. Only directories carrying the
/// runtime marker are considered; each `Content` junction is unlinked before
/// the copy is removed, so the install's content is never touched.
pub fn prune_runtimes(root: &Path, in_use: &Path, keep: usize) -> Result<Vec<PathBuf>, String> {
    let mut runtimes = Vec::new();
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.to_string()),
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let kind = entry.file_type().map_err(|error| error.to_string())?;
        if !kind.is_dir() || kind.is_symlink() || !path.join(RUNTIME_MARKER).is_file() {
            continue;
        }
        let used: u128 = fs::read_to_string(path.join(LAST_USED))
            .ok()
            .and_then(|text| text.trim().parse().ok())
            .unwrap_or(0);
        runtimes.push((used, path));
    }
    runtimes.sort_by_key(|runtime| std::cmp::Reverse(runtime.0));
    let in_use =
        crate::resolve(in_use, "runtime in use", true).unwrap_or_else(|_| in_use.to_path_buf());
    let mut kept = 0;
    let mut removed = Vec::new();
    for (_, path) in runtimes {
        let canonical = path.canonicalize().unwrap_or_else(|_| path.clone());
        if canonical == in_use || kept < keep {
            kept += 1;
            continue;
        }
        let content = path.join("Content");
        if fs::symlink_metadata(&content).is_ok_and(|meta| meta.file_type().is_symlink()) {
            fs::remove_dir(&content)
                .map_err(|error| format!("cannot unlink {}: {error}", content.display()))?;
        }
        if content.exists() {
            return Err(format!(
                "{} is not a junction; runtime kept",
                content.display()
            ));
        }
        crate::fsutil::remove_tree_no_follow(&path)
            .map_err(|error| format!("cannot remove {}: {error}", path.display()))?;
        removed.push(path);
    }
    Ok(removed)
}

fn copy_tree(from: &Path, to: &Path) -> Result<(), String> {
    fs::create_dir_all(to).map_err(|error| error.to_string())?;
    for entry in fs::read_dir(from).map_err(|error| format!("{}: {error}", from.display()))? {
        let entry = entry.map_err(|error| error.to_string())?;
        let kind = entry.file_type().map_err(|error| error.to_string())?;
        let path = entry.path();
        if kind.is_symlink() {
            return Err(format!("{} is a link; refusing to copy it", path.display()));
        }
        if kind.is_dir() {
            copy_tree(&path, &to.join(entry.file_name()))?;
        } else {
            fs::copy(&path, to.join(entry.file_name())).map_err(|error| error.to_string())?;
        }
    }
    Ok(())
}

#[cfg(windows)]
fn junction(link: &Path, target: &Path) -> Result<(), String> {
    // The full System32 path: a bare name searches the program's own folder
    // first (L9-01 #14).
    let system_root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let cmd = Path::new(&system_root).join("System32").join("cmd.exe");
    let status = std::process::Command::new(cmd)
        .args(["/d", "/c", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map_err(|error| error.to_string())?;
    if !status.success() || !link.is_dir() {
        return Err("cannot create the Content junction".into());
    }
    Ok(())
}

#[cfg(not(windows))]
fn junction(link: &Path, target: &Path) -> Result<(), String> {
    std::os::unix::fs::symlink(target, link).map_err(|error| error.to_string())
}

/// The Steam build ID recorded in an install's app manifest.
pub fn build_id(install: &Path) -> Option<String> {
    let manifest = install
        .join("steamapps")
        .join(format!("appmanifest_{APP_ID}.acf"));
    let text = fs::read_to_string(manifest).ok()?;
    vdf_value(&text, "buildid")
}

/// First `"key" "value"` pair in Valve KeyValues text.
pub fn vdf_value(text: &str, key: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let mut parts = line.split('"').filter(|part| !part.trim().is_empty());
        (parts.next()? == key)
            .then(|| parts.next().map(str::to_string))
            .flatten()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn materializes_a_runtime_with_a_content_junction_and_never_deletes_through_it() {
        let root = std::env::temp_dir().join(format!(
            "heimdall-runtime-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let source = root.join("298740-1-1");
        fs::create_dir_all(source.join("DedicatedServer64/sub")).unwrap();
        fs::create_dir_all(source.join("Content/Data")).unwrap();
        fs::create_dir_all(source.join("steamapps")).unwrap();
        fs::write(
            source.join("DedicatedServer64/SpaceEngineersDedicated.exe"),
            b"x",
        )
        .unwrap();
        fs::write(source.join("DedicatedServer64/sub/a.dll"), b"a").unwrap();
        fs::write(source.join("top.dll"), b"t").unwrap();
        fs::write(source.join("Content/Data/big.sbc"), b"content").unwrap();
        fs::write(
            source.join("steamapps/appmanifest_298740.acf"),
            "\"buildid\" \"1\"
",
        )
        .unwrap();
        let runtimes = root.join("runtimes");
        let runtime = materialize(&source, &runtimes).unwrap();
        assert_eq!(materialize(&source, &runtimes).unwrap(), runtime);
        assert!(runtime.join("DedicatedServer64/sub/a.dll").is_file());
        assert!(runtime.join("top.dll").is_file());
        assert_eq!(build_id(&runtime).as_deref(), Some("1"));
        let content = fs::symlink_metadata(runtime.join("Content")).unwrap();
        assert!(
            content.file_type().is_symlink(),
            "Content is not a junction"
        );
        assert_eq!(
            fs::read(runtime.join("Content/Data/big.sbc")).unwrap(),
            b"content"
        );
        // Writes into the runtime's DedicatedServer64 never reach the source.
        fs::write(runtime.join("DedicatedServer64/log.txt"), b"log").unwrap();
        assert!(!source.join("DedicatedServer64/log.txt").exists());

        // L9-01 #12: the runtime is sealed. Logs may come and go, but a
        // changed, added or removed code file stops the next launch.
        check_runtime(&runtime).unwrap();
        assert_eq!(materialize(&source, &runtimes).unwrap(), runtime);
        let dll = runtime.join("DedicatedServer64/sub/a.dll");
        fs::write(&dll, b"planted").unwrap();
        let error = materialize(&source, &runtimes).unwrap_err();
        assert!(
            error.contains("no longer matches its seal") && error.contains("sub/a.dll"),
            "{error}"
        );
        fs::write(&dll, b"a").unwrap();
        fs::write(runtime.join("DedicatedServer64/version.dll"), b"x").unwrap();
        assert!(check_runtime(&runtime).unwrap_err().contains("version.dll"));
        fs::remove_file(runtime.join("DedicatedServer64/version.dll")).unwrap();
        fs::write(runtime.join("DedicatedServer64/Keen.exe.config"), b"<x/>").unwrap();
        assert!(
            check_runtime(&runtime).is_err(),
            "a binding config is code too"
        );
        fs::remove_file(runtime.join("DedicatedServer64/Keen.exe.config")).unwrap();
        fs::remove_file(runtime.join("top.dll")).unwrap();
        assert!(
            check_runtime(&runtime)
                .unwrap_err()
                .contains("missing:top.dll")
        );
        fs::write(runtime.join("top.dll"), b"t").unwrap();
        check_runtime(&runtime).unwrap();

        // A runtime made before seals existed is sealed if it equals its
        // install, and refused if it does not.
        fs::remove_file(runtime.join(RUNTIME_SEAL)).unwrap();
        fs::write(&dll, b"planted").unwrap();
        let error = materialize(&source, &runtimes).unwrap_err();
        assert!(error.contains("no seal and differs"), "{error}");
        fs::write(&dll, b"a").unwrap();
        assert_eq!(materialize(&source, &runtimes).unwrap(), runtime);
        assert!(runtime.join(RUNTIME_SEAL).is_file());
        check_runtime(&runtime).unwrap();
        // Cleanup unlinks the junction first; the source content survives.
        fs::remove_dir(runtime.join("Content")).unwrap();
        fs::remove_dir_all(&runtimes).unwrap();
        assert!(source.join("Content/Data/big.sbc").is_file());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reads_build_ids_and_round_trips_a_channel() {
        let acf = "\"AppState\"\n{\n\t\"appid\"\t\t\"298740\"\n\t\"buildid\"\t\t\"26815074\"\n}";
        assert_eq!(vdf_value(acf, "buildid").as_deref(), Some("26815074"));
        assert_eq!(vdf_value(acf, "missing"), None);
        let directory = std::env::temp_dir().join(format!(
            "heimdall-channel-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&directory).unwrap();
        let path = directory.join("channel.toml");
        let channel = Channel {
            schema: 1,
            current: directory.join("298740-2"),
            previous: Some(directory.join("298740-1")),
            rejected: vec![],
        };
        channel.store(&path).unwrap();
        assert_eq!(Channel::load(&path).unwrap(), channel);
        fs::write(&path, "schema = 1\ncurrent = \"relative\"\n").unwrap();
        assert!(Channel::load(&path).unwrap_err().contains("absolute"));
        fs::remove_dir_all(directory).unwrap();
    }
}
