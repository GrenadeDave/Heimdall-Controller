//! `departed.json` in a server's backup root (L6-04, for L2-13's rule).
//!
//! After "Create cluster", each server keeps its old backup vault. An archive
//! there of a grid that now lives on another server would pass Backup's
//! `original-exists` check (the grid is gone from this server), so a player
//! restore would duplicate it. Heimdall Backup reads
//! `<backup root>\departed.json` (schema `heimdall.backup.departed/1`) and
//! refuses a player-limited restore of an archive whose originals include a
//! departed id (`original-departed`); an admin may still restore.
//!
//! The migration writes the file offline, servers stopped: one entry per grid
//! that server's world no longer keeps, `source` "migration", `to` the server
//! that keeps it. Entries already there (earlier transfers) are kept. What
//! was added or replaced is recorded in the migration journal, so Undo takes
//! exactly those entries out again, and puts back any it replaced.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

pub const FILE: &str = "departed.json";
pub const SCHEMA: &str = "heimdall.backup.departed/1";
pub const SOURCE: &str = "migration";

/// What one migration did to one server's `departed.json` (kept in the
/// migration journal for Undo).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DepartedEdit {
    pub path: PathBuf,
    /// The file was there before (readable or not).
    pub existed: bool,
    /// Its text when it could not be read (put back as it was by Undo).
    pub unreadable_before: Option<String>,
    /// Grid ids that had no entry before.
    pub added: Vec<String>,
    /// Grid ids whose earlier entry was replaced, with that entry.
    pub replaced: BTreeMap<String, Value>,
    /// Grids per destination server.
    pub to: BTreeMap<String, usize>,
}

/// The new file text and the edit that produces it. Nothing is written:
/// the caller saves the edit in its journal first, then calls [`commit`].
pub fn prepare(
    root: &Path,
    grids: &[(i64, String)],
    migration: &str,
    now_ms: u64,
) -> (DepartedEdit, String) {
    let path = root.join(FILE);
    let mut edit = DepartedEdit {
        path: path.clone(),
        existed: path.is_file(),
        ..DepartedEdit::default()
    };
    let text = fs::read_to_string(&path).ok();
    let mut entries = match text.as_deref().map(parse) {
        Some(Some(grids)) => grids,
        Some(None) => {
            edit.unreadable_before = text.clone();
            Map::new()
        }
        None => Map::new(),
    };
    for (id, to) in grids {
        if *id == 0 {
            continue;
        }
        let key = id.to_string();
        let entry = json!({
            "to": to,
            "source": SOURCE,
            "unixMs": now_ms.to_string(),
            "migration": migration,
        });
        match entries.insert(key.clone(), entry) {
            Some(before) if !is_ours(&before, migration) => {
                edit.replaced.insert(key, before);
            }
            Some(_) => {}
            None => edit.added.push(key),
        }
        *edit.to.entry(to.clone()).or_default() += 1;
    }
    (edit, render(entries))
}

/// Writes the prepared text (temp file, then rename).
pub fn commit(edit: &DepartedEdit, text: &str) -> Result<(), String> {
    if let Some(dir) = edit.path.parent() {
        fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    write_atomic(&edit.path, text)
}

/// [`prepare`] then [`commit`], for callers without a journal.
pub fn record(
    root: &Path,
    grids: &[(i64, String)],
    migration: &str,
    now_ms: u64,
) -> Result<DepartedEdit, String> {
    let (edit, text) = prepare(root, grids, migration, now_ms);
    commit(&edit, &text)?;
    Ok(edit)
}

/// What [`revert`] did.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Reverted {
    pub removed: usize,
    pub restored: usize,
    /// Entries changed since the migration (a later transfer): left as they are.
    pub kept: usize,
    pub file_deleted: bool,
}

/// Takes this migration's entries out again. An entry that no longer names
/// this migration (a later departure replaced it) is left alone.
pub fn revert(edit: &DepartedEdit, migration: &str) -> Result<Reverted, String> {
    let mut out = Reverted::default();
    let Ok(text) = fs::read_to_string(&edit.path) else {
        return Ok(out); // never written, or already gone
    };
    let Some(mut entries) = parse(&text) else {
        return Ok(out); // replaced by something unreadable since: not ours to touch
    };
    for key in &edit.added {
        match entries.get(key) {
            Some(entry) if is_ours(entry, migration) => {
                entries.remove(key);
                out.removed += 1;
            }
            Some(_) => out.kept += 1,
            None => {}
        }
    }
    for (key, before) in &edit.replaced {
        match entries.get(key) {
            Some(entry) if is_ours(entry, migration) => {
                entries.insert(key.clone(), before.clone());
                out.restored += 1;
            }
            Some(_) => out.kept += 1,
            None => {}
        }
    }
    if entries.is_empty() && !edit.existed {
        fs::remove_file(&edit.path).map_err(|e| format!("{}: {e}", edit.path.display()))?;
        out.file_deleted = true;
    } else if entries.is_empty() && edit.unreadable_before.is_some() {
        write_atomic(&edit.path, edit.unreadable_before.as_deref().unwrap_or(""))?;
    } else {
        write_atomic(&edit.path, &render(entries))?;
    }
    Ok(out)
}

/// The entries of a readable file (`None` when it is not one).
pub fn parse(text: &str) -> Option<Map<String, Value>> {
    let value: Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
    match value.get("grids") {
        Some(Value::Object(grids)) => Some(grids.clone()),
        None if value.is_object() => Some(Map::new()),
        _ => None,
    }
}

fn is_ours(entry: &Value, migration: &str) -> bool {
    entry.get("source").and_then(Value::as_str) == Some(SOURCE)
        && entry.get("migration").and_then(Value::as_str) == Some(migration)
}

fn render(entries: Map<String, Value>) -> String {
    let file = json!({ "schema": SCHEMA, "grids": Value::Object(entries) });
    serde_json::to_string_pretty(&file).unwrap_or_default() + "\n"
}

fn write_atomic(path: &Path, text: &str) -> Result<(), String> {
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, text).map_err(|e| format!("Could not write {}: {e}", tmp.display()))?;
    fs::rename(&tmp, path).map_err(|e| format!("Could not replace {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("heimdall-departed-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_fresh_file_lists_each_grid_and_undo_deletes_it() {
        let root = dir("fresh");
        let edit = record(
            &root,
            &[
                (11, "beta".into()),
                (12, "beta".into()),
                (13, "gamma".into()),
            ],
            "m1",
            5,
        )
        .unwrap();
        let file: Value =
            serde_json::from_str(&fs::read_to_string(root.join(FILE)).unwrap()).unwrap();
        assert_eq!(file["schema"], SCHEMA);
        assert_eq!(file["grids"]["11"]["to"], "beta");
        assert_eq!(file["grids"]["11"]["source"], "migration");
        assert_eq!(file["grids"]["11"]["unixMs"], "5");
        assert_eq!(file["grids"]["13"]["to"], "gamma");
        assert_eq!(edit.added.len(), 3);
        assert_eq!(edit.to["beta"], 2);
        let back = revert(&edit, "m1").unwrap();
        assert_eq!(back.removed, 3);
        assert!(back.file_deleted);
        assert!(!root.join(FILE).exists());
    }

    #[test]
    fn earlier_departures_are_kept_and_replaced_ones_come_back() {
        let root = dir("kept");
        let before = json!({"schema": SCHEMA, "grids": {
            "7": {"to": "gamma", "source": "transfer", "unixMs": "1"},
            "11": {"to": "gamma", "source": "transfer", "unixMs": "2"}}});
        fs::write(root.join(FILE), before.to_string()).unwrap();
        let edit = record(&root, &[(11, "beta".into()), (12, "beta".into())], "m1", 9).unwrap();
        assert_eq!(edit.added, vec!["12".to_string()]);
        assert!(edit.replaced.contains_key("11"));
        let mid: Value =
            serde_json::from_str(&fs::read_to_string(root.join(FILE)).unwrap()).unwrap();
        assert_eq!(mid["grids"]["7"]["source"], "transfer");
        assert_eq!(mid["grids"]["11"]["to"], "beta");
        let back = revert(&edit, "m1").unwrap();
        assert_eq!(
            (back.removed, back.restored, back.file_deleted),
            (1, 1, false)
        );
        let after: Value =
            serde_json::from_str(&fs::read_to_string(root.join(FILE)).unwrap()).unwrap();
        assert_eq!(after["grids"], before["grids"]);
    }

    #[test]
    fn a_later_transfer_of_the_same_grid_survives_undo() {
        let root = dir("later");
        let edit = record(&root, &[(11, "beta".into()), (12, "beta".into())], "m1", 9).unwrap();
        let mut file: Value =
            serde_json::from_str(&fs::read_to_string(root.join(FILE)).unwrap()).unwrap();
        file["grids"]["12"] = json!({"to": "gamma", "source": "transfer", "unixMs": "10"});
        fs::write(root.join(FILE), file.to_string()).unwrap();
        let back = revert(&edit, "m1").unwrap();
        assert_eq!((back.removed, back.kept, back.file_deleted), (1, 1, false));
        let after: Value =
            serde_json::from_str(&fs::read_to_string(root.join(FILE)).unwrap()).unwrap();
        assert_eq!(after["grids"]["12"]["source"], "transfer");
        assert!(after["grids"].get("11").is_none());
        // A second undo changes nothing.
        let again = revert(&edit, "m1").unwrap();
        assert_eq!((again.removed, again.restored), (0, 0));
    }

    #[test]
    fn an_unreadable_file_is_replaced_and_put_back_by_undo() {
        let root = dir("unreadable");
        fs::write(root.join(FILE), "{not json").unwrap();
        let edit = record(&root, &[(11, "beta".into())], "m1", 9).unwrap();
        assert_eq!(edit.unreadable_before.as_deref(), Some("{not json"));
        assert!(
            parse(&fs::read_to_string(root.join(FILE)).unwrap())
                .unwrap()
                .contains_key("11")
        );
        revert(&edit, "m1").unwrap();
        assert_eq!(fs::read_to_string(root.join(FILE)).unwrap(), "{not json");
    }

    #[test]
    fn prepare_writes_nothing() {
        let root = dir("prepare");
        let (edit, text) = prepare(&root, &[(11, "beta".into())], "m1", 9);
        assert!(!root.join(FILE).exists());
        assert!(!edit.existed);
        assert!(parse(&text).unwrap().contains_key("11"));
        // Undo of a prepared edit that was never committed is a no-op.
        assert_eq!(revert(&edit, "m1").unwrap(), Reverted::default());
    }
}
