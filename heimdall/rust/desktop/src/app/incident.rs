//! Incident reports (L3-09): the plain-language Markdown file L4's supervisor
//! writes when a server faults (`incident` in `status.json`, slice F). The
//! app shows it in the page; this module reads it safely and turns it into
//! display lines. Only the subset L4 writes is interpreted: headings,
//! paragraphs, bullets and fenced log excerpts.

use std::path::{Path, PathBuf};

/// Largest report the app will read (L4's are a few KB: 25 + 15 + 15 log lines).
const MAX_BYTES: u64 = 512 * 1024;

/// `\\?\C:\…` → `C:\…`; anything else unchanged.
fn without_verbatim(p: &str) -> &str {
    match p.strip_prefix(r"\\?\") {
        Some(rest) if is_drive_path(rest) => rest,
        _ => p,
    }
}

/// `X:\…` with an ASCII drive letter.
fn is_drive_path(p: &str) -> bool {
    let b = p.as_bytes();
    b.len() > 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\'
}

/// Where L4 writes reports: `<[logs] dir>\incidents`, or `<state>\incidents`
/// without a `[logs]` section. The bundle's logs dir is `data\logs`, two
/// levels above the state dir (`data\state\supervisor`).
fn incident_dirs(state_dir: &Path) -> Vec<PathBuf> {
    let mut dirs = vec![state_dir.join("incidents")];
    if let Some(data) = state_dir.parent().and_then(Path::parent) {
        dirs.push(data.join("logs").join("incidents"));
    }
    dirs
}

fn canonical(p: &Path) -> Option<String> {
    let c = std::fs::canonicalize(p).ok()?;
    Some(without_verbatim(&c.to_string_lossy()).to_string())
}

/// Vets the `incident` path from the supervisor's status before anything
/// touches the file system with it (L5-07). Status can be rewritten by a
/// local user while the data folder is unprotected, so:
/// - no UNC (`\\host\…`, `\\?\UNC\…`) or device (`\\.\…`) paths: a share
///   lookup would send the owner's NTLM hash to that host;
/// - no commas or quotes (Explorer parses `/select,a,/root,…`);
/// - a local drive path whose folder is one of the incident folders, compared
///   case-insensitively after canonicalising.
///
/// Returns the canonical path, without `\\?\`.
pub fn vet(path: &str, state_dir: Option<&Path>) -> Result<String, String> {
    let refused = || {
        Err::<String, String>(
            "The incident report path is not one the supervisor writes, so it was not opened."
                .into(),
        )
    };
    if path.contains(',') || path.contains('"') {
        return refused();
    }
    let local = without_verbatim(path);
    if !is_drive_path(local) || local.contains(r"\\") {
        return refused();
    }
    let p = Path::new(local);
    let is_md = p
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("md"));
    if !is_md {
        return Err("The incident report is not a Markdown file.".into());
    }
    let Some(state_dir) = state_dir else {
        return refused();
    };
    let allowed: Vec<String> = incident_dirs(state_dir)
        .iter()
        .filter_map(|d| canonical(d))
        .map(|d| d.to_lowercase())
        .collect();
    let Some(parent) = p.parent().and_then(canonical) else {
        return Err(format!(
            "The incident report is no longer on disk ({local})."
        ));
    };
    if !allowed.contains(&parent.to_lowercase()) {
        return refused();
    }
    let full = canonical(p)
        .ok_or_else(|| format!("The incident report is no longer on disk ({local})."))?;
    if !is_drive_path(&full) || full.contains(',') || full.contains('"') {
        return refused();
    }
    Ok(full)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Title,
    Heading,
    Text,
    Bullet,
    Log,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub kind: Kind,
    pub text: String,
}

/// Reads a report from a path [`vet`] accepted; it must still be a file of
/// sensible size.
pub fn read(vetted: &str) -> Result<Vec<Line>, String> {
    let p = Path::new(vetted);
    let meta = std::fs::metadata(p)
        .map_err(|_| format!("The incident report is no longer on disk ({vetted})."))?;
    if !meta.is_file() || meta.len() > MAX_BYTES {
        return Err("The incident report is not a readable file.".into());
    }
    let bytes =
        std::fs::read(p).map_err(|e| format!("Could not read the report ({}).", e.kind()))?;
    Ok(parse(&String::from_utf8_lossy(&bytes)))
}

/// Drops inline Markdown marks (`code`, **bold**) and Windows' `\\?\`
/// long-path prefix from display text.
fn plain(text: &str) -> String {
    text.replace("**", "").replace('`', "").replace(r"\\?\", "")
}

pub fn parse(markdown: &str) -> Vec<Line> {
    let mut out: Vec<Line> = Vec::new();
    let mut paragraph: Vec<String> = Vec::new();
    let mut in_log = false;
    let flush = |paragraph: &mut Vec<String>, out: &mut Vec<Line>| {
        if !paragraph.is_empty() {
            out.push(Line {
                kind: Kind::Text,
                text: plain(&paragraph.join(" ")),
            });
            paragraph.clear();
        }
    };
    for raw in markdown.lines() {
        let line = raw.trim_end();
        if line.trim_start().starts_with("```") {
            flush(&mut paragraph, &mut out);
            in_log = !in_log;
            continue;
        }
        if in_log {
            out.push(Line {
                kind: Kind::Log,
                text: line.to_string(),
            });
            continue;
        }
        let t = line.trim();
        if t.is_empty() {
            flush(&mut paragraph, &mut out);
        } else if let Some(h) = t.strip_prefix("# ") {
            flush(&mut paragraph, &mut out);
            out.push(Line {
                kind: Kind::Title,
                text: plain(h),
            });
        } else if let Some(h) = t.strip_prefix("## ").or_else(|| t.strip_prefix("### ")) {
            flush(&mut paragraph, &mut out);
            out.push(Line {
                kind: Kind::Heading,
                text: plain(h),
            });
        } else if let Some(b) = t
            .strip_prefix("- ")
            .or_else(|| t.strip_prefix("* "))
            .or_else(|| numbered(t))
        {
            flush(&mut paragraph, &mut out);
            out.push(Line {
                kind: Kind::Bullet,
                text: plain(b),
            });
        } else {
            paragraph.push(t.to_string());
            // Two trailing spaces are a Markdown hard break: keep the line.
            if raw.ends_with("  ") {
                flush(&mut paragraph, &mut out);
            }
        }
    }
    flush(&mut paragraph, &mut out);
    out
}

/// "1. Do this" → "Do this".
fn numbered(t: &str) -> Option<&str> {
    let (n, rest) = t.split_once(". ")?;
    (!n.is_empty() && n.chars().all(|c| c.is_ascii_digit())).then_some(rest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_report_l4_writes() {
        let md = "# Server `beta` stopped and needs you\n\n**When:** 01:57 UTC  \n**World:** World beta  \n**World may be unsaved:** yes\n\nIt stopped at **01:57 UTC**.\nThe world may be unsaved.\n\nFrom \\\\?\\C:\\x\\log.txt:\n\n## What happened\n\nIt crashed 3 times in 15 minutes.\n\n```\n[Keen] line 1\n  indented line\n```\n\n## What to do\n\n1. Read the log above.\n- Press Start.\n";
        let lines = parse(md);
        assert_eq!(
            lines[0],
            Line {
                kind: Kind::Title,
                text: "Server beta stopped and needs you".into()
            }
        );
        assert_eq!(lines[1].text, "When: 01:57 UTC");
        assert_eq!(lines[2].text, "World: World beta");
        assert_eq!(lines[3].text, "World may be unsaved: yes");
        assert_eq!(
            lines[4],
            Line {
                kind: Kind::Text,
                text: "It stopped at 01:57 UTC. The world may be unsaved.".into()
            }
        );
        assert_eq!(lines[5].text, r"From C:\x\log.txt:");
        assert_eq!(lines[6].kind, Kind::Heading);
        assert_eq!(
            lines[8],
            Line {
                kind: Kind::Log,
                text: "[Keen] line 1".into()
            }
        );
        assert_eq!(lines[9].text, "  indented line");
        assert_eq!(
            lines[11],
            Line {
                kind: Kind::Bullet,
                text: "Read the log above.".into()
            }
        );
        assert_eq!(
            lines[12],
            Line {
                kind: Kind::Bullet,
                text: "Press Start.".into()
            }
        );
    }

    #[test]
    fn only_reports_in_the_incident_folders_are_opened() {
        let root =
            std::env::temp_dir().join(format!("heimdall-l3-incident-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        // The bundle layout: data\state\supervisor and data\logs\incidents.
        let state = root.join("data").join("state").join("supervisor");
        let logs = root.join("data").join("logs").join("incidents");
        std::fs::create_dir_all(state.join("incidents")).unwrap();
        std::fs::create_dir_all(&logs).unwrap();
        let file = logs.join("20261129-015712-beta.md");
        std::fs::write(&file, "# Server `beta` stopped and needs you\n").unwrap();
        let other = root.join("elsewhere.md");
        std::fs::write(&other, "x").unwrap();
        let s = Some(state.as_path());
        let ok = vet(file.to_str().unwrap(), s).unwrap();
        assert!(!ok.starts_with(r"\\?\"));
        assert_eq!(read(&ok).unwrap().len(), 1);
        // The verbatim form L4 writes is accepted too; case doesn't matter.
        assert!(vet(&format!(r"\\?\{}", file.display()), s).is_ok());
        assert!(vet(&file.display().to_string().to_uppercase(), s).is_ok());
        // Outside the incident folders, UNC, device paths, commas, quotes.
        for bad in [
            other.display().to_string(),
            logs.join("..")
                .join("..")
                .join("..")
                .join("elsewhere.md")
                .display()
                .to_string(),
            r"\\host\share\incidents\x.md".to_string(),
            r"\\?\UNC\host\share\x.md".to_string(),
            r"\\.\C:\x.md".to_string(),
            format!("{},/root,C:\\", file.display()),
            format!("{}\"", file.display()),
            r"C:\Windows\win.ini".to_string(),
        ] {
            assert!(vet(&bad, s).is_err(), "{bad}");
        }
        assert!(vet(file.to_str().unwrap(), None).is_err());
        std::fs::remove_dir_all(&root).unwrap();
    }
}
