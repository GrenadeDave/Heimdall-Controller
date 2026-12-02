//! A plan file as the migration tools use it: the compiled sector map plus
//! the owner's straddler decisions from `migration.straddlers`.

use crate::split::{Decisions, decisions_from_plan};
use heimdall_sector::CompiledMap;
use serde_json::Value;
use std::path::Path;

pub struct LoadedPlan {
    pub value: Value,
    pub map: CompiledMap,
    pub decisions: Decisions,
}

/// Parses, compiles (revision 1) and reads decisions. Errors are plain lines.
pub fn load_plan_text(text: &str) -> Result<LoadedPlan, Vec<String>> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let value: Value =
        serde_json::from_str(text).map_err(|error| vec![format!("plan is not JSON: {error}")])?;
    let map = heimdall_sector::compile_json(text, 1)
        .map(|compiled| compiled.map)
        .map_err(|errors| {
            errors
                .into_iter()
                .map(|e| format!("plan error: {} {} {}", e.code, e.path, e.message))
                .collect::<Vec<_>>()
        })?;
    let decisions = decisions_from_plan(&value).map_err(|error| vec![error])?;
    Ok(LoadedPlan {
        value,
        map,
        decisions,
    })
}

pub fn load_plan(path: &Path) -> Result<LoadedPlan, Vec<String>> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| vec![format!("Could not read {}: {error}", path.display())])?;
    load_plan_text(&text)
}
