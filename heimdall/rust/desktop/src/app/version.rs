//! L3-18: the version the About box shows. A release bundle carries
//! `manifest.json` (schema `heimdall.release.v1`, written by
//! dist/Build-Release.ps1) beside `bin\`, with the release's own version
//! (`0.2.0`, `0.2.0-test`, `0.2.0-20261201`). A build from source has none,
//! so it shows the crate version and says so.

use std::path::Path;

use serde_json::Value;

pub const SCHEMA: &str = "heimdall.release.v1";

/// The release version in a manifest's text, if it is a release manifest.
pub fn from_manifest(text: &str) -> Option<String> {
    let value: Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
    if value["schema"] != SCHEMA {
        return None;
    }
    let version = value["version"].as_str()?.trim();
    let ok = !version.is_empty()
        && version.len() <= 64
        && version
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-');
    ok.then(|| version.to_string())
}

/// What About shows: the release's version, or the crate's for a build from
/// source.
pub fn shown(manifest: Option<&str>, crate_version: &str) -> String {
    match manifest.and_then(from_manifest) {
        Some(version) => version,
        None => format!("{crate_version} (built from source)"),
    }
}

/// The bundle's manifest for this executable: `<bundle>\bin\heimdall-desktop.exe`
/// → `<bundle>\manifest.json` (or beside the executable).
pub fn read_manifest(exe: &Path) -> Option<String> {
    let dir = exe.parent()?;
    [
        dir.parent().map(|p| p.join("manifest.json")),
        Some(dir.join("manifest.json")),
    ]
    .into_iter()
    .flatten()
    .find_map(|p| std::fs::read_to_string(p).ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_manifest_version_or_crate_version() {
        let m = r#"{"schema": "heimdall.release.v1", "version": "0.2.0-test", "files": []}"#;
        assert_eq!(from_manifest(m).as_deref(), Some("0.2.0-test"));
        assert_eq!(shown(Some(&format!("\u{feff}{m}")), "0.2.0"), "0.2.0-test");
        assert_eq!(shown(None, "0.2.0"), "0.2.0 (built from source)");
        for bad in [
            r#"{"schema": "other", "version": "9.9.9"}"#,
            r#"{"schema": "heimdall.release.v1", "version": "1.0 <b>"}"#,
            r#"{"schema": "heimdall.release.v1"}"#,
            "not json",
        ] {
            assert_eq!(
                shown(Some(bad), "0.2.0"),
                "0.2.0 (built from source)",
                "{bad}"
            );
        }
    }
}
