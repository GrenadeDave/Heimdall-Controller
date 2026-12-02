//! Server setup flow (Server → Universe → Mods → Review) for the Slint app.
//!
//! Toolkit-free. All mod scanning, ordering, validation and the setup
//! document come from `crate::setup` unchanged; universe drafts come from
//! `crate::universe::Draft`. The exported JSON is built exactly as the GDI
//! `setup_ui::export` builds it, so files round-trip between both apps.

use crate::app::steam::Lookup;
use crate::setup::{
    self, ModEntry, ModSource, RejectedLine, SetupState, entry_matches, parse_id_list,
    parse_workshop_ref,
};
use crate::universe::{self, Draft};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Default)]
pub struct Flow {
    pub setup: SetupState,
    pub draft: Option<Draft>,
    /// Row in `setup.display_entries()` that the Mods step acts on.
    pub selection: usize,
    /// Mods page search text (name, ID, Workshop ID or tag; or an ID/URL to add).
    pub query: String,
    /// Steam Workshop lookups by ID, filled by the optional lookup.
    pub lookups: BTreeMap<u64, Lookup>,
    pub looking_up: bool,
    /// Last removal, for Undo.
    pub removed: Option<Removed>,
    /// Result of the last bulk paste.
    pub bulk: Option<BulkReport>,
}

#[derive(Clone, Debug)]
pub struct Removed {
    pub entry: ModEntry,
    pub index: usize,
    pub was_missing: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BulkReport {
    pub added: Vec<u64>,
    /// "123 is already in the load order at priority 2 (Name)".
    pub duplicates: Vec<String>,
    pub rejected: Vec<RejectedLine>,
}

/// What the search box offers for the current text.
#[derive(Clone, Debug, PartialEq)]
pub enum QueryAction {
    /// Plain search text (or empty).
    Filter,
    /// A Workshop ID/URL that is not in the load order yet.
    Add(u64),
    /// A Workshop ID/URL that is already in the load order.
    Duplicate {
        id: u64,
        priority: usize,
        name: String,
    },
    /// Looks like a link but is not a usable Workshop reference.
    Invalid(String),
}

/// What the Next/primary button should do after `next()`.
#[derive(Debug, PartialEq)]
pub enum Advance {
    Moved,
    Stayed,
    /// On Review: the caller shows the Save dialog, then calls `export_to`.
    Export,
}

fn plural(count: usize, one: &str) -> String {
    if count == 1 {
        format!("1 {one}")
    } else if let Some(stem) = one.strip_suffix('y') {
        format!("{count} {stem}ies")
    } else {
        format!("{count} {one}s")
    }
}

impl Flow {
    pub fn step(&self) -> usize {
        self.setup.step.min(3)
    }

    /// Server fields as typed; validated on Next.
    pub fn set_server_fields(&mut self, name: &str, port: &str) {
        self.setup.server_name = name.to_owned();
        self.setup.port = port.to_owned();
    }

    pub fn next(&mut self) -> Advance {
        match self.step() {
            0 => match self.setup.server() {
                Ok((name, port)) => {
                    self.setup.server_name = name;
                    self.setup.port = port.to_string();
                    self.setup.step = 1;
                    self.setup.notice = "Server fields saved. Next: choose a universe.".into();
                    Advance::Moved
                }
                Err(error) => {
                    self.setup.notice = error;
                    Advance::Stayed
                }
            },
            1 => {
                if self.draft.is_none() {
                    self.setup.notice =
                        "Choose a universe first: start from the starter universe or open a plan."
                            .into();
                    Advance::Stayed
                } else {
                    self.setup.step = 2;
                    self.setup.refresh_warnings();
                    self.setup.notice =
                        "Universe ready. Next: choose your local mod folder.".into();
                    Advance::Moved
                }
            }
            2 => {
                self.setup.step = 3;
                self.setup.refresh_warnings();
                self.setup.notice = "Review the plan, then export it.".into();
                Advance::Moved
            }
            _ => Advance::Export,
        }
    }

    pub fn back(&mut self) {
        if self.setup.step > 0 {
            self.setup.step -= 1;
            self.setup.notice = format!("Back on step {} of 4.", self.setup.step + 1);
        }
    }

    /// Jump to an earlier (already visited) step from the step indicator.
    pub fn go_to(&mut self, step: usize) -> bool {
        if step < self.step() {
            self.setup.step = step;
            self.setup.notice = format!("Back on step {} of 4.", step + 1);
            true
        } else {
            false
        }
    }

    pub fn use_starter_universe(&mut self) {
        self.draft = Some(Draft::starter());
        self.setup.exported = None;
        self.setup.notice =
            "Starter universe ready: one planet and its sector. You can refine it in the Universe editor later."
                .into();
    }

    pub fn open_universe(&mut self, path: &Path) {
        match Draft::open_path(path) {
            Ok((draft, unsupported)) => {
                self.draft = Some(draft);
                self.setup.exported = None;
                self.setup.notice = unsupported
                    .unwrap_or_else(|| format!("Opened universe plan {}.", file_label(path)));
            }
            Err(error) => self.setup.notice = error.message,
        }
    }

    pub fn universe_title(&self) -> String {
        self.draft
            .as_ref()
            .and_then(|d| d.value()["world"]["name"].as_str().map(str::to_owned))
            .unwrap_or_else(|| "No universe yet".into())
    }

    /// "1 body · 1 sector · 0 issues", matching the GDI summary wording.
    pub fn universe_summary(&self) -> String {
        let Some(draft) = &self.draft else {
            return "Start from the starter universe or open an existing plan.".into();
        };
        let (bodies, sectors, _, _) = draft.counts();
        format!(
            "{} · {} · {}",
            plural(bodies, "body"),
            plural(sectors, "sector"),
            plural(draft.validation().errors.len(), "issue")
        )
    }

    pub fn universe_source(&self) -> String {
        match &self.draft {
            None => "None".into(),
            Some(d) => match d.source() {
                Some(path) => path.display().to_string(),
                None => "Starter universe (not saved separately)".into(),
            },
        }
    }

    pub fn universe_issues(&self) -> Vec<String> {
        self.draft
            .as_ref()
            .map(|d| {
                let v = d.validation();
                v.errors
                    .iter()
                    .map(|e| format!("Error: {e}"))
                    .chain(v.warnings.iter().map(|w| format!("Warning: {w}")))
                    .collect()
            })
            .unwrap_or_default()
    }

    // ---- Mods ----------------------------------------------------------

    pub fn choose_folder(&mut self, folder: &Path) {
        self.setup.set_folder(folder);
        self.selection = 0;
    }

    pub fn rescan(&mut self) {
        self.setup.rescan();
        self.clamp_selection();
    }

    fn clamp_selection(&mut self) {
        let n = self.setup.display_entries().len();
        self.selection = self.selection.min(n.saturating_sub(1));
    }

    fn selected_entry(&self) -> Option<ModEntry> {
        self.setup
            .display_entries()
            .get(self.selection)
            .map(|e| (*e).clone())
    }

    fn reselect(&mut self, id: &str) {
        if let Some(i) = self.setup.display_entries().iter().position(|e| e.id == id) {
            self.selection = i;
        }
    }

    /// Priority (1-based) of a mod in the load order, if it is in it.
    pub fn priority(&self, id: &str) -> Option<usize> {
        self.setup.order.iter().position(|o| o == id).map(|i| i + 1)
    }

    pub fn add_selected(&mut self) {
        let Some(entry) = self.selected_entry() else {
            return;
        };
        if self.setup.is_missing(&entry.id) {
            self.setup.notice = format!(
                "{} is missing from this folder. Choose another folder to locate it, or remove it from the order.",
                entry.name
            );
            return;
        }
        if self.setup.add(&entry.id).is_some() {
            self.reselect(&entry.id);
        } else {
            self.setup.notice = format!("{} is already in the load order.", entry.name);
        }
    }

    pub fn move_selected(&mut self, delta: isize) {
        let Some(entry) = self.selected_entry() else {
            return;
        };
        let Some(position) = self.setup.order.iter().position(|id| *id == entry.id) else {
            self.setup.notice =
                "Add the mod to the load order before changing its priority.".into();
            return;
        };
        if self.setup.move_index(position, delta) {
            self.reselect(&entry.id);
            self.setup.notice = "Priority updated. Highest priority is first.".into();
        }
    }

    pub fn remove_selected(&mut self) {
        let Some(entry) = self.selected_entry() else {
            return;
        };
        let missing = self.setup.is_missing(&entry.id);
        if self.setup.remove_id(&entry.id).is_some() {
            self.setup.notice = if missing {
                format!("Removed missing mod {} from the order.", entry.name)
            } else {
                format!(
                    "Removed {}. It stays in the list; Add puts it back at the lowest priority.",
                    entry.name
                )
            };
            self.reselect(&entry.id);
            self.clamp_selection();
        }
    }

    // ---- Mods page: search, IDs, bulk paste, undo, lookups --------------

    pub fn query_action(&self) -> QueryAction {
        let text = self.query.trim();
        if text.is_empty() {
            return QueryAction::Filter;
        }
        let looks_like_ref = text.bytes().all(|b| b.is_ascii_digit())
            || text.contains("://")
            || text.to_ascii_lowercase().contains("steamcommunity.com");
        if !looks_like_ref {
            return QueryAction::Filter;
        }
        match parse_workshop_ref(text) {
            Ok(id) => match self.setup.selected_with_workshop_id(id) {
                Some(entry) => QueryAction::Duplicate {
                    id,
                    priority: self.setup.priority_of(&entry.id).unwrap_or(0),
                    name: entry.name.clone(),
                },
                None => QueryAction::Add(id),
            },
            // A short number may just be part of an ID being searched for.
            Err(_) if text.bytes().all(|b| b.is_ascii_digit()) && text.len() <= 20 => {
                QueryAction::Filter
            }
            Err(reason) => QueryAction::Invalid(reason),
        }
    }

    /// Adds the ID/URL in the search box. Duplicates are refused visibly.
    pub fn add_from_query(&mut self) {
        match self.query_action() {
            QueryAction::Add(id) => match self.setup.add_workshop(id) {
                Ok(_) => self.query.clear(),
                Err(error) => self.setup.notice = error,
            },
            QueryAction::Duplicate { id, priority, name } => {
                self.setup.notice = format!(
                    "Workshop item {id} is already in the load order at priority {priority} ({name})."
                );
            }
            QueryAction::Invalid(reason) => {
                self.setup.notice = format!("That is not a Workshop item: {reason}.");
            }
            QueryAction::Filter => {}
        }
    }

    /// The text lists filter by: a pasted Workshop link filters by its ID.
    fn filter_text(&self) -> String {
        match parse_workshop_ref(&self.query) {
            Ok(id) => id.to_string(),
            Err(_) => self.query.clone(),
        }
    }

    /// Catalog mods not in the load order that match the search.
    pub fn available_filtered(&self) -> Vec<&ModEntry> {
        let filter = self.filter_text();
        self.setup
            .available
            .iter()
            .filter(|e| self.setup.priority_of(&e.id).is_none())
            .filter(|e| entry_matches(e, &filter))
            .collect()
    }

    /// Load-order mods matching the search, with their real priority.
    pub fn order_filtered(&self) -> Vec<(usize, &ModEntry)> {
        self.setup
            .selected()
            .into_iter()
            .enumerate()
            .map(|(i, e)| (i + 1, e))
            .filter(|(_, e)| entry_matches(e, &self.filter_text()))
            .collect()
    }

    pub fn add_id(&mut self, id: &str) {
        if self.setup.add(id).is_none()
            && let Some(entry) = self.setup.available.iter().find(|e| e.id == id)
        {
            self.setup.notice = format!("{} is already in the load order.", entry.name);
        }
    }

    pub fn move_id(&mut self, id: &str, delta: isize) {
        if let Some(position) = self.setup.order.iter().position(|o| o == id)
            && self.setup.move_index(position, delta)
        {
            self.setup.notice = "Priority updated. Priority 1 wins conflicts.".into();
        }
    }

    /// Drag-and-drop: move load-order position `from` to `to` (0-based).
    pub fn drop_at(&mut self, from: usize, to: usize) {
        let to = to.min(self.setup.order.len().saturating_sub(1));
        if self.setup.move_to(from, to) {
            self.setup.notice = format!("Moved to priority {}. Priority 1 wins conflicts.", to + 1);
        }
    }

    pub fn remove_with_undo(&mut self, id: &str) {
        let Some(index) = self.setup.order.iter().position(|o| o == id) else {
            return;
        };
        let was_missing = self.setup.is_missing(id);
        if let Some(entry) = self.setup.remove_id(id) {
            self.setup.notice = format!("Removed {} from the load order.", entry.name);
            self.removed = Some(Removed {
                entry,
                index,
                was_missing,
            });
        }
    }

    pub fn undo_remove(&mut self) {
        if let Some(removed) = self.removed.take() {
            self.setup
                .restore(removed.entry, removed.index, removed.was_missing);
        }
    }

    /// Bulk paste: every item is added, reported as a duplicate, or listed
    /// as rejected with its reason.
    pub fn bulk_add(&mut self, text: &str) -> BulkReport {
        let (ids, rejected) = parse_id_list(text);
        let mut report = BulkReport {
            rejected,
            ..BulkReport::default()
        };
        for id in ids {
            match self.setup.add_workshop(id) {
                Ok(_) => report.added.push(id),
                Err(error) => report.duplicates.push(error),
            }
        }
        self.setup.notice = format!(
            "Pasted IDs: {} added, {} already in the load order, {} not usable.",
            report.added.len(),
            report.duplicates.len(),
            report.rejected.len()
        );
        self.bulk = Some(report.clone());
        report
    }

    /// IDs that a Steam lookup should cover.
    pub fn lookup_ids(&self) -> Vec<u64> {
        self.setup.known_workshop_ids()
    }

    pub fn apply_lookups(&mut self, results: BTreeMap<u64, Lookup>) {
        let details: Vec<_> = results
            .values()
            .filter_map(|l| match l {
                Lookup::Found(d) => Some(d.clone()),
                _ => None,
            })
            .collect();
        self.setup.apply_details(&details);
        let found = details.len();
        let failed = results
            .values()
            .filter(|l| matches!(l, Lookup::Failed(_)))
            .count();
        let not_found = results.len() - found - failed;
        self.lookups.extend(results);
        self.looking_up = false;
        self.setup.notice = if failed > 0 {
            format!(
                "Steam lookup: {found} found, {not_found} not on the Workshop, {failed} could not be checked (Steam not reached)."
            )
        } else {
            format!("Steam lookup: {found} found, {not_found} not on the Workshop.")
        };
    }

    /// One plain line under a mod's name: source facts and lookup state.
    pub fn row_detail(&self, entry: &ModEntry) -> String {
        let mut parts = Vec::new();
        if let Some(t) = entry.updated_unix {
            parts.push(format!("Updated {}", date(t)));
        }
        if let Some(b) = entry.size_bytes {
            parts.push(size(b));
        }
        if entry.source == ModSource::Local && !self.setup.is_missing(&entry.id) {
            parts.push(format!(
                "{} definition file{}",
                entry.definitions.len(),
                if entry.definitions.len() == 1 {
                    ""
                } else {
                    "s"
                }
            ));
        }
        if let Some(id) = entry.workshop_id {
            match self.lookups.get(&id) {
                Some(Lookup::Failed(reason)) if entry.name == format!("Workshop item {id}") => {
                    parts.push(format!("Name unavailable — {reason}"))
                }
                Some(Lookup::Failed(reason)) => {
                    parts.push(format!("Details unavailable — {reason}"))
                }
                Some(Lookup::NotFound) => {
                    parts.push("Not found on the Workshop (removed or private)".into())
                }
                None if entry.source == ModSource::Workshop
                    && entry.name == format!("Workshop item {id}") =>
                {
                    parts.push("Name not looked up yet".into())
                }
                _ => {}
            }
        }
        if !entry.tags.is_empty() {
            parts.push(entry.tags.join(", "));
        }
        if parts.is_empty() {
            "No details".into()
        } else {
            parts.join(" · ")
        }
    }

    /// "Local folder", "Workshop" or "Missing".
    pub fn source_label(&self, entry: &ModEntry) -> (&'static str, i32) {
        if self.setup.is_missing(&entry.id) {
            ("Missing", 3)
        } else if entry.source == ModSource::Workshop {
            ("Workshop", 2)
        } else {
            ("Local folder", 1)
        }
    }

    // ---- Review / export / reopen -------------------------------------

    /// The exported document. Mirrors `windows::setup_ui::export` exactly.
    pub fn export_value(&mut self) -> Result<Value, String> {
        self.setup.server_name = self.setup.server_name.trim().to_owned();
        if let Err(error) = self.setup.server() {
            self.setup.step = 0;
            self.setup.notice = error.clone();
            return Err(error);
        }
        let Some(draft) = &self.draft else {
            self.setup.step = 1;
            let error = "Export needs a universe. Choose one on the Universe step.".to_string();
            self.setup.notice = error.clone();
            return Err(error);
        };
        let validation = draft.validation();
        let (bodies, sectors, _, _) = draft.counts();
        let universe = json!({
            "source": draft.source().map(|path| path.display().to_string()),
            "bodies": bodies,
            "sectors": sectors,
            "dirty": draft.dirty(),
            "validation": {
                "supported": validation.supported,
                "errors": validation.errors.clone(),
                "warnings": validation.warnings.clone(),
            },
            "plan": draft.value(),
        });
        Ok(self.setup.universe_value(universe))
    }

    pub fn export_to(&mut self, path: &Path) -> Result<(), String> {
        let value = self.export_value()?;
        match universe::write_json_atomic(path, &value) {
            Ok(()) => {
                self.setup.exported = Some(path.to_path_buf());
                self.setup.notice = "Exported setup plan. No live changes were made.".into();
                Ok(())
            }
            Err(error) => {
                self.setup.notice = error.clone();
                Err(error)
            }
        }
    }

    /// Reopens an exported plan: server, folder (rescanned), order with
    /// missing entries kept, and the embedded universe draft.
    pub fn reopen(path: &Path) -> Result<Flow, String> {
        let (setup, plan) = setup::load_setup(path)?;
        let mut flow = Flow {
            setup,
            ..Flow::default()
        };
        if let Some(plan) = plan {
            match Draft::open_text(&plan.to_string(), None) {
                Ok((draft, _)) => flow.draft = Some(draft),
                Err(error) => {
                    flow.setup.notice = format!(
                        "Setup plan loaded, but its universe could not be opened: {}",
                        error.message
                    );
                }
            }
        }
        Ok(flow)
    }

    pub fn exported_label(&self) -> String {
        self.setup
            .exported
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "Not exported yet".into())
    }

    pub fn default_export_name(&self) -> String {
        let name: String = self
            .setup
            .server_name
            .trim()
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_lowercase()
                } else {
                    '-'
                }
            })
            .collect();
        let name = name.trim_matches('-');
        if name.is_empty() {
            "heimdall-setup.json".into()
        } else {
            format!("{name}-setup.json")
        }
    }

    pub fn export_folder(&self) -> Option<PathBuf> {
        self.setup
            .exported
            .as_ref()
            .and_then(|p| p.parent().map(Path::to_path_buf))
    }
}

/// 1.2 MB style sizes (decimal units, like Steam and Explorer's "size").
pub fn size(bytes: u64) -> String {
    let b = bytes as f64;
    if b >= 1e9 {
        format!("{:.1} GB", b / 1e9)
    } else if b >= 1e6 {
        format!("{:.1} MB", b / 1e6)
    } else if b >= 1e3 {
        format!("{:.0} KB", b / 1e3)
    } else {
        format!("{bytes} B")
    }
}

/// UTC calendar date (YYYY-MM-DD) for a Unix time.
pub fn date(unix: u64) -> String {
    // Howard Hinnant's civil_from_days.
    let z = (unix / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}")
}

pub fn file_label(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| path.display().to_string())
}

/// ARGB (as GDI+ returns it) → straight RGBA bytes.
pub fn argb_to_rgba(pixels: &[u32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(pixels.len() * 4);
    for p in pixels {
        out.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, *p as u8, (p >> 24) as u8]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn fixture(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("heimdall-l3-setup-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_mod(root: &Path, id: &str, name: &str, definition: &str) {
        let dir = root.join(name);
        fs::create_dir_all(dir.join("Data")).unwrap();
        fs::write(
            dir.join("metadata.mod"),
            format!("<MyObjectBuilder_ModMetadata><Id>{id}</Id><Name>{name}</Name></MyObjectBuilder_ModMetadata>"),
        )
        .unwrap();
        fs::write(
            dir.join("Data").join(definition),
            "<Definitions><Id><TypeId>X</TypeId><SubtypeId>Y</SubtypeId></Id></Definitions>",
        )
        .unwrap();
    }

    /// U12 path: server → starter universe → mods (Beta raised above Alpha)
    /// → export → reopen. The reopened plan must equal what was exported.
    #[test]
    fn u12_export_then_reopen_round_trips() {
        let root = fixture("u12");
        let mods = root.join("mods");
        write_mod(&mods, "alpha", "Alpha Rocks", "alpha.sbc");
        write_mod(&mods, "beta", "Beta Tools", "beta.sbc");
        let mut flow = Flow::default();
        flow.set_server_fields("  U12 acceptance ", "27016");
        assert_eq!(flow.next(), Advance::Moved);
        assert_eq!(flow.next(), Advance::Stayed, "needs a universe");
        flow.use_starter_universe();
        assert_eq!(flow.next(), Advance::Moved);
        flow.choose_folder(&mods);
        // Catalog is sorted by name: Alpha, Beta. Add both, then raise Beta.
        flow.selection = 0;
        flow.add_selected();
        flow.selection = 1;
        flow.add_selected();
        assert_eq!(flow.setup.order, ["alpha", "beta"]);
        flow.selection = 1;
        flow.move_selected(-1);
        assert_eq!(flow.setup.order, ["beta", "alpha"]);
        assert_eq!(flow.selection, 0, "selection follows the moved mod");
        assert_eq!(flow.next(), Advance::Moved);
        assert_eq!(flow.next(), Advance::Export);
        let out = root.join("export").join("u12-setup.json");
        fs::create_dir_all(out.parent().unwrap()).unwrap();
        flow.export_to(&out).unwrap();

        let saved: Value = serde_json::from_str(&fs::read_to_string(&out).unwrap()).unwrap();
        assert_eq!(saved["kind"], "heimdall.setup");
        assert_eq!(
            saved["server"],
            json!({"name": "U12 acceptance", "port": 27016})
        );
        let ids: Vec<_> = saved["mods"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| {
                (
                    m["priority"].as_u64().unwrap(),
                    m["id"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        assert_eq!(ids, [(1, "beta".to_owned()), (2, "alpha".to_owned())]);
        assert_eq!(saved["universe"]["bodies"], 1);
        assert!(saved["universe"]["plan"]["universe"]["bodies"].is_array());

        let reopened = Flow::reopen(&out).unwrap();
        assert_eq!(reopened.setup.server_name, "U12 acceptance");
        assert_eq!(reopened.setup.port, "27016");
        assert_eq!(reopened.setup.order, ["beta", "alpha"]);
        assert_eq!(reopened.setup.step, 3, "reopens on Review");
        assert_eq!(reopened.setup.exported.as_deref(), Some(out.as_path()));
        assert_eq!(
            reopened.draft.as_ref().unwrap().value(),
            flow.draft.as_ref().unwrap().value(),
            "embedded universe survives"
        );
        // Exporting the reopened plan again yields the same document.
        let mut again = reopened;
        let second = again.export_value().unwrap();
        assert_eq!(second["mods"], saved["mods"]);
        assert_eq!(second["server"], saved["server"]);
        assert_eq!(second["universe"]["plan"], saved["universe"]["plan"]);
        fs::remove_dir_all(&root).unwrap();
    }

    /// U13 path: a mod disappears from the folder; reopening keeps it in its
    /// slot as missing, Add refuses it, Remove drops it and the rest stays.
    #[test]
    fn u13_missing_mod_keeps_priority_until_removed() {
        let root = fixture("u13");
        let mods = root.join("mods");
        write_mod(&mods, "alpha", "Alpha Rocks", "alpha.sbc");
        write_mod(&mods, "beta", "Beta Tools", "beta.sbc");
        let mut flow = Flow::default();
        flow.use_starter_universe();
        flow.choose_folder(&mods);
        flow.selection = 0;
        flow.add_selected();
        flow.selection = 1;
        flow.add_selected();
        let out = root.join("plan.json");
        flow.export_to(&out).unwrap();
        fs::remove_dir_all(mods.join("Alpha Rocks")).unwrap();

        let mut reopened = Flow::reopen(&out).unwrap();
        assert_eq!(reopened.setup.order, ["alpha", "beta"]);
        assert!(reopened.setup.is_missing("alpha"));
        reopened.selection = 0;
        reopened.add_selected();
        assert!(
            reopened.setup.notice.contains("missing"),
            "{}",
            reopened.setup.notice
        );
        reopened.remove_selected();
        assert_eq!(reopened.setup.order, ["beta"]);
        assert!(!reopened.setup.is_missing("alpha"));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn invalid_server_blocks_next_and_export() {
        let mut flow = Flow::default();
        flow.set_server_fields("", "27016");
        assert_eq!(flow.next(), Advance::Stayed);
        assert_eq!(flow.setup.notice, "Server name cannot be empty.");
        flow.set_server_fields("ok", "70000");
        assert_eq!(flow.next(), Advance::Stayed);
        flow.use_starter_universe();
        flow.setup.step = 3;
        assert!(flow.export_value().is_err());
        assert_eq!(flow.step(), 0, "export sends the user back to Server");
    }

    #[test]
    fn search_box_adds_ids_refuses_duplicates_and_filters() {
        let root = fixture("search");
        let mods = root.join("mods");
        write_mod(&mods, "alpha", "Alpha Rocks", "alpha.sbc");
        write_mod(&mods, "beta", "Beta Tools", "beta.sbc");
        let mut flow = Flow::default();
        flow.choose_folder(&mods);
        flow.query = "beta".into();
        assert_eq!(flow.query_action(), QueryAction::Filter);
        let names: Vec<_> = flow
            .available_filtered()
            .iter()
            .map(|e| e.name.clone())
            .collect();
        assert_eq!(names, ["Beta Tools"]);
        flow.query = "https://steamcommunity.com/sharedfiles/filedetails/?id=777".into();
        assert_eq!(flow.query_action(), QueryAction::Add(777));
        assert!(
            flow.available_filtered().is_empty(),
            "a link filters by its ID"
        );
        flow.add_from_query();
        assert!(flow.query.is_empty(), "query clears after adding");
        assert_eq!(flow.setup.order, ["777"]);
        flow.query = "777".into();
        assert!(matches!(
            flow.query_action(),
            QueryAction::Duplicate { priority: 1, .. }
        ));
        flow.add_from_query();
        assert!(
            flow.setup
                .notice
                .contains("already in the load order at priority 1")
        );
        flow.query = "https://example.com/?id=5".into();
        assert!(matches!(flow.query_action(), QueryAction::Invalid(_)));
        // Filtering keeps real priorities in the load order.
        flow.query.clear();
        flow.add_id("alpha");
        flow.query = "alpha".into();
        let order: Vec<_> = flow
            .order_filtered()
            .iter()
            .map(|(p, e)| (*p, e.id.clone()))
            .collect();
        assert_eq!(order, [(2, "alpha".to_owned())]);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn bulk_paste_reports_added_duplicates_and_rejected_lines() {
        let mut flow = Flow::default();
        flow.setup.add_workshop(10).unwrap();
        let report = flow.bulk_add("10\n20, 30\nhello\n20");
        assert_eq!(report.added, [20, 30]);
        assert_eq!(report.duplicates.len(), 1);
        assert!(report.duplicates[0].contains("priority 1"));
        let reasons: Vec<_> = report.rejected.iter().map(|r| r.line).collect();
        assert_eq!(reasons, [3, 4]);
        assert_eq!(flow.setup.order, ["10", "20", "30"]);
    }

    #[test]
    fn remove_undo_and_drag_keep_priorities() {
        let mut flow = Flow::default();
        for id in [1, 2, 3] {
            flow.setup.add_workshop(id).unwrap();
        }
        flow.drop_at(2, 0);
        assert_eq!(flow.setup.order, ["3", "1", "2"]);
        flow.move_id("2", -1);
        assert_eq!(flow.setup.order, ["3", "2", "1"]);
        flow.remove_with_undo("2");
        assert_eq!(flow.setup.order, ["3", "1"]);
        flow.undo_remove();
        assert_eq!(flow.setup.order, ["3", "2", "1"]);
        assert!(flow.removed.is_none());
    }

    #[test]
    fn lookups_fill_names_and_failures_are_explained() {
        use crate::setup::WorkshopDetails;
        let mut flow = Flow::default();
        flow.setup.add_workshop(5).unwrap();
        flow.setup.add_workshop(6).unwrap();
        let entry = flow.setup.selected()[0].clone();
        assert!(flow.row_detail(&entry).contains("Name not looked up yet"));
        let mut results = BTreeMap::new();
        results.insert(
            5,
            Lookup::Found(WorkshopDetails {
                id: 5,
                title: Some("Five".into()),
                size_bytes: Some(2_500_000),
                updated_unix: Some(1_700_000_000),
                tags: vec!["Block".into()],
                ..Default::default()
            }),
        );
        results.insert(6, Lookup::Failed("Steam not reached".into()));
        flow.apply_lookups(results);
        let five = flow.setup.selected()[0].clone();
        assert_eq!(five.name, "Five");
        assert_eq!(
            flow.row_detail(&five),
            "Updated 2023-11-14 · 2.5 MB · Block"
        );
        let six = flow.setup.selected()[1].clone();
        assert!(
            flow.row_detail(&six)
                .contains("Name unavailable — Steam not reached")
        );
        assert!(flow.setup.notice.contains("1 could not be checked"));
        assert_eq!(flow.source_label(&six), ("Workshop", 2));
    }

    #[test]
    fn helpers() {
        assert_eq!(date(0), "1970-01-01");
        assert_eq!(date(1_700_000_000), "2023-11-14");
        assert_eq!(size(999), "999 B");
        assert_eq!(size(1_234_567), "1.2 MB");
        assert_eq!(plural(1, "body"), "1 body");
        assert_eq!(plural(2, "body"), "2 bodies");
        assert_eq!(plural(0, "issue"), "0 issues");
        assert_eq!(argb_to_rgba(&[0x80112233]), [0x11, 0x22, 0x33, 0x80]);
        let mut flow = Flow::default();
        flow.set_server_fields("My Server!", "1");
        assert_eq!(flow.default_export_name(), "my-server-setup.json");
    }
}
