//! Native universe-editor draft and safe plan file round trip.
//!
//! The draft keeps the authored JSON as a `serde_json::Value` so fields the
//! current validator does not understand, such as a mod catalog, texture
//! names or host settings, survive save and reopen. Validation is delegated to
//! `heimdall-sector`, the same schema the Controller uses; this module never
//! changes the active Controller topology.

use serde_json::{Value, json};
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// A plan larger than this is rejected before parsing so a mistaken binary or
/// archive cannot stall the UI thread.
pub const MAX_PLAN_BYTES: u64 = 8 * 1024 * 1024;
const SAVE_NEWLINE: &str = "\n";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Validation {
    /// False when the file uses a schema or unit this build cannot check.
    pub supported: bool,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct Draft {
    value: Value,
    source: Option<PathBuf>,
    dirty: bool,
    validation: Validation,
    preservation: Vec<String>,
}

impl Draft {
    /// A small schema-2 plan that the Rust validator accepts. It is marked
    /// dirty because it has not been written yet.
    pub fn starter() -> Self {
        let value = json!({
            "schemaVersion": 2,
            "units": "km",
            "world": { "id": "new-world", "name": "New world" },
            "host": { "nodeId": "node-1" },
            "universe": {
                "bodies": [{
                    "id": "planet-1",
                    "kind": "planet",
                    "name": "New planet",
                    "position": [0.0, 0.0, 0.0],
                    "radius": 60.0,
                    "definition": "EarthLike",
                    "seed": 1
                }],
                "sectors": [{
                    "id": "space-1",
                    "kind": "sphere",
                    "name": "New space",
                    "owner": "node-1",
                    "position": [0.0, 0.0, 0.0],
                    "radius": 800.0,
                    "role": "space",
                    "world": "new-world"
                }]
            }
        });
        let mut draft = Self::from_value(value, None).expect("the starter plan validates");
        draft.dirty = true;
        draft
    }

    /// Parses a plan and validates it. Malformed JSON is rejected; a plan with
    /// an unsupported schema or units is returned so the caller can ask before
    /// replacing the current draft. Data is always preserved verbatim.
    pub fn open_text(
        text: &str,
        source: Option<PathBuf>,
    ) -> Result<(Self, Option<String>), OpenError> {
        // A UTF-8 BOM is common in files written by Windows editors; accept it
        // without leaving it in the preserved JSON.
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let value: Value = serde_json::from_str(text).map_err(|error| OpenError {
            message: format!(
                "This file is not valid JSON (line {}, column {}). {}",
                error.line(),
                error.column(),
                error
            ),
        })?;
        if !value.is_object() {
            return Err(OpenError {
                message: "A Heimdall plan must be a JSON object at the top level.".into(),
            });
        }
        let supported = supported_plan(&value);
        let draft = Self::from_value(value, source)?;
        let unsupported = if supported {
            None
        } else {
            Some(format!(
                "This plan uses {} with units \"{}\". Heimdall preserves the file but cannot validate this schema.",
                schema_label(&draft.value),
                units_label(&draft.value)
            ))
        };
        Ok((draft, unsupported))
    }

    pub fn open_path(path: &Path) -> Result<(Self, Option<String>), OpenError> {
        let metadata = fs::metadata(path).map_err(|error| OpenError {
            message: format!("Could not read {}: {error}", path.display()),
        })?;
        if metadata.len() > MAX_PLAN_BYTES {
            return Err(OpenError {
                message: format!("{} is larger than the 8 MB plan limit.", path.display()),
            });
        }
        let text = fs::read_to_string(path).map_err(|error| OpenError {
            message: format!("Could not read {} as UTF-8 text: {error}", path.display()),
        })?;
        Self::open_text(&text, Some(path.to_path_buf()))
    }

    fn from_value(value: Value, source: Option<PathBuf>) -> Result<Self, OpenError> {
        let supported = supported_plan(&value);
        let (preservation, _) = preservation(&value);
        let text = serde_json::to_string_pretty(&value).map_err(|error| OpenError {
            message: format!("Could not prepare this plan for validation: {error}"),
        })?;
        let validation = if supported {
            validate_text(&text)
        } else {
            Validation {
                supported: false,
                errors: vec![format!(
                    "{} with units \"{}\" is not supported by this validator.",
                    schema_label(&value),
                    units_label(&value)
                )],
                warnings: Vec::new(),
            }
        };
        Ok(Self {
            value,
            source,
            dirty: false,
            validation,
            preservation,
        })
    }

    pub fn value(&self) -> &Value {
        &self.value
    }

    pub fn source(&self) -> Option<&Path> {
        self.source.as_deref()
    }

    pub fn dirty(&self) -> bool {
        self.dirty
    }

    /// Restores the pre-edit dirty flag after a no-op apply. A value that did
    /// not change must not look unsaved merely because the fields were checked.
    pub fn set_dirty(&mut self, dirty: bool) {
        self.dirty = dirty;
    }

    pub fn validation(&self) -> &Validation {
        &self.validation
    }

    #[cfg(test)]
    pub fn preservation(&self) -> &[String] {
        &self.preservation
    }

    pub fn counts(&self) -> (usize, usize, usize, usize) {
        let universe = &self.value["universe"];
        let bodies = universe["bodies"].as_array().map_or(0, Vec::len);
        let sectors = universe["sectors"].as_array().map_or(0, Vec::len);
        let catalog = universe["catalog"].as_array().map_or(0, Vec::len);
        let mods = mod_order(&self.value);
        (bodies, sectors, catalog, mods)
    }

    #[cfg(test)]
    pub fn extension_label(&self) -> String {
        let universe = &self.value["universe"];
        let bodies = universe["bodies"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let sectors = universe["sectors"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let mut parts = Vec::new();
        let textures = bodies
            .iter()
            .filter(|body| {
                body["textureName"]
                    .as_str()
                    .is_some_and(|value| !value.is_empty())
            })
            .count();
        let seeds = bodies
            .iter()
            .filter(|body| body["seed"].as_i64().is_some())
            .count();
        let catalog = universe["catalog"].as_array().map_or(0, Vec::len);
        let mods = mod_order(&self.value);
        let host_extras = ["serverName", "instancePath", "gamePort", "steamPort"]
            .iter()
            .filter(|key| !self.value["host"][*key].is_null())
            .count();
        let nested = sectors
            .iter()
            .filter(|sector| !sector["parent"].is_null() || !sector["role"].is_null())
            .count();
        if textures > 0 {
            parts.push(format!("{textures} texture name(s)"));
        }
        if seeds > 0 {
            parts.push(format!("{seeds} seed(s)"));
        }
        if catalog > 0 {
            parts.push(format!("catalog {catalog}"));
        }
        if mods > 0 {
            parts.push(format!("mod order {mods}"));
        }
        if host_extras > 0 {
            parts.push(format!("{host_extras} host field(s)"));
        }
        if nested > 0 {
            parts.push(format!("{nested} nested sector(s)"));
        }
        if !universe["generalSector"].is_null() {
            parts.push("General Sector".into());
        }
        if parts.is_empty() {
            "No optional fields".into()
        } else {
            format!("Preserved: {}", parts.join(" · "))
        }
    }

    pub fn json_text(&self) -> String {
        let mut text = serde_json::to_string_pretty(&self.value).unwrap_or_else(|_| "{}".into());
        text.push_str(SAVE_NEWLINE);
        text
    }

    /// Applies an editor mutation, marks the draft dirty and revalidates it.
    /// The raw value is retained, so unknown fields survive editing too.
    pub fn edit(&mut self, change: impl FnOnce(&mut Value)) {
        change(&mut self.value);
        self.dirty = true;
        let (preservation, _) = preservation(&self.value);
        self.preservation = preservation;
        if self.validation.supported {
            self.validation = validate_text(&self.json_text());
        }
    }

    /// Saves to an explicit path with a same-directory temporary file and a
    /// replacing move. The current draft is left untouched on every failure.
    pub fn save_to(&mut self, path: &Path) -> Result<(), String> {
        let bytes = self.json_text();
        atomic_write(path, bytes.as_bytes())
            .map_err(|error| format!("Could not save {}: {error}", path.display()))?;
        self.source = Some(path.to_path_buf());
        self.dirty = false;
        Ok(())
    }
}

/// Writes any native planning document through the same atomic replacement
/// path as a universe draft. Used by the Server setup review export.
pub fn write_json_atomic(path: &Path, value: &Value) -> Result<(), String> {
    let mut text = serde_json::to_string_pretty(value)
        .map_err(|error| format!("Could not serialize {}: {error}", path.display()))?;
    text.push_str(SAVE_NEWLINE);
    atomic_write(path, text.as_bytes())
        .map_err(|error| format!("Could not write {}: {error}", path.display()))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenError {
    pub message: String,
}

impl fmt::Display for OpenError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

fn supported_plan(value: &Value) -> bool {
    matches!(value["schemaVersion"].as_u64(), Some(1 | 2)) && value["units"] == "km"
}

fn schema_label(value: &Value) -> String {
    match value["schemaVersion"].as_u64() {
        Some(version) => format!("schema {version}"),
        None => "an unknown schema".into(),
    }
}

fn units_label(value: &Value) -> String {
    value["units"].as_str().unwrap_or("unspecified").into()
}

fn validate_text(text: &str) -> Validation {
    match heimdall_sector::compile_json(text, 1) {
        Ok(compiled) => Validation {
            supported: true,
            errors: Vec::new(),
            warnings: compiled
                .warnings
                .iter()
                .map(|warning| format!("{} ({})", warning.message, warning.path))
                .collect(),
        },
        Err(diagnostics) => Validation {
            supported: true,
            errors: diagnostics
                .iter()
                .map(|error| format!("{} ({})", error.message, error.path))
                .collect(),
            warnings: Vec::new(),
        },
    }
}

fn mod_order(value: &Value) -> usize {
    ["modPriority", "mods", "modOrder"]
        .iter()
        .find_map(|key| value[*key].as_array().map(Vec::len))
        .unwrap_or(0)
}

/// Known fields in the authoring format, including fields the validator
/// ignores but the editor and host workflow use. Anything else is reported and
/// left in the JSON untouched.
fn preservation(value: &Value) -> (Vec<String>, usize) {
    let mut unknown = Vec::new();
    scan_object(
        value,
        "$",
        &[
            "schemaVersion",
            "units",
            "world",
            "host",
            "universe",
            "modPriority",
            "mods",
            "modOrder",
        ],
        &mut unknown,
    );
    scan_object(&value["world"], "$.world", &["id", "name"], &mut unknown);
    scan_object(
        &value["host"],
        "$.host",
        &[
            "nodeId",
            "serverName",
            "instancePath",
            "gamePort",
            "steamPort",
        ],
        &mut unknown,
    );
    scan_object(
        &value["universe"],
        "$.universe",
        &["bodies", "sectors", "generalSector", "catalog"],
        &mut unknown,
    );
    if let Some(bodies) = value["universe"]["bodies"].as_array() {
        for (index, body) in bodies.iter().enumerate() {
            scan_object(
                body,
                &format!("$.universe.bodies[{index}]"),
                &[
                    "id",
                    "kind",
                    "name",
                    "position",
                    "radius",
                    "definition",
                    "seed",
                    "textureName",
                    "palette",
                    "source",
                ],
                &mut unknown,
            );
        }
    }
    if let Some(sectors) = value["universe"]["sectors"].as_array() {
        for (index, sector) in sectors.iter().enumerate() {
            scan_object(
                sector,
                &format!("$.universe.sectors[{index}]"),
                &[
                    "id", "kind", "name", "owner", "position", "radius", "size", "role", "parent",
                    "world",
                ],
                &mut unknown,
            );
        }
    }
    if let Some(catalog) = value["universe"]["catalog"].as_array() {
        for (index, entry) in catalog.iter().enumerate() {
            scan_object(
                entry,
                &format!("$.universe.catalog[{index}]"),
                &["id", "name", "gravity", "source"],
                &mut unknown,
            );
        }
    }
    scan_object(
        &value["universe"]["generalSector"],
        "$.universe.generalSector",
        &["id", "name", "owner", "world"],
        &mut unknown,
    );
    let mut messages = Vec::new();
    if unknown.is_empty() {
        messages.push("No unrecognized fields; every authored field is recognized.".into());
    } else {
        let listed = unknown
            .iter()
            .take(6)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        let tail = if unknown.len() > 6 {
            format!(" and {} more", unknown.len() - 6)
        } else {
            String::new()
        };
        messages.push(format!(
            "{} unrecognized field(s) will be preserved verbatim: {listed}{tail}.",
            unknown.len()
        ));
    }
    (messages, unknown.len())
}

fn scan_object(value: &Value, path: &str, known: &[&str], unknown: &mut Vec<String>) {
    let Some(object) = value.as_object() else {
        return;
    };
    for key in object.keys() {
        if !known.contains(&key.as_str()) {
            unknown.push(format!("{path}.{key}"));
        }
    }
}

fn atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty());
    let parent = parent.unwrap_or_else(|| Path::new("."));
    if !parent.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("the folder {} does not exist", parent.display()),
        ));
    }
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("heimdall-plan.json");
    let temporary = parent.join(format!(".{name}.{}.tmp", std::process::id()));
    let result = (|| -> io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        replace_file(&temporary, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

#[cfg(windows)]
fn replace_file(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };
    let from: Vec<u16> = from.as_os_str().encode_wide().chain([0]).collect();
    let to: Vec<u16> = to.as_os_str().encode_wide().chain([0]).collect();
    let moved = unsafe {
        MoveFileExW(
            from.as_ptr(),
            to.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if moved == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn replace_file(from: &Path, to: &Path) -> io::Result<()> {
    fs::rename(from, to)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NESTED: &str = r#"{
      "schemaVersion": 2,
      "units": "km",
      "world": { "id": "sol", "name": "Sol System" },
      "host": { "nodeId": "node-1", "serverName": "Heimdall Cluster", "instancePath": "C:/Servers/Heimdall", "gamePort": 27015, "steamPort": 27016 },
      "modPriority": ["alpha-mod", "beta-mod"],
      "universe": {
        "bodies": [
          { "id": "earth", "kind": "planet", "name": "Earthlike", "position": [-180, 0, -90], "radius": 60, "definition": "EarthLike", "seed": 1941, "textureName": "earth.png" },
          { "id": "mars", "kind": "planet", "name": "Mars", "position": [170, 5, -35], "radius": 42, "definition": "Mars", "seed": 708, "palette": "warm" }
        ],
        "generalSector": { "id": "general", "name": "Deep space", "owner": "node-1", "world": "sol" },
        "sectors": [
          { "id": "sol-space", "kind": "sphere", "name": "Sol Space", "owner": "node-1", "position": [0, 0, 0], "radius": 380, "role": "space", "world": "sol" },
          { "id": "earth-sector", "kind": "sphere", "name": "Earthlike", "owner": "node-1", "position": [-180, 0, -90], "radius": 80, "role": "planet", "parent": "sol-space", "world": "sol" },
          { "id": "mars-sector", "kind": "box", "name": "Mars", "owner": "node-2", "position": [170, 5, -35], "radius": 65, "size": [130, 130, 130], "role": "planet", "parent": "sol-space", "world": "sol" }
        ],
        "catalog": [
          { "id": "EarthLike", "name": "EarthLike", "gravity": "1.0", "source": "mod.zip / PlanetGeneratorDefinitions.sbc" }
        ]
      },
      "x-notes": { "keep": ["this", "extension"] }
    }"#;

    fn temp_dir(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("heimdall-u06-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("temp dir");
        path
    }

    #[test]
    fn starter_is_valid_and_dirty() {
        let draft = Draft::starter();
        assert!(draft.dirty());
        assert!(draft.validation().supported);
        assert!(draft.validation().errors.is_empty());
        assert!(draft.source().is_none());
        assert_eq!(draft.counts().0, 1);
    }

    #[test]
    fn nested_plan_round_trips_without_losing_fields_or_order() {
        let original: Value = serde_json::from_str(NESTED).unwrap();
        let (mut draft, unsupported) = Draft::open_text(NESTED, None).expect("open");
        assert!(unsupported.is_none());
        assert!(
            draft.validation().errors.is_empty(),
            "{:?}",
            draft.validation().errors
        );
        assert!(!draft.dirty());
        let (bodies, sectors, catalog, mods) = draft.counts();
        assert_eq!((bodies, sectors, catalog, mods), (2, 3, 1, 2));
        assert_eq!(
            draft.value()["modPriority"],
            json!(["alpha-mod", "beta-mod"])
        );
        assert_eq!(draft.value()["universe"]["bodies"][0]["seed"], 1941);
        assert!(draft.extension_label().contains("mod order 2"));

        let dir = temp_dir("roundtrip");
        let path = dir.join("plan.json");
        draft.save_to(&path).expect("save");
        assert!(!draft.dirty());
        let (reopened, unsupported) = Draft::open_path(&path).expect("reopen");
        assert!(unsupported.is_none());
        assert_eq!(reopened.value(), &original);
        assert_eq!(reopened.value()["units"], "km");
        assert_eq!(
            reopened.value()["x-notes"]["keep"],
            json!(["this", "extension"])
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn flat_plan_preserves_host_catalog_textures_and_unknown_body_fields() {
        let text = r##"{
          "schemaVersion": 1, "units": "km",
          "host": { "serverName": "Heimdall Cluster", "nodeId": "node-01", "instancePath": "C:/Servers/Heimdall", "gamePort": 27015, "steamPort": 27016 },
          "universe": {
            "bodies": [
              { "id": "earth", "kind": "planet", "name": "Earthlike", "definition": "EarthLike", "position": [-225, 0, -40], "radius": 60, "textureName": "test-preview.png" },
              { "id": "mars", "kind": "planet", "name": "Mars", "definition": "Mars", "position": [245, -23, 85], "radius": 44, "palette": "warm", "x-color": "#cc6644" }
            ],
            "sectors": [
              { "id": "near", "kind": "sphere", "name": "Earth sector", "owner": "node-01", "position": [-171, 5, -10], "radius": 169, "size": [330, 330, 330] },
              { "id": "far", "kind": "box", "name": "Mars sector", "owner": "node-02", "position": [245, -23, 85], "radius": 100, "size": [230, 190, 220] }
            ],
            "catalog": [ { "id": "EarthLike", "name": "EarthLike", "gravity": "1.0", "source": "fixture.zip / PlanetGeneratorDefinitions.sbc" } ]
          }
        }"##;
        let original: Value = serde_json::from_str(text).unwrap();
        let (draft, unsupported) = Draft::open_text(text, None).expect("open");
        assert!(unsupported.is_none());
        assert!(
            draft.validation().errors.is_empty(),
            "{:?}",
            draft.validation().errors
        );
        assert!(draft.preservation()[0].contains("x-color"));
        assert!(draft.extension_label().contains("texture"));
        let round_trip: Value = serde_json::from_str(&draft.json_text()).unwrap();
        assert_eq!(round_trip, original);
        assert_eq!(round_trip["host"]["instancePath"], "C:/Servers/Heimdall");
        assert_eq!(round_trip["universe"]["catalog"][0]["gravity"], "1.0");
    }

    #[test]
    fn malformed_json_reports_a_position_and_is_rejected() {
        let error = Draft::open_text("{ \"schemaVersion\": 2, ", None).expect_err("reject");
        assert!(error.message.contains("not valid JSON"));
        assert!(error.message.contains("line"));
    }

    #[test]
    fn unsupported_schema_is_flagged_but_preserved_for_confirmation() {
        let text = r#"{ "schemaVersion": 3, "units": "m", "host": { "nodeId": "node-1" }, "universe": { "bodies": [], "sectors": [], "x-future": true } }"#;
        let (draft, unsupported) = Draft::open_text(text, None).expect("preserve");
        let warning = unsupported.expect("unsupported warning");
        assert!(warning.contains("schema 3"));
        assert!(warning.contains("cannot validate"));
        assert!(!draft.validation().supported);
        assert_eq!(draft.value()["universe"]["x-future"], true);
    }

    #[test]
    fn utf8_bom_does_not_reject_an_otherwise_valid_plan() {
        let text = format!("\u{feff}{NESTED}");
        let (draft, unsupported) = Draft::open_text(&text, None).expect("BOM accepted");
        assert!(unsupported.is_none());
        assert!(draft.validation().errors.is_empty());
        assert_eq!(draft.value()["world"]["id"], "sol");
    }

    #[test]
    fn save_replaces_an_existing_file_and_leaves_no_temp_file() {
        let dir = temp_dir("replace");
        let path = dir.join("plan.json");
        fs::write(&path, "old contents").unwrap();
        let mut draft = Draft::starter();
        draft.save_to(&path).expect("save over existing");
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"schemaVersion\": 2"));
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        assert!(!draft.dirty());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn editing_a_body_updates_json_dirty_state_and_validation() {
        let (mut draft, _) = Draft::open_text(NESTED, None).expect("open");
        assert!(!draft.dirty());
        draft.edit(|value| {
            let bodies = value["universe"]["bodies"].as_array_mut().unwrap();
            bodies[0]["position"][0] = json!(-200.0);
            bodies[0]["radius"] = json!(61.5);
            bodies[0]["seed"] = json!(2001);
        });
        assert!(draft.dirty());
        assert_eq!(draft.value()["universe"]["bodies"][0]["radius"], 61.5);
        assert_eq!(draft.value()["universe"]["bodies"][0]["seed"], 2001);
        assert!(draft.validation().supported);
        let round_trip: Value = serde_json::from_str(&draft.json_text()).unwrap();
        assert_eq!(round_trip["universe"]["bodies"][0]["position"][0], -200.0);
    }

    #[test]
    fn u07_fixture_accepts_nested_negative_two_moons_and_missing_definitions() {
        let text = r#"{
          "schemaVersion": 2, "units": "km",
          "world": { "id": "fixture", "name": "Fixture" },
          "host": { "nodeId": "node-1" },
          "universe": {
            "bodies": [
              { "id": "moon-a", "kind": "moon", "name": "Moon A", "position": [-30, -10, -40], "radius": 8, "seed": 11 },
              { "id": "moon-b", "kind": "moon", "name": "Moon B", "position": [25, 0, -55], "radius": 6, "seed": 12 },
              { "id": "planet-a", "kind": "planet", "name": "Planet A", "position": [-20, 0, 10], "radius": 20, "seed": 13 }
            ],
            "sectors": [
              { "id": "root", "kind": "sphere", "name": "Root", "owner": "node-1", "position": [0, 0, 0], "radius": 120, "role": "space", "world": "fixture" },
              { "id": "branch", "kind": "sphere", "name": "Branch", "owner": "node-1", "position": [-20, 0, 10], "radius": 50, "parent": "root", "role": "planet", "world": "fixture" }
            ],
            "generalSector": { "id": "general", "name": "Deep space", "owner": "node-1", "world": "fixture" }
          }
        }"#;
        let (draft, unsupported) = Draft::open_text(text, None).expect("open fixture");
        assert!(unsupported.is_none());
        assert!(
            draft.validation().errors.is_empty(),
            "{:?}",
            draft.validation().errors
        );
        let (bodies, sectors, _, _) = draft.counts();
        assert_eq!((bodies, sectors), (3, 2));
        assert_eq!(draft.value()["universe"]["bodies"][0]["kind"], "moon");
        assert_eq!(draft.value()["universe"]["bodies"][1]["kind"], "moon");
        assert_eq!(draft.value()["universe"]["bodies"][0]["position"][0], -30.0);
        assert!(draft.value()["universe"]["bodies"][0]["definition"].is_null());
        assert_eq!(draft.value()["universe"]["sectors"][1]["parent"], "root");
    }

    #[test]
    fn u07_overlap_and_invalid_values_are_reported_without_panicking() {
        let text = r#"{
          "schemaVersion": 2, "units": "km",
          "world": { "id": "overlap", "name": "Overlap" },
          "host": { "nodeId": "node-1" },
          "universe": {
            "bodies": [
              { "id": "one", "kind": "planet", "name": "One", "position": [0, 0, 0], "radius": 40 },
              { "id": "two", "kind": "moon", "name": "Two", "position": [10, 0, 0], "radius": 20 }
            ],
            "sectors": [
              { "id": "space", "kind": "sphere", "name": "Space", "owner": "node-1", "position": [0, 0, 0], "radius": 200, "role": "space" }
            ]
          }
        }"#;
        let (draft, _) = Draft::open_text(text, None).expect("open overlap fixture");
        assert!(
            draft
                .validation()
                .errors
                .iter()
                .any(|error| error.contains("overlap")),
            "{:?}",
            draft.validation().errors
        );
        let (mut starter, _) =
            Draft::open_text(&Draft::starter().json_text(), None).expect("starter");
        starter.edit(|value| {
            value["universe"]["bodies"][0]["radius"] = json!(0.0);
        });
        assert!(!starter.validation().errors.is_empty());
        assert!(starter.dirty());
    }

    #[test]
    fn u07_removing_a_parent_reparents_children_and_stays_valid() {
        let text = r#"{
          "schemaVersion": 2, "units": "km",
          "world": { "id": "nested", "name": "Nested" },
          "host": { "nodeId": "node-1" },
          "universe": {
            "bodies": [
              { "id": "probe", "kind": "planet", "name": "Probe", "position": [-50, 0, 20], "radius": 5, "seed": 5 }
            ],
            "sectors": [
              { "id": "root", "kind": "sphere", "name": "Root", "owner": "node-1", "position": [0, 0, 0], "radius": 200, "role": "space" },
              { "id": "branch", "kind": "sphere", "name": "Branch", "owner": "node-1", "position": [-50, 0, 20], "radius": 70, "parent": "root", "role": "planet" }
            ]
          }
        }"#;
        let (mut draft, _) = Draft::open_text(text, None).expect("open nested fixture");
        draft.edit(|value| {
            let sectors = value["universe"]["sectors"].as_array_mut().unwrap();
            for sector in sectors.iter_mut() {
                if sector["parent"].as_str() == Some("root") {
                    sector["parent"] = Value::Null;
                    sector["role"] = json!("space");
                }
            }
            sectors.retain(|sector| sector["id"] != "root");
        });
        assert_eq!(draft.counts().1, 1);
        assert!(draft.value()["universe"]["sectors"][0]["parent"].is_null());
        assert_eq!(draft.value()["universe"]["sectors"][0]["role"], "space");
        assert!(draft.validation().supported);
        assert!(
            draft.validation().errors.is_empty(),
            "{:?}",
            draft.validation().errors
        );
    }
}
