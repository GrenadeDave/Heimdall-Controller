//! Free characters on a node's copy. Backup has no character operation, so
//! the copy's XML sector is edited **before its first boot**: each character
//! the split places on another node is cut out, and its exact XML is written
//! to an archive file first, so it can be put back byte for byte. The owning
//! node's copy (and the original) keep the character. Seated pilots are part
//! of their grid and move with it through Backup.
//!
//! Refuses to touch a folder unless it is a copy: the caller passes the
//! original folder, and the two must differ.

use crate::save::SECTOR_FILE;
use serde::Serialize;
use std::fs;
use std::path::Path;

const OPEN: &str = "<MyObjectBuilder_EntityBase";
const CLOSE: &str = "</MyObjectBuilder_EntityBase>";
const CHARACTER: &str = r#"xsi:type="MyObjectBuilder_Character""#;

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CharacterEdit {
    pub removed: Vec<String>,
    pub restored: Vec<String>,
    pub not_found: Vec<String>,
}

/// Byte range of each top-level character entity: (entity ID, start, end).
/// `start` includes the line's leading whitespace, `end` the trailing newline.
fn character_spans(xml: &str) -> Vec<(i64, usize, usize)> {
    let mut spans = Vec::new();
    let Some(objects) = xml.find("<SectorObjects>") else {
        return spans;
    };
    let end_objects = xml.rfind("</SectorObjects>").unwrap_or(xml.len());
    let mut cursor = objects;
    while let Some(found) = xml[cursor..end_objects].find(OPEN) {
        let open = cursor + found;
        // Match nested EntityBase elements to find this entity's end.
        let mut depth = 0usize;
        let mut scan = open;
        let close_end = loop {
            let next_open = xml[scan + 1..end_objects].find(OPEN).map(|i| scan + 1 + i);
            let next_close = xml[scan + 1..end_objects].find(CLOSE).map(|i| scan + 1 + i);
            match (next_open, next_close) {
                (Some(o), Some(c)) if o < c => {
                    depth += 1;
                    scan = o;
                }
                (_, Some(c)) => {
                    if depth == 0 {
                        break Some(c + CLOSE.len());
                    }
                    depth -= 1;
                    scan = c;
                }
                _ => break None,
            }
        };
        let Some(close_end) = close_end else { break };
        let head_end = xml[open..close_end].find('>').map_or(open, |i| open + i);
        if xml[open..head_end].contains(CHARACTER) {
            let id = xml[open..close_end]
                .split("<EntityId>")
                .nth(1)
                .and_then(|rest| rest.split('<').next())
                .and_then(|id| id.trim().parse().ok());
            if let Some(id) = id {
                let start = xml[..open].rfind('\n').map_or(open, |i| i + 1);
                let end = if xml[close_end..].starts_with("\r\n") {
                    close_end + 2
                } else if xml[close_end..].starts_with('\n') {
                    close_end + 1
                } else {
                    close_end
                };
                spans.push((id, start, end));
            }
        }
        cursor = close_end;
    }
    spans
}

fn guard(copy: &Path, original: &Path) -> Result<(), String> {
    let copy = fs::canonicalize(copy).map_err(|e| format!("{}: {e}", copy.display()))?;
    let original =
        fs::canonicalize(original).map_err(|e| format!("{}: {e}", original.display()))?;
    if copy == original || copy.starts_with(&original) || original.starts_with(&copy) {
        return Err("Refusing to edit: the target is the original world, not a copy.".into());
    }
    Ok(())
}

/// Removes the given characters from a copy, archiving each one first to
/// `<archive>/character-<id>.xml`. Gzip-compressed sectors are refused.
pub fn strip_characters(
    copy: &Path,
    original: &Path,
    archive: &Path,
    ids: &[i64],
) -> Result<CharacterEdit, String> {
    guard(copy, original)?;
    let sector = copy.join(SECTOR_FILE);
    let bytes = fs::read(&sector).map_err(|e| format!("{}: {e}", sector.display()))?;
    if bytes.starts_with(&[0x1f, 0x8b]) {
        return Err("The copy's sector is compressed; save it uncompressed first.".into());
    }
    let xml = String::from_utf8(bytes).map_err(|e| format!("{}: {e}", sector.display()))?;
    fs::create_dir_all(archive).map_err(|e| format!("{}: {e}", archive.display()))?;
    let spans = character_spans(&xml);
    let mut edit = CharacterEdit::default();
    let mut out = String::with_capacity(xml.len());
    let mut last = 0;
    for (id, start, end) in &spans {
        if !ids.contains(id) {
            continue;
        }
        let file = archive.join(format!("character-{id}.xml"));
        fs::write(&file, &xml[*start..*end]).map_err(|e| format!("{}: {e}", file.display()))?;
        // Read back before the cut: the archive must hold exactly these bytes.
        if fs::read_to_string(&file).ok().as_deref() != Some(&xml[*start..*end]) {
            return Err(format!(
                "{} did not verify; nothing removed.",
                file.display()
            ));
        }
        out.push_str(&xml[last..*start]);
        last = *end;
        edit.removed.push(id.to_string());
    }
    out.push_str(&xml[last..]);
    for id in ids {
        if !spans.iter().any(|(found, _, _)| found == id) {
            edit.not_found.push(id.to_string());
        }
    }
    if !edit.removed.is_empty() {
        let temp = sector.with_extension("sbs.l6tmp");
        fs::write(&temp, &out).map_err(|e| format!("{}: {e}", temp.display()))?;
        fs::rename(&temp, &sector).map_err(|e| format!("{}: {e}", sector.display()))?;
    }
    Ok(edit)
}

/// Puts archived characters back into a copy (before `</SectorObjects>`),
/// skipping any already present.
pub fn restore_characters(
    copy: &Path,
    original: &Path,
    archive: &Path,
    ids: &[i64],
) -> Result<CharacterEdit, String> {
    guard(copy, original)?;
    let sector = copy.join(SECTOR_FILE);
    let mut xml = fs::read_to_string(&sector).map_err(|e| format!("{}: {e}", sector.display()))?;
    let present: Vec<i64> = character_spans(&xml).iter().map(|(id, _, _)| *id).collect();
    let mut edit = CharacterEdit::default();
    let mut insert = String::new();
    for id in ids {
        if present.contains(id) {
            continue;
        }
        let file = archive.join(format!("character-{id}.xml"));
        match fs::read_to_string(&file) {
            Ok(text) => {
                insert.push_str(&text);
                edit.restored.push(id.to_string());
            }
            Err(_) => edit.not_found.push(id.to_string()),
        }
    }
    if !insert.is_empty() {
        let at = xml
            .rfind("</SectorObjects>")
            .ok_or("The copy's sector has no </SectorObjects>.")?;
        let line = xml[..at].rfind('\n').map_or(at, |i| i + 1);
        xml.insert_str(line, &insert);
        let temp = sector.with_extension("sbs.l6tmp");
        fs::write(&temp, &xml).map_err(|e| format!("{}: {e}", temp.display()))?;
        fs::rename(&temp, &sector).map_err(|e| format!("{}: {e}", sector.display()))?;
    }
    Ok(edit)
}
