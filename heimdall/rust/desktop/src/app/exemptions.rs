//! L3-17: the cleanup policy's exemption lists (L2-26, BACKUP-SCHEDULES.md §7).
//!
//! Toolkit-free: the two text boxes ⇄ `filters.exemptFactions` and
//! `filters.exemptGridNames`, the same checks as the Controller's
//! `validate_exemptions` (in words, per entry), the field a `400`/`422
//! cleanup-policy-invalid` names, and the preview's exemption reasons in words.

use serde_json::{Value, json};
use std::collections::BTreeSet;

pub const FACTIONS: &str = "filters.exemptFactions";
pub const NAMES: &str = "filters.exemptGridNames";
pub const MAX_ENTRIES: usize = 100;
pub const MAX_TAG_CHARS: usize = 8;
pub const MAX_PATTERN_CHARS: usize = 64;

/// Faction tags from the box: split on commas, spaces and new lines.
/// Tags have no spaces in the game, so any of those separates them.
pub fn parse_factions(text: &str) -> Vec<String> {
    text.split(|c: char| c == ',' || c == ';' || c.is_whitespace())
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .collect()
}

/// Grid-name patterns from the box: one per line (names may hold commas and
/// spaces). Blank lines are skipped; each line is trimmed, since a padded
/// pattern would never match a name the way the owner meant.
pub fn parse_names(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .collect()
}

fn list(policy: &Value, key: &str) -> Vec<String> {
    policy["filters"][key]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// The two lists of a loaded policy, as they go in the boxes.
pub fn boxes_of(policy: &Value) -> (String, String) {
    (
        list(policy, "exemptFactions").join(", "),
        list(policy, "exemptGridNames").join("\n"),
    )
}

/// What a check found in one list, in words, or `None` when the list is fine.
/// The same rules as the Controller (L2-26); the Controller stays the judge.
pub fn check_factions(tags: &[String]) -> Option<String> {
    check(tags, MAX_TAG_CHARS, "faction tags", |_| None)
}

pub fn check_names(patterns: &[String]) -> Option<String> {
    check(patterns, MAX_PATTERN_CHARS, "name patterns", |p| {
        p.chars().all(|c| c == '*').then(|| {
            format!("\u{201c}{p}\u{201d} would keep every grid. Name the grids to keep instead.")
        })
    })
}

fn check(
    values: &[String],
    max_chars: usize,
    what: &str,
    extra: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    if values.len() > MAX_ENTRIES {
        return Some(format!(
            "{} {what}: the most is {MAX_ENTRIES}.",
            values.len()
        ));
    }
    let mut seen = BTreeSet::new();
    for value in values {
        if value.chars().any(char::is_control) {
            return Some(format!(
                "\u{201c}{}\u{201d} has a control character.",
                value.escape_debug()
            ));
        }
        if value.chars().count() > max_chars {
            return Some(format!(
                "\u{201c}{value}\u{201d} is longer than {max_chars} characters."
            ));
        }
        if let Some(why) = extra(value) {
            return Some(why);
        }
        if !seen.insert(value.to_lowercase()) {
            return Some(format!(
                "\u{201c}{value}\u{201d} is listed twice (capital letters don't matter)."
            ));
        }
    }
    None
}

/// The policy with the boxes' lists in it. An empty list is left out, as the
/// Controller writes it. When either list differs from the loaded file, the
/// revision goes up by one, so a plan never names two policies by one revision.
pub fn with_lists(loaded: &Value, factions: &[String], names: &[String]) -> Value {
    let mut policy = loaded.clone();
    let changed =
        list(loaded, "exemptFactions") != factions || list(loaded, "exemptGridNames") != names;
    if !policy["filters"].is_object() {
        policy["filters"] = json!({});
    }
    let filters = policy["filters"]
        .as_object_mut()
        .expect("filters is an object");
    for (key, values) in [("exemptFactions", factions), ("exemptGridNames", names)] {
        if values.is_empty() {
            filters.remove(key);
        } else {
            filters.insert(key.into(), json!(values));
        }
    }
    if changed && let Some(revision) = loaded["revision"].as_u64() {
        policy["revision"] = json!(revision + 1);
    }
    policy
}

/// The file to write for Save as: the policy alone, or inside its wrapper
/// when the file came as `{"policy": {...}}`.
pub fn file_text(document: &Value, policy: &Value) -> String {
    let mut out = document.clone();
    if out["policy"].is_object() {
        out["policy"] = policy.clone();
    } else {
        out = policy.clone();
    }
    let mut text = serde_json::to_string_pretty(&out).unwrap_or_default();
    text.push('\n');
    text
}

/// The list a refusal names: `400`/`422 cleanup-policy-invalid` carries
/// `field` (L2-26). The worker hands refusals over as "HTTP 400:
/// cleanup-policy-invalid (field filters.exemptFactions)".
pub fn refused_field(error: &str) -> Option<&'static str> {
    if !error.contains("cleanup-policy-invalid") {
        return None;
    }
    if error.contains(FACTIONS) {
        Some(FACTIONS)
    } else if error.contains(NAMES) {
        Some(NAMES)
    } else {
        None
    }
}

/// The inline words under a box for a Controller refusal.
pub fn refused_text(field: &str) -> String {
    let rules = if field == FACTIONS {
        "1 to 8 characters each, no repeats, at most 100"
    } else {
        "1 to 64 characters each, no repeats, not only \u{201c}*\u{201d}, at most 100"
    };
    format!("The Controller refused this list, so nothing was queued ({rules}).")
}

/// The preview's state line when the Controller's own policy file is refused.
pub fn preview_refused(field: &str) -> String {
    let which = if field == FACTIONS {
        "NPC faction"
    } else {
        "grid name"
    };
    format!(
        "The {which} keep list in the Controller's own policy file (--cleanup-policy) has a bad entry, so nothing can be previewed. Fix that file; the lists you edit below don't change it."
    )
}

/// An exemption reason of the preview in words, or `None` for other codes.
pub fn reason_words(code: &str, member: Option<&str>, detail: Option<&str>) -> Option<String> {
    let on = member.map(|m| format!(" on {m}")).unwrap_or_default();
    let why = detail.map(|d| format!(": {d}")).unwrap_or_default();
    match code {
        "exempt-faction" => Some(format!("kept by the faction list{why}{on}")),
        "exempt-grid-name" => Some(format!("kept by the name list{why}{on}")),
        "exemption-unknown" => Some(format!(
            "kept to be safe: this server's plugin can't report factions or names yet (older than 0.2.0){on}"
        )),
        _ => None,
    }
}

/// One line for the policy row: what the lists keep.
pub fn summary(factions: &[String], names: &[String]) -> String {
    let n = |count: usize, one: &str, many: &str| {
        format!("{count} {}", if count == 1 { one } else { many })
    };
    match (factions.len(), names.len()) {
        (0, 0) => "Keeps no grids by faction or name".into(),
        (f, 0) => format!("Keeps {}", n(f, "faction", "factions")),
        (0, g) => format!("Keeps {}", n(g, "name pattern", "name patterns")),
        (f, g) => format!(
            "Keeps {} and {}",
            n(f, "faction", "factions"),
            n(g, "name pattern", "name patterns")
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn boxes_parse_and_round_trip() {
        assert_eq!(
            parse_factions(" SPRT, mine\nPIRT;; "),
            v(&["SPRT", "mine", "PIRT"])
        );
        assert_eq!(
            parse_names("Trade Hub*\n\n  *[keep]*  \nEvent Arena, North"),
            v(&["Trade Hub*", "*[keep]*", "Event Arena, North"])
        );
        let policy = json!({"revision": 3, "filters": {"exemptFactions": ["SPRT", "MINE"],
            "exemptGridNames": ["Trade Hub*", "Event Arena"]}});
        assert_eq!(
            boxes_of(&policy),
            (
                "SPRT, MINE".to_string(),
                "Trade Hub*\nEvent Arena".to_string()
            )
        );
        assert_eq!(
            boxes_of(&json!({"filters": {}})),
            (String::new(), String::new())
        );
    }

    #[test]
    fn checks_match_the_controller_rules() {
        assert_eq!(check_factions(&v(&["SPRT", "MINE"])), None);
        assert!(
            check_factions(&v(&["SPRT", "sprt"]))
                .unwrap()
                .contains("listed twice")
        );
        assert!(
            check_factions(&v(&["TOOLONGTAG"]))
                .unwrap()
                .contains("8 characters")
        );
        assert_eq!(check_factions(&v(&["ABCDEFGH"])), None);
        assert!(check_names(&v(&["**"])).unwrap().contains("every grid"));
        assert_eq!(check_names(&v(&["*a*", "Trade Hub ?"])), None);
        assert!(
            check_names(&["x".repeat(65)])
                .unwrap()
                .contains("64 characters")
        );
        assert_eq!(check_names(&["x".repeat(64)]), None);
        assert!(
            check_names(&v(&["a\u{7}b"]))
                .unwrap()
                .contains("control character")
        );
        let many: Vec<String> = (0..101).map(|i| format!("T{i}")).collect();
        assert!(check_factions(&many).unwrap().contains("the most is 100"));
        assert_eq!(check_factions(&many[..100]), None);
    }

    #[test]
    fn lists_go_into_the_policy_and_bump_the_revision_once() {
        let loaded = json!({"id": "p", "revision": 3, "filters": {"ownership": "any",
            "exemptFactions": ["SPRT"]}});
        let same = with_lists(&loaded, &v(&["SPRT"]), &[]);
        assert_eq!(same, loaded);
        let more = with_lists(&loaded, &v(&["SPRT"]), &v(&["Trade Hub*"]));
        assert_eq!(more["revision"], 4);
        assert_eq!(more["filters"]["exemptGridNames"], json!(["Trade Hub*"]));
        assert_eq!(more["filters"]["ownership"], "any");
        let none = with_lists(&loaded, &[], &[]);
        assert!(none["filters"].get("exemptFactions").is_none());
        assert_eq!(none["revision"], 4);
        // A wrapped file keeps its wrapper.
        let doc = json!({"note": "mine", "policy": loaded});
        let text = file_text(&doc, &more);
        let back: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(back["note"], "mine");
        assert_eq!(back["policy"]["revision"], 4);
        let bare: Value = serde_json::from_str(&file_text(&loaded, &more)).unwrap();
        assert_eq!(bare["revision"], 4);
    }

    #[test]
    fn refusals_name_the_list() {
        let f = "HTTP 400: cleanup-policy-invalid (field filters.exemptFactions)";
        assert_eq!(refused_field(f), Some(FACTIONS));
        let g = "HTTP 422: cleanup-policy-invalid (field filters.exemptGridNames)";
        assert_eq!(refused_field(g), Some(NAMES));
        assert_eq!(refused_field("HTTP 422: cleanup-policy-invalid"), None);
        assert_eq!(refused_field("HTTP 400: filters.exemptFactions"), None);
        assert!(refused_text(NAMES).contains("64 characters"));
        assert!(preview_refused(FACTIONS).contains("faction keep list"));
    }

    #[test]
    fn reasons_and_summary_in_words() {
        assert_eq!(
            reason_words(
                "exempt-faction",
                Some("grid-c1"),
                Some("owner's faction SPRT is exempt (sprt)")
            )
            .unwrap(),
            "kept by the faction list: owner's faction SPRT is exempt (sprt) on grid-c1"
        );
        assert!(
            reason_words(
                "exempt-grid-name",
                Some("g"),
                Some("name \"Hub 2\" matches \"Hub*\"")
            )
            .unwrap()
            .starts_with("kept by the name list")
        );
        assert!(
            reason_words("exemption-unknown", Some("g"), None)
                .unwrap()
                .contains("older")
        );
        assert_eq!(reason_words("idle-too-long", None, None), None);
        assert_eq!(summary(&[], &[]), "Keeps no grids by faction or name");
        assert_eq!(
            summary(&v(&["A"]), &v(&["x", "y"])),
            "Keeps 1 faction and 2 name patterns"
        );
    }
}
