//! L4-27: write the owner's view and sync distance into a server's files at
//! its start.
//!
//! Keen loads a world with the world's own settings: `Sandbox_config.sbc`'s
//! `<Settings>` (and the checkpoint's copy in `Sandbox.sbc`). The cfg's
//! `<SessionSettings>` only reach a world through the DS config tool, which
//! writes them into the world too (`ConfigForm.LoadAndUpdateWorldConfiguration`
//! in VRage.Dedicated). So the host writes all three, the same two elements
//! in each, while the server is stopped:
//!
//! * only `<ViewDistance>` and `<SyncDistance>` directly inside the root's
//!   `<SessionSettings>` (cfg) or `<Settings>` (world files) change; every
//!   other byte, the BOM and the line endings stay;
//! * a missing element is added at the end of that section; a file without
//!   the section is left alone (and named in the outcome);
//! * a file is rewritten only when a value differs, atomically
//!   (`fsutil::replace_durable`).
//!
//! Nothing saved at the Controller (`source: server-cfg`), or a Controller
//! that can't be reached, leaves every file as it is: the server starts with
//! the values it already has.

use quick_xml::Reader;
use quick_xml::events::Event;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Distances {
    pub view: u32,
    pub sync: u32,
}

/// The largest file this edits (a checkpoint holds settings, not entities).
const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;

/// Set `ViewDistance` and `SyncDistance` inside the root's `section` child.
/// `Ok(None)`: already those values. `Err`: not well formed, or no section.
pub fn set_in(xml: &str, section: &str, value: Distances) -> Result<Option<String>, String> {
    let targets = [("ViewDistance", value.view), ("SyncDistance", value.sync)];
    let mut reader = Reader::from_str(xml);
    reader.config_mut().check_end_names = true;
    let mut depth = 0usize;
    let mut in_section = false;
    let mut section_seen = false;
    let mut section_end: Option<usize> = None;
    // (target index, start of the value or the whole empty tag, end, empty)
    let mut found: Vec<(usize, usize, usize, bool)> = Vec::new();
    let mut open: Option<(usize, usize)> = None;
    loop {
        let before = reader.buffer_position() as usize;
        let event = reader
            .read_event()
            .map_err(|error| format!("not well-formed XML: {error}"))?;
        let after = reader.buffer_position() as usize;
        match event {
            Event::Start(start) => {
                depth += 1;
                let name = start.name();
                if depth == 2 && !section_seen && name.as_ref() == section.as_bytes() {
                    in_section = true;
                    section_seen = true;
                } else if depth == 3
                    && in_section
                    && let Some(index) = targets
                        .iter()
                        .position(|(target, _)| name.as_ref() == target.as_bytes())
                {
                    open = Some((index, after));
                }
            }
            Event::Empty(empty) => {
                if depth == 1 && !section_seen && empty.name().as_ref() == section.as_bytes() {
                    // `<SessionSettings />`: a section with nothing in it.
                    return Err(format!("<{section}> is empty"));
                }
                if depth == 2
                    && in_section
                    && let Some(index) = targets
                        .iter()
                        .position(|(target, _)| empty.name().as_ref() == target.as_bytes())
                {
                    found.push((index, before, after, true));
                }
            }
            Event::End(_) => {
                if depth == 3
                    && in_section
                    && let Some((index, start)) = open.take()
                {
                    found.push((index, start, before, false));
                }
                if depth == 2 && in_section {
                    in_section = false;
                    section_end = Some(before);
                }
                depth = depth.saturating_sub(1);
            }
            Event::Eof => break,
            _ => {}
        }
    }
    let Some(section_end) = section_end else {
        return Err(format!("no <{section}> section"));
    };
    // One edit per target: the first occurrence wins, like Keen's reader.
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    for (index, (name, wanted)) in targets.iter().enumerate() {
        match found.iter().find(|entry| entry.0 == index) {
            Some(&(_, start, end, empty)) => {
                if empty {
                    edits.push((start, end, format!("<{name}>{wanted}</{name}>")));
                } else if xml[start..end].trim() != wanted.to_string() {
                    edits.push((start, end, wanted.to_string()));
                }
            }
            None => {
                let (at, text) = insertion(xml, section_end, &format!("<{name}>{wanted}</{name}>"));
                edits.push((at, at, text));
            }
        }
    }
    if edits.is_empty() {
        return Ok(None);
    }
    edits.sort_by_key(|edit| (edit.0, edit.1));
    let mut out = String::with_capacity(xml.len() + 64);
    let mut cursor = 0;
    for (start, end, text) in edits {
        out.push_str(&xml[cursor..start]);
        out.push_str(&text);
        cursor = end;
    }
    out.push_str(&xml[cursor..]);
    Ok(Some(out))
}

/// Where and how an added child goes: when the section's closing tag sits on
/// its own line, a new line just above it, indented two spaces deeper than
/// that tag and ended like the file's other lines; otherwise right before the
/// closing tag, inline.
fn insertion(xml: &str, section_end: usize, element: &str) -> (usize, String) {
    let line_start = xml[..section_end].rfind('\n').map(|at| at + 1);
    match line_start {
        Some(start)
            if xml[start..section_end]
                .chars()
                .all(|c| c == ' ' || c == '\t') =>
        {
            let newline = if xml[..start].ends_with("\r\n") {
                "\r\n"
            } else {
                "\n"
            };
            (
                start,
                format!("  {}{element}{newline}", &xml[start..section_end]),
            )
        }
        _ => (section_end, element.to_string()),
    }
}

/// One file's edit: `Ok(true)` rewritten, `Ok(false)` already right.
pub fn apply_file(path: &Path, section: &str, value: Distances) -> Result<bool, String> {
    let size = fs::metadata(path)
        .map_err(|error| format!("cannot read: {error}"))?
        .len();
    if size > MAX_FILE_BYTES {
        return Err(format!("larger than {} MB", MAX_FILE_BYTES / (1024 * 1024)));
    }
    let bytes = fs::read(path).map_err(|error| format!("cannot read: {error}"))?;
    const BOM: &[u8] = b"\xEF\xBB\xBF";
    let (bom, body) = match bytes.strip_prefix(BOM) {
        Some(rest) => (BOM, rest),
        None => (&b""[..], &bytes[..]),
    };
    let text = std::str::from_utf8(body).map_err(|_| "not UTF-8".to_string())?;
    match set_in(text, section, value)? {
        None => Ok(false),
        Some(edited) => {
            let mut out = bom.to_vec();
            out.extend_from_slice(edited.as_bytes());
            crate::fsutil::replace_durable(path, &out)
                .map_err(|error| format!("cannot write: {error}"))?;
            Ok(true)
        }
    }
}

/// What a start did with the distances.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// `applied` (a file changed), `unchanged`, or `failed` (one file or
    /// more could not be edited; the others were).
    pub outcome: &'static str,
    /// File names written (no paths).
    pub written: Vec<String>,
    /// `<file>: <reason>` for each file left as it was.
    pub problems: Vec<String>,
}

/// The files a server reads the two values from, with the section each
/// keeps them in. `Sandbox_config.sbc` only when the world has one.
pub fn targets(configuration: &Path, world: &Path) -> Vec<(PathBuf, &'static str)> {
    let mut files = vec![(configuration.to_path_buf(), "SessionSettings")];
    let world_config = world.join("Sandbox_config.sbc");
    if world_config.is_file() {
        files.push((world_config, "Settings"));
    }
    files.push((world.join("Sandbox.sbc"), "Settings"));
    files
}

pub fn apply(configuration: &Path, world: &Path, value: Distances) -> Outcome {
    let mut written = Vec::new();
    let mut problems = Vec::new();
    for (path, section) in targets(configuration, world) {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        match apply_file(&path, section, value) {
            Ok(true) => written.push(name),
            Ok(false) => {}
            Err(reason) => problems.push(format!("{name}: {reason}")),
        }
    }
    let outcome = if !problems.is_empty() {
        "failed"
    } else if written.is_empty() {
        "unchanged"
    } else {
        "applied"
    };
    Outcome {
        outcome,
        written,
        problems,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const D: Distances = Distances {
        view: 20000,
        sync: 5000,
    };

    #[test]
    fn only_the_two_elements_in_the_root_section_change() {
        let xml = "\u{feff}<?xml version=\"1.0\"?>\r\n<MyConfigDedicated xmlns:xsi=\"x\">\r\n  <SessionSettings>\r\n    <GameMode>Survival</GameMode>\r\n    <ViewDistance>15000</ViewDistance>\r\n    <SyncDistance>3000</SyncDistance>\r\n  </SessionSettings>\r\n  <Other><SyncDistance>1</SyncDistance></Other>\r\n</MyConfigDedicated>\r\n";
        let body = xml.trim_start_matches('\u{feff}');
        let out = set_in(body, "SessionSettings", D).unwrap().unwrap();
        assert_eq!(
            out,
            body.replace("<ViewDistance>15000<", "<ViewDistance>20000<")
                .replace("<SyncDistance>3000<", "<SyncDistance>5000<")
        );
        assert!(out.contains("<Other><SyncDistance>1</SyncDistance></Other>"));
        assert_eq!(set_in(&out, "SessionSettings", D).unwrap(), None);
    }

    #[test]
    fn a_nested_section_of_the_same_name_is_not_the_root_one() {
        // A checkpoint keeps other <Settings> deeper down (block settings).
        let xml = "<MyObjectBuilder_Checkpoint><Gps><Settings><SyncDistance>9</SyncDistance></Settings></Gps><Settings><SyncDistance>3000</SyncDistance><ViewDistance>15000</ViewDistance></Settings></MyObjectBuilder_Checkpoint>";
        let out = set_in(xml, "Settings", D).unwrap().unwrap();
        assert!(out.contains("<Gps><Settings><SyncDistance>9</SyncDistance></Settings></Gps>"));
        assert!(out.contains("<Settings><SyncDistance>5000</SyncDistance><ViewDistance>20000</ViewDistance></Settings>"));
    }

    #[test]
    fn missing_and_empty_elements_are_written_and_indented_like_their_siblings() {
        let xml = "<Root>\n  <Settings>\n    <GameMode>Survival</GameMode>\n    <SyncDistance />\n  </Settings>\n</Root>\n";
        let out = set_in(xml, "Settings", D).unwrap().unwrap();
        assert_eq!(
            out,
            "<Root>\n  <Settings>\n    <GameMode>Survival</GameMode>\n    <SyncDistance>5000</SyncDistance>\n    <ViewDistance>20000</ViewDistance>\n  </Settings>\n</Root>\n"
        );
    }

    #[test]
    fn a_file_without_the_section_or_broken_xml_is_refused_not_guessed() {
        assert!(
            set_in("<Root><Other/></Root>", "Settings", D)
                .unwrap_err()
                .contains("no <Settings>")
        );
        assert!(set_in("<Root><Settings></Root>", "Settings", D).is_err());
        assert!(set_in("<Root><SessionSettings /></Root>", "SessionSettings", D).is_err());
    }

    #[test]
    fn the_files_are_rewritten_only_when_a_value_differs_and_keep_their_bom() {
        let root = std::env::temp_dir().join(format!("heimdall-distance-{}", std::process::id()));
        let world = root.join("World");
        fs::create_dir_all(&world).unwrap();
        let cfg = root.join("SpaceEngineers-Dedicated.cfg");
        fs::write(
            &cfg,
            b"\xEF\xBB\xBF<MyConfigDedicated><SessionSettings><ViewDistance>15000</ViewDistance><SyncDistance>3000</SyncDistance></SessionSettings></MyConfigDedicated>",
        )
        .unwrap();
        fs::write(
            world.join("Sandbox_config.sbc"),
            "<MyObjectBuilder_WorldConfiguration><Settings><ViewDistance>15000</ViewDistance><SyncDistance>3000</SyncDistance></Settings></MyObjectBuilder_WorldConfiguration>",
        )
        .unwrap();
        fs::write(
            world.join("Sandbox.sbc"),
            "<MyObjectBuilder_Checkpoint><Settings><SyncDistance>5000</SyncDistance><ViewDistance>20000</ViewDistance></Settings></MyObjectBuilder_Checkpoint>",
        )
        .unwrap();
        let outcome = apply(&cfg, &world, D);
        assert_eq!(outcome.outcome, "applied");
        assert_eq!(
            outcome.written,
            vec!["SpaceEngineers-Dedicated.cfg", "Sandbox_config.sbc"]
        );
        let bytes = fs::read(&cfg).unwrap();
        assert!(bytes.starts_with(b"\xEF\xBB\xBF<MyConfigDedicated>"));
        assert!(String::from_utf8_lossy(&bytes).contains("<SyncDistance>5000</SyncDistance>"));
        assert_eq!(apply(&cfg, &world, D).outcome, "unchanged");
        fs::write(world.join("Sandbox.sbc"), "<MyObjectBuilder_Checkpoint/>").unwrap();
        let broken = apply(
            &cfg,
            &world,
            Distances {
                view: 15000,
                sync: 3000,
            },
        );
        assert_eq!(broken.outcome, "failed");
        assert_eq!(broken.written.len(), 2, "the other files are still written");
        assert!(broken.problems[0].starts_with("Sandbox.sbc: "));
        let _ = fs::remove_dir_all(&root);
    }
}
