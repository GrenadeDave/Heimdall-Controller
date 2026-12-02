//! Per-user desktop settings (L3-11): small choices the console remembers
//! between launches, such as the Mods page view. Stored as JSON in
//! `%APPDATA%\Heimdall\desktop-settings.json`, or the file `--settings` names.
//! Keys this version does not know are kept when it saves.

use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};

const SCHEMA: &str = "heimdall.desktop-settings.v1";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ModsView {
    /// Tiles with Workshop thumbnails (the default).
    #[default]
    Icons,
    /// Compact rows, no thumbnails.
    List,
}

impl ModsView {
    pub fn index(self) -> i32 {
        match self {
            ModsView::Icons => 0,
            ModsView::List => 1,
        }
    }
    pub fn from_index(i: i32) -> Self {
        if i == 1 {
            ModsView::List
        } else {
            ModsView::Icons
        }
    }
    fn key(self) -> &'static str {
        match self {
            ModsView::Icons => "icons",
            ModsView::List => "list",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Prefs {
    pub mods_view: ModsView,
}

/// `%APPDATA%\Heimdall\desktop-settings.json`.
pub fn default_path() -> Option<PathBuf> {
    std::env::var_os("APPDATA")
        .filter(|a| !a.is_empty())
        .map(|a| {
            PathBuf::from(a)
                .join("Heimdall")
                .join("desktop-settings.json")
        })
}

fn read(path: &Path) -> Map<String, Value> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

/// The saved settings, or the defaults when the file is missing or unreadable.
pub fn load(path: &Path) -> Prefs {
    let v = read(path);
    Prefs {
        mods_view: match v.get("modsView").and_then(Value::as_str) {
            Some("list") => ModsView::List,
            _ => ModsView::Icons,
        },
    }
}

pub fn save(path: &Path, prefs: &Prefs) -> Result<(), String> {
    let mut v = read(path);
    v.insert("schema".into(), json!(SCHEMA));
    v.insert("modsView".into(), json!(prefs.mods_view.key()));
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    crate::universe::write_json_atomic(path, &Value::Object(v))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_view_defaults_to_icons_and_is_remembered() {
        let dir = std::env::temp_dir().join(format!("heimdall-l3-prefs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("Heimdall").join("desktop-settings.json");
        assert_eq!(load(&path).mods_view, ModsView::Icons);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, r#"{"other":{"keep":true},"modsView":"icons"}"#).unwrap();
        save(
            &path,
            &Prefs {
                mods_view: ModsView::List,
            },
        )
        .unwrap();
        assert_eq!(load(&path).mods_view, ModsView::List);
        let saved: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(saved["other"]["keep"], true);
        assert_eq!(saved["schema"], SCHEMA);
        std::fs::write(&path, "not json").unwrap();
        assert_eq!(load(&path).mods_view, ModsView::Icons);
        assert_eq!(ModsView::from_index(ModsView::List.index()), ModsView::List);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
