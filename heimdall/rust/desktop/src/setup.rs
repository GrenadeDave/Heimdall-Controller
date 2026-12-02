//! Native Server setup state.
//!
//! This module is intentionally UI-free: it discovers local mods, owns the
//! highest-priority-first order, validates the server fields, and builds the
//! offline setup document that the Review step exports. Scanning is local and
//! read-only; no mod or Controller state is changed.

use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

pub const DEFAULT_SERVER_NAME: &str = "Heimdall server";
pub const DEFAULT_PORT: &str = "27016";
const MAX_MODS: usize = 250;
const MAX_SCAN_ENTRIES: usize = 500;

/// Where a mod entry came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ModSource {
    /// Found by scanning the local mod folder.
    #[default]
    Local,
    /// Added by Workshop ID or URL; not present in the local folder.
    Workshop,
}

impl ModSource {
    pub fn as_str(self) -> &'static str {
        match self {
            ModSource::Local => "local",
            ModSource::Workshop => "workshop",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ModEntry {
    pub id: String,
    pub name: String,
    pub path: PathBuf,
    pub definitions: Vec<String>,
    pub thumbnail: Option<Vec<u32>>,
    /// Steam Workshop published file ID, when known (numeric ID, numeric
    /// folder name as in Keen's workshop cache, or `modinfo.sbmi`).
    pub workshop_id: Option<u64>,
    pub source: ModSource,
    /// Total size of the local mod folder, or the Workshop file size.
    pub size_bytes: Option<u64>,
    /// Newest local file time, or the Workshop `time_updated`.
    pub updated_unix: Option<u64>,
    /// Workshop tags (from Steam details); empty for local-only mods.
    pub tags: Vec<String>,
}

/// Public Workshop details for one item (from GetPublishedFileDetails).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct WorkshopDetails {
    pub id: u64,
    pub title: Option<String>,
    pub size_bytes: Option<u64>,
    pub updated_unix: Option<u64>,
    pub tags: Vec<String>,
    /// The item's preview image (`preview_url`), for the Mods page thumbnail.
    pub preview_url: Option<String>,
}

/// Largest Workshop published file ID we accept (fits Steam's u64 IDs;
/// guards against pasting arbitrary long numbers).
const MAX_WORKSHOP_DIGITS: usize = 20;

#[derive(Clone, Debug)]
pub struct SetupState {
    pub step: usize,
    pub server_name: String,
    pub port: String,
    pub folder: Option<PathBuf>,
    pub available: Vec<ModEntry>,
    /// Selected mods that the latest successful scan no longer found. They
    /// keep their priority and last known metadata until removed or located.
    pub missing: Vec<ModEntry>,
    /// Mods added by Workshop ID or URL that are not in the local folder.
    pub workshop: Vec<ModEntry>,
    pub order: Vec<String>,
    pub warnings: Vec<String>,
    pub notice: String,
    pub exported: Option<PathBuf>,
}

impl Default for SetupState {
    fn default() -> Self {
        Self {
            step: 0,
            server_name: DEFAULT_SERVER_NAME.into(),
            port: DEFAULT_PORT.into(),
            folder: None,
            available: Vec::new(),
            missing: Vec::new(),
            workshop: Vec::new(),
            order: Vec::new(),
            warnings: Vec::new(),
            notice: "Choose a name and port, then continue to the universe draft.".into(),
            exported: None,
        }
    }
}

impl SetupState {
    fn entry(&self, id: &str) -> Option<&ModEntry> {
        self.available
            .iter()
            .find(|entry| entry.id == id)
            .or_else(|| self.workshop.iter().find(|entry| entry.id == id))
            .or_else(|| self.missing.iter().find(|entry| entry.id == id))
    }

    /// Position (1-based priority) of a mod in the load order.
    pub fn priority_of(&self, id: &str) -> Option<usize> {
        self.order.iter().position(|o| o == id).map(|i| i + 1)
    }

    /// The selected entry whose Workshop ID is `workshop_id`, if any.
    pub fn selected_with_workshop_id(&self, workshop_id: u64) -> Option<&ModEntry> {
        self.selected()
            .into_iter()
            .find(|entry| entry.workshop_id == Some(workshop_id))
    }

    /// Selected mods in priority order, including entries that are currently
    /// missing from the folder so their priority remains visible and editable.
    pub fn selected(&self) -> Vec<&ModEntry> {
        self.order.iter().filter_map(|id| self.entry(id)).collect()
    }

    pub fn is_missing(&self, id: &str) -> bool {
        self.missing.iter().any(|entry| entry.id == id)
    }

    /// Catalog rows for the Mods step: selected mods in priority order first
    /// (including missing ones in their retained slot), then unselected mods in
    /// discovery order. This keeps the visible 1..N sequence equal to the load
    /// order and gives a missing mod an obvious place to remove or relocate.
    pub fn display_entries(&self) -> Vec<&ModEntry> {
        let mut entries = Vec::with_capacity(self.order.len() + self.available.len());
        for id in &self.order {
            if let Some(entry) = self.entry(id) {
                entries.push(entry);
            }
        }
        for entry in &self.available {
            if !self.order.iter().any(|id| id == &entry.id) {
                entries.push(entry);
            }
        }
        entries
    }

    pub fn selected_at(&self, index: usize) -> Option<&ModEntry> {
        self.selected().into_iter().nth(index)
    }

    pub fn server(&self) -> Result<(String, u16), String> {
        let name = self.server_name.trim();
        if name.is_empty() {
            return Err("Server name cannot be empty.".into());
        }
        if name.len() > 80 {
            return Err("Server name must be 80 characters or fewer.".into());
        }
        let port: u16 = self
            .port
            .trim()
            .parse()
            .map_err(|_| "Port must be a whole number between 1 and 65535.".to_string())?;
        if port == 0 {
            return Err("Port must be between 1 and 65535.".into());
        }
        Ok((name.to_owned(), port))
    }

    pub fn set_folder(&mut self, folder: &Path) {
        self.folder = Some(folder.to_path_buf());
        self.rescan();
    }

    /// Reads the immediate local mod folders without changing the user's
    /// selection. Existing priorities are preserved, new discoveries stay in
    /// the catalog, and adding a mod is always an explicit action.
    pub fn rescan(&mut self) {
        self.exported = None;
        let Some(folder) = &self.folder else {
            self.available.clear();
            self.order.clear();
            self.warnings.clear();
            self.notice = "No mod folder selected.".into();
            return;
        };
        match scan_folder(folder) {
            Ok(entries) => {
                let previous: Vec<ModEntry> = std::mem::take(&mut self.available)
                    .into_iter()
                    .chain(std::mem::take(&mut self.missing))
                    .collect();
                self.available = entries;
                // A Workshop-only entry that now exists locally becomes the
                // local entry (same ID, or same Workshop ID) in the same slot.
                let workshop = std::mem::take(&mut self.workshop);
                for entry in workshop {
                    let local = self.available.iter().find(|local| {
                        local.id == entry.id
                            || (entry.workshop_id.is_some()
                                && local.workshop_id == entry.workshop_id)
                    });
                    match local {
                        Some(local) => {
                            if let Some(slot) = self.order.iter_mut().find(|id| **id == entry.id) {
                                *slot = local.id.clone();
                            }
                        }
                        None => self.workshop.push(entry),
                    }
                }
                let mut seen = BTreeSet::new();
                self.order.retain(|id| seen.insert(id.clone()));
                self.missing = self
                    .order
                    .iter()
                    .filter(|id| !self.available.iter().any(|entry| entry.id == **id))
                    .filter(|id| !self.workshop.iter().any(|entry| entry.id == **id))
                    .filter_map(|id| previous.iter().find(|entry| entry.id == *id).cloned())
                    .collect();
                let missing = self.missing.len();
                self.notice = if self.available.is_empty() && missing == 0 {
                    format!(
                        "No mod folders found in {}. Choose a folder that contains metadata.mod or Data folders.",
                        folder.display()
                    )
                } else if missing > 0 {
                    format!(
                        "Found {} mod(s) in {}. {} selected; {} missing from this folder and kept in the order until removed or located.",
                        self.available.len(),
                        folder.display(),
                        self.order.len(),
                        missing
                    )
                } else {
                    format!(
                        "Found {} mod(s) in {}. {} selected; add mods explicitly and set the highest priority first.",
                        self.available.len(),
                        folder.display(),
                        self.order.len()
                    )
                };
                self.refresh_warnings();
            }
            Err(error) => {
                // A failed listing must not throw away a valid order; keep the
                // catalog and missing entries exactly as they were.
                self.notice = format!(
                    "Could not scan {}. The previous mod list and order are unchanged. {error}",
                    folder.display()
                );
                self.refresh_warnings();
                self.warnings.insert(0, format!("Scan failed: {error}"));
                self.warnings.truncate(12);
            }
        }
    }

    pub fn remove_index(&mut self, index: usize) -> Option<ModEntry> {
        let entry = self.selected_at(index).cloned()?;
        self.order.retain(|id| id != &entry.id);
        self.missing.retain(|missing| missing.id != entry.id);
        self.workshop.retain(|workshop| workshop.id != entry.id);
        self.exported = None;
        self.notice = format!("Removed {}. The remaining order is unchanged.", entry.name);
        self.refresh_warnings();
        Some(entry)
    }

    pub fn remove_id(&mut self, id: &str) -> Option<ModEntry> {
        let index = self.order.iter().position(|selected| selected == id)?;
        self.remove_index(index)
    }

    /// Appends a discovered mod at the lowest priority. Scans never select
    /// mods on their own, so adding is always explicit.
    pub fn add(&mut self, id: &str) -> Option<ModEntry> {
        if self.order.iter().any(|selected| selected == id) {
            return None;
        }
        let entry = self.available.iter().find(|entry| entry.id == id)?.clone();
        self.order.push(entry.id.clone());
        self.exported = None;
        self.notice = format!(
            "Added {} at the lowest priority. Use Up to raise it.",
            entry.name
        );
        self.refresh_warnings();
        Some(entry)
    }

    /// Moves the mod at `from` to `to` (both 0-based), shifting the others.
    /// Used by drag-and-drop; `move_index` remains the one-step form.
    pub fn move_to(&mut self, from: usize, to: usize) -> bool {
        if from >= self.order.len() || to >= self.order.len() || from == to {
            return false;
        }
        let id = self.order.remove(from);
        self.order.insert(to, id);
        self.exported = None;
        self.refresh_warnings();
        true
    }

    /// Puts a removed entry back at its old priority (undo for Remove).
    /// `was_missing` restores it to the missing list instead of the catalog.
    pub fn restore(&mut self, entry: ModEntry, index: usize, was_missing: bool) {
        if self.order.contains(&entry.id) {
            return;
        }
        let index = index.min(self.order.len());
        self.order.insert(index, entry.id.clone());
        let known = self.available.iter().any(|e| e.id == entry.id);
        if was_missing {
            self.missing.push(entry.clone());
        } else if !known && entry.source == ModSource::Workshop {
            self.workshop.push(entry.clone());
        }
        self.exported = None;
        self.notice = format!("Restored {} at priority {}.", entry.name, index + 1);
        self.refresh_warnings();
    }

    /// Adds a Workshop item by ID at the lowest priority. A local mod with
    /// the same Workshop ID is added instead. Duplicates are refused with the
    /// existing priority in the message.
    pub fn add_workshop(&mut self, workshop_id: u64) -> Result<ModEntry, String> {
        if let Some(existing) = self.selected_with_workshop_id(workshop_id) {
            let at = self.priority_of(&existing.id).unwrap_or(0);
            return Err(format!(
                "Workshop item {workshop_id} is already in the load order at priority {at} ({}).",
                existing.name
            ));
        }
        if let Some(local) = self
            .available
            .iter()
            .find(|entry| entry.workshop_id == Some(workshop_id))
            .cloned()
        {
            return self
                .add(&local.id)
                .ok_or_else(|| format!("{} is already in the load order.", local.name));
        }
        let entry = ModEntry {
            id: workshop_id.to_string(),
            name: format!("Workshop item {workshop_id}"),
            path: PathBuf::new(),
            workshop_id: Some(workshop_id),
            source: ModSource::Workshop,
            ..ModEntry::default()
        };
        self.workshop.push(entry.clone());
        self.order.push(entry.id.clone());
        self.exported = None;
        self.notice = format!(
            "Added Workshop item {workshop_id} at the lowest priority. It is not in your local folder."
        );
        self.refresh_warnings();
        Ok(entry)
    }

    /// Fills names, sizes, dates and tags from Workshop details. A local
    /// name from metadata.mod is kept; only placeholder names are replaced.
    pub fn apply_details(&mut self, details: &[WorkshopDetails]) -> usize {
        let mut changed = 0;
        let lists = [&mut self.available, &mut self.workshop, &mut self.missing];
        for list in lists {
            for entry in list.iter_mut() {
                let Some(id) = entry.workshop_id else {
                    continue;
                };
                let Some(d) = details.iter().find(|d| d.id == id) else {
                    continue;
                };
                let placeholder =
                    entry.name == format!("Workshop item {id}") || entry.name == id.to_string();
                if let Some(title) = d.title.as_ref().filter(|t| !t.trim().is_empty())
                    && placeholder
                {
                    entry.name = title.trim().to_owned();
                }
                if entry.source == ModSource::Workshop {
                    entry.size_bytes = d.size_bytes.or(entry.size_bytes);
                    entry.updated_unix = d.updated_unix.or(entry.updated_unix);
                }
                if !d.tags.is_empty() {
                    entry.tags = d.tags.clone();
                }
                changed += 1;
            }
        }
        changed
    }

    /// Workshop IDs of every catalog, Workshop-only and missing entry.
    pub fn known_workshop_ids(&self) -> Vec<u64> {
        let mut ids: Vec<u64> = self
            .available
            .iter()
            .chain(&self.workshop)
            .chain(&self.missing)
            .filter_map(|e| e.workshop_id)
            .collect();
        ids.sort_unstable();
        ids.dedup();
        ids
    }

    /// The load order as Workshop IDs, one per line (highest priority first).
    /// Returns the text and the names of selected mods that have no ID.
    pub fn export_ids(&self) -> (String, Vec<String>) {
        let mut lines = Vec::new();
        let mut without = Vec::new();
        for entry in self.selected() {
            match entry.workshop_id {
                Some(id) => lines.push(id.to_string()),
                None => without.push(entry.name.clone()),
            }
        }
        (lines.join("\n"), without)
    }

    pub fn move_index(&mut self, index: usize, delta: isize) -> bool {
        if index >= self.order.len() {
            return false;
        }
        let target = (index as isize + delta).max(0) as usize;
        if target >= self.order.len() || target == index {
            return false;
        }
        self.order.swap(index, target);
        self.exported = None;
        self.refresh_warnings();
        true
    }

    pub fn refresh_warnings(&mut self) {
        let mut warnings = BTreeSet::new();
        if self.folder.is_none() {
            warnings.insert("No mod folder selected. Review exports the server and universe without a local mod list.".into());
        }
        if self.order.is_empty() {
            warnings.insert(
                "No mods selected. The load order will be empty in the exported plan.".into(),
            );
        }
        if !self.workshop.is_empty() {
            warnings.insert(format!(
                "{} selected mod(s) were added by Workshop ID and are not in your local folder. The server downloads them from Steam.",
                self.workshop.len()
            ));
        }
        if !self.missing.is_empty() {
            warnings.insert(format!(
                "{} selected mod(s) are missing from the current folder. They keep their priority until you remove them or locate them.",
                self.missing.len()
            ));
        }
        let selected = self.selected();
        let mut names = BTreeMap::new();
        for entry in &selected {
            if let Some(existing) =
                names.insert(entry.name.to_ascii_lowercase(), entry.name.clone())
            {
                warnings.insert(format!(
                    "{} and {} have the same display name; check which copy should win.",
                    existing, entry.name
                ));
            }
        }
        let mut owners = BTreeMap::new();
        for entry in &selected {
            for definition in &entry.definitions {
                if let Some(existing) = owners.insert(definition.clone(), entry.name.clone()) {
                    warnings.insert(format!(
                        "{} and {} both provide {}. The lower-priority copy may lose; confirm the order.",
                        existing, entry.name, definition
                    ));
                }
            }
        }
        if !selected.is_empty() {
            warnings.insert("Load order is a manual filename heuristic; automatic dependency resolution and live Keen priority rules are unavailable. The order is saved as-is.".into());
        }
        self.warnings = warnings.into_iter().take(12).collect();
    }

    pub fn universe_value(&self, universe: Value) -> Value {
        let (name, port) = self.server().unwrap_or_else(|_| {
            (
                self.server_name.trim().to_owned(),
                self.port.trim().parse().unwrap_or(0),
            )
        });
        let mods: Vec<Value> = self
            .selected()
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                // Fields after "missing" were added in L3-03; readers that
                // predate them ignore them, and they are optional on load.
                json!({
                    "priority": index + 1,
                    "id": entry.id,
                    "name": entry.name,
                    "path": entry.path.display().to_string(),
                    "definitions": entry.definitions.len(),
                    "missing": self.is_missing(&entry.id),
                    "workshopId": entry.workshop_id.map(|id| id.to_string()),
                    "source": if self.is_missing(&entry.id) { "missing" } else { entry.source.as_str() },
                    "sizeBytes": entry.size_bytes,
                    "updatedUnix": entry.updated_unix,
                    "tags": entry.tags,
                })
            })
            .collect();
        json!({
            "schemaVersion": 1,
            "kind": "heimdall.setup",
            "server": { "name": name, "port": port },
            "modsFolder": self.folder.as_ref().map(|folder| folder.display().to_string()),
            "universe": universe,
            "mods": mods,
            "warnings": self.warnings,
        })
    }
}

/// Reopens a setup plan written by Review. The embedded universe draft is
/// returned separately so the caller can hand it to the existing editor.
pub fn load_setup(path: &Path) -> Result<(SetupState, Option<Value>), String> {
    let metadata = fs::metadata(path)
        .map_err(|error| format!("Could not read {}: {error}", path.display()))?;
    if metadata.len() > 16 * 1024 * 1024 {
        return Err(format!(
            "{} is larger than the 16 MB setup limit.",
            path.display()
        ));
    }
    let text = fs::read_to_string(path)
        .map_err(|error| format!("Could not read {} as UTF-8: {error}", path.display()))?;
    let value: Value = serde_json::from_str(&text)
        .map_err(|error| format!("{} is not valid JSON: {error}", path.display()))?;
    let mut setup = load_document(&value)?;
    setup.exported = Some(path.to_path_buf());
    setup.notice = "Reopened setup plan. Review before export.".into();
    let universe = value["universe"]["plan"]
        .is_object()
        .then(|| value["universe"]["plan"].clone());
    Ok((setup, universe))
}

fn load_document(value: &Value) -> Result<SetupState, String> {
    if value["kind"].as_str() != Some("heimdall.setup") {
        return Err("This file is not a Heimdall setup plan.".into());
    }
    let name = value["server"]["name"]
        .as_str()
        .filter(|name| !name.trim().is_empty())
        .ok_or_else(|| "The setup plan has no server name.".to_string())?;
    let port = value["server"]["port"]
        .as_u64()
        .or_else(|| {
            value["server"]["port"]
                .as_str()
                .and_then(|port| port.parse().ok())
        })
        .ok_or_else(|| "The setup plan has no numeric server port.".to_string())?;
    if !(1..=65535).contains(&port) {
        return Err("The setup plan has an invalid server port.".into());
    }
    let mut setup = SetupState {
        server_name: name.to_owned(),
        port: port.to_string(),
        step: 3,
        folder: value["modsFolder"]
            .as_str()
            .filter(|path| !path.is_empty())
            .map(PathBuf::from),
        ..Default::default()
    };
    if let Some(folder) = &setup.folder
        && folder.is_dir()
    {
        setup.rescan();
        setup.exported = None;
    }
    setup.order.clear();
    for entry in value["mods"].as_array().into_iter().flatten() {
        let id = entry["id"].as_str().unwrap_or_default();
        if id.is_empty() || setup.order.contains(&id.to_string()) {
            continue;
        }
        if !setup.available.iter().any(|mod_entry| mod_entry.id == id)
            && !setup.missing.iter().any(|mod_entry| mod_entry.id == id)
            && !setup.workshop.iter().any(|mod_entry| mod_entry.id == id)
        {
            let workshop_id = entry["workshopId"]
                .as_str()
                .and_then(|v| v.parse().ok())
                .or_else(|| entry["workshopId"].as_u64())
                .or_else(|| numeric_id(id));
            let restored = ModEntry {
                id: id.to_owned(),
                name: entry["name"].as_str().unwrap_or(id).to_owned(),
                path: PathBuf::from(entry["path"].as_str().unwrap_or_default()),
                workshop_id,
                size_bytes: entry["sizeBytes"].as_u64(),
                updated_unix: entry["updatedUnix"].as_u64(),
                tags: entry["tags"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|t| t.as_str().map(str::to_owned))
                    .collect(),
                ..ModEntry::default()
            };
            // Only entries explicitly saved as Workshop-only stay Workshop
            // items; everything else (including older files) is "missing".
            if entry["source"].as_str() == Some("workshop") {
                setup.workshop.push(ModEntry {
                    source: ModSource::Workshop,
                    ..restored
                });
            } else {
                setup.missing.push(restored);
            }
        }
        setup.order.push(id.to_owned());
    }
    setup.refresh_warnings();
    Ok(setup)
}

pub fn scan_folder(folder: &Path) -> Result<Vec<ModEntry>, String> {
    let metadata = fs::metadata(folder)
        .map_err(|error| format!("Could not read {}: {error}", folder.display()))?;
    if !metadata.is_dir() {
        return Err(format!("{} is not a folder.", folder.display()));
    }
    let mut entries = Vec::new();
    if mod_entry(folder).is_some() {
        if let Some(entry) = read_mod(folder) {
            entries.push(entry);
        }
    } else {
        let mut children: Vec<PathBuf> = fs::read_dir(folder)
            .map_err(|error| format!("Could not list {}: {error}", folder.display()))?
            .take(MAX_SCAN_ENTRIES)
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .collect();
        children.sort();
        for path in children {
            if let Some(entry) = read_mod(&path) {
                entries.push(entry);
            }
        }
    }
    let mut seen = BTreeSet::new();
    entries.retain(|entry| seen.insert(entry.id.clone()));
    entries.sort_by_key(|left| left.name.to_ascii_lowercase());
    entries.truncate(MAX_MODS);
    Ok(entries)
}

fn mod_entry(path: &Path) -> Option<ModEntry> {
    let marker = path.join("metadata.mod").is_file()
        || path.join("thumb.png").is_file()
        || path.join("thumb.jpg").is_file()
        || path.join("Data").is_dir();
    marker.then(|| read_mod(path)).flatten()
}

fn read_mod(path: &Path) -> Option<ModEntry> {
    if mod_entry_marker(path) {
        let metadata = read_small_text(&path.join("metadata.mod"));
        let name = metadata
            .as_deref()
            .and_then(|text| tag_value(text, &["Name", "Title"]))
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| folder_name(path));
        let id = metadata
            .as_deref()
            .and_then(|text| tag_value(text, &["Id", "ModID", "ModId"]))
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| folder_name(path));
        let mut definitions = Vec::new();
        collect_definitions(path, 0, &mut definitions);
        definitions.sort();
        definitions.dedup();
        let thumbnail = ["thumb.png", "thumb.jpg", "thumbnail.png", "preview.png"]
            .iter()
            .map(|name| path.join(name))
            .find(|candidate| candidate.is_file())
            .and_then(|candidate| crate::terrain::thumbnail(&candidate, 64));
        let (size_bytes, updated_unix) = folder_stats(path);
        let workshop_id = numeric_id(&id)
            .or_else(|| numeric_id(&folder_name(path)))
            .or_else(|| {
                read_small_text(&path.join("modinfo.sbmi"))
                    .as_deref()
                    .and_then(|text| tag_value(text, &["WorkshopId", "Id"]))
                    .and_then(|v| numeric_id(&v))
            });
        Some(ModEntry {
            id,
            name,
            path: path.to_path_buf(),
            definitions,
            thumbnail,
            workshop_id,
            source: ModSource::Local,
            size_bytes,
            updated_unix,
            tags: Vec::new(),
        })
    } else {
        None
    }
}

/// A plausible Workshop published file ID: 1–20 ASCII digits, not zero.
pub fn numeric_id(text: &str) -> Option<u64> {
    let text = text.trim();
    if text.is_empty()
        || text.len() > MAX_WORKSHOP_DIGITS
        || !text.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    text.parse().ok().filter(|id| *id > 0)
}

/// Reads a Workshop ID from a bare number or a steamcommunity.com Workshop
/// or Steam client URL (`...?id=123`). Other hosts are refused.
pub fn parse_workshop_ref(input: &str) -> Result<u64, String> {
    let text = input.trim();
    if text.is_empty() {
        return Err("empty".into());
    }
    if let Some(id) = numeric_id(text) {
        return Ok(id);
    }
    if text.bytes().all(|b| b.is_ascii_digit()) {
        return Err("number is too long to be a Workshop ID".into());
    }
    let lower = text.to_ascii_lowercase();
    let rest = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))
        .or_else(|| lower.strip_prefix("steam://openurl/https://"))
        .unwrap_or(&lower);
    let host = rest.split(['/', '?']).next().unwrap_or_default();
    if host != "steamcommunity.com" && host != "www.steamcommunity.com" {
        return Err("not a steamcommunity.com Workshop link or a numeric ID".into());
    }
    let query = rest.split_once('?').map(|(_, q)| q).unwrap_or_default();
    let id = query
        .split('&')
        .find_map(|pair| pair.strip_prefix("id="))
        .map(|v| v.split('#').next().unwrap_or_default());
    match id {
        Some(v) => numeric_id(v).ok_or_else(|| "the link's id= value is not a Workshop ID".into()),
        None => Err("the link has no id= value".into()),
    }
}

/// One line that could not be used in a bulk paste, with the reason.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RejectedLine {
    pub line: usize,
    pub text: String,
    pub reason: String,
}

/// Parses a bulk paste: one ID or URL per line and/or comma-separated.
/// Every non-empty item is either returned as an ID or listed as rejected;
/// nothing is silently dropped. Repeats within the paste are rejected.
pub fn parse_id_list(text: &str) -> (Vec<u64>, Vec<RejectedLine>) {
    let mut ids = Vec::new();
    let mut rejected = Vec::new();
    for (number, line) in text.lines().enumerate() {
        for item in line.split([',', ';', '\t']) {
            let item = item.trim();
            if item.is_empty() {
                continue;
            }
            match parse_workshop_ref(item) {
                Ok(id) if ids.contains(&id) => rejected.push(RejectedLine {
                    line: number + 1,
                    text: item.to_owned(),
                    reason: "repeated in this paste".into(),
                }),
                Ok(id) => ids.push(id),
                Err(reason) => rejected.push(RejectedLine {
                    line: number + 1,
                    text: item.chars().take(80).collect(),
                    reason,
                }),
            }
        }
    }
    (ids, rejected)
}

/// Case-insensitive match on name, ID, Workshop ID or tag. Empty matches all.
pub fn entry_matches(entry: &ModEntry, query: &str) -> bool {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return true;
    }
    entry.name.to_lowercase().contains(&query)
        || entry.id.to_lowercase().contains(&query)
        || entry
            .workshop_id
            .is_some_and(|id| id.to_string().contains(&query))
        || entry.tags.iter().any(|t| t.to_lowercase().contains(&query))
}

/// Total size and newest modification time of a mod folder (bounded walk).
fn folder_stats(path: &Path) -> (Option<u64>, Option<u64>) {
    fn walk(path: &Path, depth: usize, budget: &mut usize, size: &mut u64, newest: &mut u64) {
        if depth > 8 || *budget == 0 {
            return;
        }
        let Ok(entries) = fs::read_dir(path) else {
            return;
        };
        for entry in entries.filter_map(Result::ok) {
            if *budget == 0 {
                return;
            }
            *budget -= 1;
            let Ok(meta) = entry.metadata() else { continue };
            if meta.is_dir() {
                walk(&entry.path(), depth + 1, budget, size, newest);
            } else {
                *size += meta.len();
                if let Some(t) = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                {
                    *newest = (*newest).max(t.as_secs());
                }
            }
        }
    }
    let (mut size, mut newest, mut budget) = (0u64, 0u64, 20_000usize);
    walk(path, 0, &mut budget, &mut size, &mut newest);
    (Some(size), (newest > 0).then_some(newest))
}

fn mod_entry_marker(path: &Path) -> bool {
    path.join("metadata.mod").is_file()
        || path.join("thumb.png").is_file()
        || path.join("thumb.jpg").is_file()
        || path.join("Data").is_dir()
}

fn folder_name(path: &Path) -> String {
    path.file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or("Unnamed mod")
        .to_owned()
}

fn read_small_text(path: &Path) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    if bytes.len() > 256 * 1024 {
        return None;
    }
    String::from_utf8(bytes).ok()
}

fn tag_value(text: &str, names: &[&str]) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    for name in names {
        let open = format!("<{}>", name.to_ascii_lowercase());
        let close = format!("</{}>", name.to_ascii_lowercase());
        let Some(start) = lower.find(&open) else {
            continue;
        };
        let value_start = start + open.len();
        let Some(end) = lower[value_start..].find(&close) else {
            continue;
        };
        let value = text[value_start..value_start + end].trim();
        if !value.is_empty() {
            return Some(value.to_owned());
        }
    }
    None
}

fn collect_definitions(path: &Path, depth: usize, output: &mut Vec<String>) {
    if depth > 4 || output.len() >= MAX_SCAN_ENTRIES {
        return;
    }
    let Ok(entries) = fs::read_dir(path) else {
        return;
    };
    for entry in entries.take(MAX_SCAN_ENTRIES).filter_map(Result::ok) {
        let path = entry.path();
        if path.is_dir() {
            collect_definitions(&path, depth + 1, output);
        } else if path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("sbc"))
            && let Some(stem) = path.file_stem().and_then(|stem| stem.to_str())
        {
            output.push(format!("{stem}.sbc"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workshop_refs_parse_ids_and_urls_and_refuse_others() {
        assert_eq!(parse_workshop_ref(" 2412345678 "), Ok(2_412_345_678));
        assert_eq!(
            parse_workshop_ref(
                "https://steamcommunity.com/sharedfiles/filedetails/?id=1234567&searchtext="
            ),
            Ok(1_234_567)
        );
        assert_eq!(
            parse_workshop_ref("steamcommunity.com/workshop/filedetails/?l=en&id=42#x"),
            Ok(42)
        );
        assert!(parse_workshop_ref("https://example.com/?id=5").is_err());
        assert!(parse_workshop_ref("https://steamcommunity.com/sharedfiles/filedetails/").is_err());
        assert!(parse_workshop_ref("0").is_err());
        assert!(parse_workshop_ref("123456789012345678901").is_err());
        assert!(parse_workshop_ref("abc").is_err());
    }

    #[test]
    fn bulk_paste_lists_every_rejected_item_with_a_reason() {
        let text = "111, 222\nhttps://steamcommunity.com/sharedfiles/filedetails/?id=333\n\nnot-an-id\n222\nhttps://evil.example/?id=9";
        let (ids, rejected) = parse_id_list(text);
        assert_eq!(ids, [111, 222, 333]);
        let lines: Vec<_> = rejected
            .iter()
            .map(|r| (r.line, r.reason.as_str()))
            .collect();
        assert_eq!(rejected.len(), 3, "{rejected:?}");
        assert_eq!(lines[0].0, 4);
        assert_eq!(lines[1], (5, "repeated in this paste"));
        assert_eq!(lines[2].0, 6);
    }

    #[test]
    fn add_by_workshop_id_refuses_duplicates_and_prefers_local_copies() {
        let root = fixture("workshop-add");
        write_mod(&root, "1111", "Local Workshop Copy", "a.sbc");
        let mut setup = SetupState::default();
        setup.set_folder(&root);
        assert_eq!(setup.available[0].workshop_id, Some(1111));
        // Same Workshop ID as the local folder: the local entry is added.
        let added = setup.add_workshop(1111).unwrap();
        assert_eq!(added.source, ModSource::Local);
        let error = setup.add_workshop(1111).unwrap_err();
        assert!(error.contains("priority 1"), "{error}");
        // Unknown ID: a Workshop-only entry at the lowest priority.
        let remote = setup.add_workshop(2222).unwrap();
        assert_eq!(remote.source, ModSource::Workshop);
        assert_eq!(setup.order, ["1111", "2222"]);
        assert!(!setup.is_missing("2222"));
        assert!(setup.warnings.iter().any(|w| w.contains("Workshop ID")));
        // Details replace only placeholder names.
        setup.apply_details(&[WorkshopDetails {
            id: 2222,
            title: Some("Remote Tools".into()),
            size_bytes: Some(5_000),
            updated_unix: Some(1_700_000_000),
            tags: vec!["Block".into()],
            ..Default::default()
        }]);
        let remote = setup.selected()[1].clone();
        assert_eq!(remote.name, "Remote Tools");
        assert_eq!(remote.size_bytes, Some(5_000));
        assert!(entry_matches(&remote, "block"));
        assert!(entry_matches(&remote, "222"));
        assert!(!entry_matches(&remote, "zzz"));
        let (ids, without) = setup.export_ids();
        assert_eq!(ids, "1111\n2222");
        assert!(without.is_empty());
    }

    #[test]
    fn move_to_and_restore_keep_the_rest_of_the_order() {
        let mut setup = SetupState {
            order: vec!["a".into(), "b".into(), "c".into(), "d".into()],
            ..Default::default()
        };
        assert!(setup.move_to(3, 0));
        assert_eq!(setup.order, ["d", "a", "b", "c"]);
        assert!(!setup.move_to(0, 9));
        let entry = ModEntry {
            id: "x".into(),
            name: "X".into(),
            source: ModSource::Workshop,
            workshop_id: Some(9),
            ..ModEntry::default()
        };
        setup.restore(entry.clone(), 1, false);
        assert_eq!(setup.order, ["d", "x", "a", "b", "c"]);
        assert_eq!(setup.workshop, [entry]);
    }

    #[test]
    fn workshop_entries_round_trip_and_old_files_still_load() {
        let mut setup = SetupState::default();
        setup.add_workshop(3333).unwrap();
        let value = setup.universe_value(json!({}));
        let row = &value["mods"][0];
        assert_eq!(row["workshopId"], "3333");
        assert_eq!(row["source"], "workshop");
        let reopened = load_document(&value).unwrap();
        assert_eq!(reopened.order, ["3333"]);
        assert_eq!(reopened.workshop.len(), 1);
        assert!(reopened.missing.is_empty());
        // An L3-02-era row without the new fields loads as before (missing).
        let old = json!({"kind": "heimdall.setup", "server": {"name": "s", "port": 1},
            "mods": [{"priority": 1, "id": "alpha", "name": "Alpha", "path": "", "definitions": 0, "missing": false}]});
        let reopened = load_document(&old).unwrap();
        assert_eq!(reopened.missing.len(), 1);
        assert_eq!(reopened.missing[0].workshop_id, None);
    }

    fn fixture(name: &str) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("heimdall-setup-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        root
    }

    fn write_mod(root: &Path, folder: &str, title: &str, definition: &str) {
        let path = root.join(folder);
        fs::create_dir_all(path.join("Data")).unwrap();
        fs::write(
            path.join("metadata.mod"),
            format!("<Definitions><Name>{title}</Name><ModID>{folder}</ModID></Definitions>"),
        )
        .unwrap();
        fs::write(path.join("Data").join(definition), "<Definitions />").unwrap();
    }

    #[test]
    fn scanning_finds_mods_without_selecting_them() {
        let root = fixture("scan");
        write_mod(&root, "zeta", "Zeta Tools", "shared.sbc");
        write_mod(&root, "alpha", "Alpha Rocks", "alpha.sbc");
        let mut setup = SetupState::default();
        setup.set_folder(&root);
        assert_eq!(setup.available.len(), 2);
        assert_eq!(setup.available[0].name, "Alpha Rocks");
        assert_eq!(setup.available[1].name, "Zeta Tools");
        assert!(setup.order.is_empty());
        assert!(setup.notice.contains("Found 2 mod(s)"));
        assert!(setup.notice.contains("0 selected"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn rescanning_preserves_selection_and_priority_order() {
        let root = fixture("preserve");
        write_mod(&root, "alpha", "Alpha", "alpha.sbc");
        write_mod(&root, "beta", "Beta", "beta.sbc");
        write_mod(&root, "gamma", "Gamma", "gamma.sbc");
        let mut setup = SetupState::default();
        setup.set_folder(&root);
        assert!(setup.add("gamma").is_some());
        assert!(setup.add("alpha").is_some());
        assert_eq!(setup.order, vec!["gamma", "alpha"]);
        setup.rescan();
        assert_eq!(setup.order, vec!["gamma", "alpha"]);
        let display: Vec<_> = setup
            .display_entries()
            .iter()
            .map(|entry| entry.id.as_str())
            .collect();
        assert_eq!(display, vec!["gamma", "alpha", "beta"]);
        assert!(!setup.selected().iter().any(|entry| entry.id == "beta"));
        assert!(setup.add("beta").is_some());
        assert_eq!(setup.order, vec!["gamma", "alpha", "beta"]);
        assert!(setup.add("beta").is_none());
        assert!(setup.add("missing").is_none());
        setup.remove_id("alpha").unwrap();
        assert_eq!(setup.order, vec!["gamma", "beta"]);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn rescanning_keeps_missing_mods_in_the_order_until_removed() {
        let root = fixture("missing");
        write_mod(&root, "alpha", "Alpha", "alpha.sbc");
        write_mod(&root, "beta", "Beta", "beta.sbc");
        let mut setup = SetupState::default();
        setup.set_folder(&root);
        setup.add("alpha").unwrap();
        setup.add("beta").unwrap();
        fs::remove_dir_all(root.join("beta")).unwrap();
        setup.rescan();
        assert_eq!(setup.order, vec!["alpha", "beta"]);
        assert!(setup.is_missing("beta"));
        assert!(!setup.is_missing("alpha"));
        assert_eq!(setup.selected().len(), 2);
        assert!(setup.notice.contains("1 missing"));
        assert!(
            setup
                .warnings
                .iter()
                .any(|warning| warning.contains("missing from the current folder"))
        );
        assert!(setup.add("beta").is_none());
        let value = setup.universe_value(json!({}));
        assert_eq!(value["mods"][0]["missing"], false);
        assert_eq!(value["mods"][1]["missing"], true);
        setup.remove_id("beta").unwrap();
        assert!(setup.missing.is_empty());
        assert_eq!(setup.order, vec!["alpha"]);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_missing_mod_is_resolved_when_it_reappears() {
        let root = fixture("reappear");
        write_mod(&root, "alpha", "Alpha", "alpha.sbc");
        let mut setup = SetupState::default();
        setup.set_folder(&root);
        setup.add("alpha").unwrap();
        fs::remove_dir_all(root.join("alpha")).unwrap();
        setup.rescan();
        assert!(setup.is_missing("alpha"));
        write_mod(&root, "alpha", "Alpha", "alpha.sbc");
        setup.rescan();
        assert!(!setup.is_missing("alpha"));
        assert_eq!(setup.order, vec!["alpha"]);
        assert_eq!(setup.available.len(), 1);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_failed_rescan_keeps_the_previous_catalog_and_order() {
        let root = fixture("failed");
        write_mod(&root, "alpha", "Alpha", "alpha.sbc");
        let mut setup = SetupState::default();
        setup.set_folder(&root);
        setup.add("alpha").unwrap();
        fs::remove_dir_all(&root).unwrap();
        setup.rescan();
        assert_eq!(setup.available.len(), 1);
        assert_eq!(setup.order, vec!["alpha"]);
        assert!(setup.missing.is_empty());
        assert!(
            setup
                .warnings
                .iter()
                .any(|warning| warning.contains("Scan failed"))
        );
        assert!(setup.notice.contains("unchanged"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn display_order_is_priority_first_then_the_rest_of_the_catalog() {
        let root = fixture("display");
        write_mod(&root, "alpha", "Alpha", "alpha.sbc");
        write_mod(&root, "beta", "Beta", "beta.sbc");
        write_mod(&root, "gamma", "Gamma", "gamma.sbc");
        let mut setup = SetupState::default();
        setup.set_folder(&root);
        setup.add("gamma").unwrap();
        setup.add("beta").unwrap();
        let display: Vec<_> = setup
            .display_entries()
            .iter()
            .map(|entry| entry.id.as_str())
            .collect();
        assert_eq!(display, vec!["gamma", "beta", "alpha"]);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn priority_changes_remove_entries_and_export_in_order() {
        let root = fixture("order");
        write_mod(&root, "alpha", "Alpha", "one.sbc");
        write_mod(&root, "beta", "Beta", "two.sbc");
        let mut setup = SetupState::default();
        setup.set_folder(&root);
        setup.add("alpha").unwrap();
        setup.add("beta").unwrap();
        assert_eq!(setup.order[0], "alpha");
        assert!(setup.move_index(0, 1));
        assert_eq!(setup.order[0], "beta");
        assert!(!setup.move_index(1, 1));
        assert!(!setup.move_index(0, -1));
        let removed = setup.remove_index(0).unwrap();
        assert_eq!(removed.id, "beta");
        assert_eq!(setup.order, vec!["alpha"]);
        let output = setup.universe_value(json!({ "bodies": 1 }));
        assert_eq!(output["kind"], "heimdall.setup");
        assert_eq!(output["mods"][0]["name"], "Alpha");
        assert_eq!(output["mods"][0]["priority"], 1);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn server_validation_rejects_empty_and_out_of_range_values() {
        let mut setup = SetupState::default();
        assert_eq!(setup.server().unwrap(), ("Heimdall server".into(), 27016));
        setup.server_name = "  ".into();
        assert!(setup.server().unwrap_err().contains("empty"));
        setup.server_name = "Fine".into();
        setup.port = "0".into();
        assert!(setup.server().unwrap_err().contains("1 and 65535"));
        setup.port = "70000".into();
        assert!(setup.server().unwrap_err().contains("whole number"));
        setup.port = "27016".into();
        assert_eq!(setup.server().unwrap().1, 27016);
    }

    #[test]
    fn duplicate_definitions_are_flagged_as_a_heuristic() {
        let root = fixture("conflict");
        write_mod(&root, "alpha", "Alpha", "shared.sbc");
        write_mod(&root, "beta", "Beta", "shared.sbc");
        let mut setup = SetupState::default();
        setup.set_folder(&root);
        setup.add("alpha").unwrap();
        setup.add("beta").unwrap();
        assert!(
            setup
                .warnings
                .iter()
                .any(|warning| warning.contains("both provide shared.sbc"))
        );
        assert!(
            setup
                .warnings
                .iter()
                .any(|warning| warning.contains("filename heuristic"))
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn setup_document_round_trips_through_the_atomic_writer() {
        let root = fixture("document");
        write_mod(&root, "alpha", "Alpha", "alpha.sbc");
        let mut setup = SetupState::default();
        setup.set_folder(&root);
        setup.add("alpha").unwrap();
        let value = setup.universe_value(json!({ "source": "plan.json", "bodies": 2 }));
        let output = root.join("setup.json");
        crate::universe::write_json_atomic(&output, &value).unwrap();
        let read: Value = serde_json::from_str(&fs::read_to_string(&output).unwrap()).unwrap();
        assert_eq!(read["schemaVersion"], 1);
        assert_eq!(read["server"]["port"], 27016);
        assert_eq!(read["universe"]["bodies"], 2);
        assert_eq!(read["mods"][0]["name"], "Alpha");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn setup_plan_reopens_with_server_mods_and_embedded_draft() {
        let root = fixture("reopen");
        write_mod(&root, "alpha", "Alpha", "alpha.sbc");
        write_mod(&root, "beta", "Beta", "beta.sbc");
        let mut setup = SetupState {
            server_name: "Reopen test".into(),
            port: "27020".into(),
            ..Default::default()
        };
        setup.set_folder(&root);
        setup.add("alpha").unwrap();
        setup.add("beta").unwrap();
        assert!(setup.move_index(0, 1));
        let value = setup.universe_value(json!({
            "source": "nested.json",
            "bodies": 3,
            "plan": { "bodies": 3 }
        }));
        let path = root.join("setup.json");
        crate::universe::write_json_atomic(&path, &value).unwrap();
        let (loaded, plan) = load_setup(&path).unwrap();
        assert_eq!(loaded.step, 3);
        assert_eq!(loaded.server_name, "Reopen test");
        assert_eq!(loaded.port, "27020");
        assert_eq!(loaded.order, vec!["beta", "alpha"]);
        assert_eq!(loaded.exported.as_deref(), Some(path.as_path()));
        assert_eq!(plan.as_ref().unwrap()["bodies"], 3);
        let _ = fs::remove_dir_all(root);
    }
}
