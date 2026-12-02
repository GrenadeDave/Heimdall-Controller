//! L3-18: giving any rank (owner included) and the custom-rank editor, on
//! `PUT /v1/commands/subjects/{id}/rank` and `PUT /v1/commands/ranks/{name}`
//! (COMMANDS.md §7). Toolkit-free so the rules are tested here; the Controller
//! still judges every write.

use std::collections::BTreeSet;

use serde_json::{Value, json};

use super::maintenance::Rank;

/// Per command: the base decides, always allowed, or never allowed.
pub const BASE: &str = "Base";
pub const ALLOW: &str = "Allow";
pub const NEVER: &str = "Never";

/// `player` < `moderator` < `admin` < `owner`; anything else sorts last.
pub fn level_order(level: &str) -> u8 {
    match level {
        "player" => 0,
        "moderator" => 1,
        "admin" => 2,
        "owner" => 3,
        _ => 4,
    }
}

/// One command a rank can allow or deny: a catalogue command, or a plugin's.
#[derive(Clone, Debug, PartialEq)]
pub struct Command {
    pub name: String,
    /// The lowest built-in rank that runs it.
    pub level: String,
    pub summary: String,
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_string()
}

/// `GET /v1/commands/catalog`: the built-in commands players type (internal
/// ones left out), then plugin commands at their effective level.
pub fn parse_catalog(value: &Value) -> Option<Vec<Command>> {
    let commands = value["commands"].as_array()?;
    let mut list: Vec<Command> = commands
        .iter()
        .filter(|c| c["internal"] != true)
        .filter_map(|c| {
            let name = text(&c["name"]);
            (!name.is_empty()).then(|| Command {
                name,
                level: text(&c["level"]),
                summary: text(&c["summary"]),
            })
        })
        .collect();
    for e in value["extensions"].as_array().into_iter().flatten() {
        let name = text(&e["name"]);
        if name.is_empty() || list.iter().any(|c| c.name == name) {
            continue;
        }
        let level = match text(&e["effectiveLevel"]) {
            l if l.is_empty() => text(&e["level"]),
            l => l,
        };
        list.push(Command {
            name,
            level,
            summary: text(&e["summary"]),
        });
    }
    Some(list)
}

/// The rank being edited. Grants and denies the catalogue doesn't list (an
/// internal command, a plugin not registered now) are kept as loaded.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Editor {
    pub name: String,
    pub base: String,
    pub grants: BTreeSet<String>,
    pub denies: BTreeSet<String>,
}

impl Editor {
    pub fn new() -> Self {
        Self {
            base: "moderator".into(),
            ..Self::default()
        }
    }

    pub fn from_rank(rank: &Rank) -> Self {
        Self {
            name: rank.name.clone(),
            base: rank.base.clone(),
            grants: rank.grants.iter().cloned().collect(),
            denies: rank.denies.iter().cloned().collect(),
        }
    }

    pub fn choice(&self, command: &str) -> &'static str {
        if self.grants.contains(command) {
            ALLOW
        } else if self.denies.contains(command) {
            NEVER
        } else {
            BASE
        }
    }

    pub fn set_choice(&mut self, command: &str, choice: &str) {
        self.grants.remove(command);
        self.denies.remove(command);
        match choice {
            ALLOW => {
                self.grants.insert(command.to_string());
            }
            NEVER => {
                self.denies.insert(command.to_string());
            }
            _ => {}
        }
    }

    /// Whether the base alone lets this rank run a command of `level`.
    pub fn base_runs(&self, level: &str) -> bool {
        level_order(level) <= level_order(&self.base)
    }

    /// The name as the Controller requires it, checked before sending.
    pub fn check_name(&self) -> Result<(), String> {
        let name = self.name.as_str();
        if name.is_empty() {
            return Err("Give the rank a name.".into());
        }
        if level_order(name) < 4 {
            return Err(format!(
                "{name} is a built-in rank. Choose another name for a custom rank."
            ));
        }
        if !valid_name(name) {
            return Err(NAME_RULE.into());
        }
        Ok(())
    }

    /// `PUT /v1/commands/ranks/{name}` body.
    pub fn put_body(&self) -> Value {
        json!({
            "base": self.base,
            "grants": self.grants.iter().collect::<Vec<_>>(),
            "denies": self.denies.iter().collect::<Vec<_>>(),
        })
    }

    /// What the rank can run, in words (the base, then the changes).
    pub fn summary(&self) -> String {
        let mut s = format!("Runs what a {} runs", self.base);
        if !self.grants.is_empty() {
            let list: Vec<&str> = self.grants.iter().map(String::as_str).collect();
            s.push_str(&format!(", plus {}", list.join(", ")));
        }
        if !self.denies.is_empty() {
            let list: Vec<&str> = self.denies.iter().map(String::as_str).collect();
            s.push_str(&format!(", but never {}", list.join(", ")));
        }
        s.push('.');
        s
    }
}

pub const NAME_RULE: &str =
    "Up to 32 characters: lowercase letters, digits, - and _ only (for example event-staff).";

/// The Controller's `valid_rank_name`.
pub fn valid_name(name: &str) -> bool {
    (1..=32).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// Who the rank can act on (kick, mute, teleport, ban), by the Controller's
/// L5-22 rule (`commands.rs` `outranks`): a command its base runs acts on
/// lower bases; a command you allow acts one step above the base, never above
/// the command's own level; and someone with the same base who may run the
/// same command is a peer, so neither can act on the other.
pub fn base_note(base: &str) -> &'static str {
    match base {
        "player" => {
            "Based on player: a command you allow acts one step up, as a moderator. A helper allowed mute or kick can act on plain players, but not on other helpers who can run it, or on moderators, admins or owners."
        }
        "moderator" => {
            "Based on moderator: its own commands act on players. A command you allow acts one step up, so it also reaches moderators, but never other ranks like this one who can run it, or admins and owners."
        }
        "admin" => {
            "Based on admin: it can act on players and moderators, but not on other admins or owners."
        }
        _ => "",
    }
}

/// The question before deleting a custom rank.
pub fn delete_question(rank: &str) -> String {
    format!(
        "Delete the rank {rank}? Its allowed and never-allowed commands are lost. The Controller refuses while anyone still holds it."
    )
}

/// The Controller's refusal codes for a rank write, in words.
pub fn refused_words(error: &str) -> Option<String> {
    let words = if error.contains("invalid-rank-name") {
        NAME_RULE.to_string()
    } else if error.contains("builtin-rank") {
        "That is a built-in rank; built-in ranks can't be changed. Choose another name.".into()
    } else if error.contains("invalid-rank-base") {
        "A custom rank is based on player, moderator or admin.".into()
    } else if error.contains("unknown-command") {
        "One of the allowed or denied commands isn't in the Controller's catalogue. Refresh and choose again.".into()
    } else if error.contains("grant-and-deny") {
        "A command can't be both allowed and never allowed.".into()
    } else if error.contains("rank-in-use") {
        "Someone still holds this rank. Give them another rank under Assignments first, then delete it.".into()
    } else if error.contains("unknown-rank") {
        "The Controller doesn't have that rank. Refresh the ranks and choose again.".into()
    } else if error.contains("invalid-subject") {
        "That isn't a Steam ID (digits only) or console.".into()
    } else {
        return None;
    };
    Some(words)
}

/// The question before an assignment. Owner says what it gives away.
pub fn assign_question(subject: &str, rank: &str, current: Option<&str>) -> String {
    let now = match current {
        Some(r) if r != rank => format!(" They are {r} now."),
        _ => String::new(),
    };
    match rank {
        "owner" => format!(
            "Make {subject} an owner?{now} An owner can run every command on every server, including bans and rank changes for everyone else, and nobody in game can act on them. Give it only to people you trust with the whole cluster."
        ),
        "player" => format!(
            "Make {subject} a player?{now} They lose any staff commands at once, on every server."
        ),
        _ => format!(
            "Give {subject} the rank {rank}?{now} It applies at once, on every server, to the next command they type."
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog() -> Value {
        json!({"schema": "heimdall.command-catalog.v1",
            "commands": [
                {"name": "help", "level": "player", "internal": false, "summary": "Lists commands"},
                {"name": "kick", "level": "moderator", "internal": false, "summary": "Kicks a player"},
                {"name": "backup.list", "level": "admin", "internal": true, "summary": "x"},
                {"name": "ban", "level": "admin", "internal": false, "summary": "Bans"}],
            "extensions": [
                {"name": "ext.grids.list", "level": "admin", "effectiveLevel": "moderator", "summary": "Lists grids"},
                {"name": "kick", "level": "player"}]})
    }

    #[test]
    fn catalogue_leaves_out_internal_and_adds_plugins_at_their_level() {
        let list = parse_catalog(&catalog()).unwrap();
        let names: Vec<&str> = list.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["help", "kick", "ban", "ext.grids.list"]);
        assert_eq!(list[3].level, "moderator");
        assert!(parse_catalog(&json!({})).is_none());
    }

    #[test]
    fn choices_round_trip_and_keep_unlisted_entries() {
        let rank = Rank {
            name: "event-staff".into(),
            base: "moderator".into(),
            builtin: false,
            grants: vec!["tp".into(), "ext.gone.cmd".into()],
            denies: vec!["kick".into()],
        };
        let mut e = Editor::from_rank(&rank);
        assert_eq!(e.choice("tp"), ALLOW);
        assert_eq!(e.choice("kick"), NEVER);
        assert_eq!(e.choice("help"), BASE);
        e.set_choice("kick", ALLOW);
        e.set_choice("tp", BASE);
        assert_eq!(
            e.put_body(),
            json!({"base": "moderator", "grants": ["ext.gone.cmd", "kick"], "denies": []})
        );
        assert_eq!(
            e.summary(),
            "Runs what a moderator runs, plus ext.gone.cmd, kick."
        );
        assert!(e.base_runs("moderator") && !e.base_runs("admin"));
    }

    #[test]
    fn names_are_checked_like_the_controller() {
        let mut e = Editor::new();
        assert_eq!(e.check_name(), Err("Give the rank a name.".into()));
        e.name = "admin".into();
        assert!(e.check_name().unwrap_err().contains("built-in"));
        e.name = "Event Staff".into();
        assert_eq!(e.check_name(), Err(NAME_RULE.into()));
        e.name = "event-staff_2".into();
        assert_eq!(e.check_name(), Ok(()));
        assert!(!valid_name(&"a".repeat(33)));
    }

    #[test]
    fn refusals_and_questions_in_words() {
        assert_eq!(
            refused_words("HTTP 400 grant-and-deny").unwrap(),
            "A command can't be both allowed and never allowed."
        );
        assert!(
            refused_words("HTTP 400 builtin-rank")
                .unwrap()
                .contains("built-in")
        );
        assert!(refused_words("store-busy").is_none());
        let q = assign_question("76561198000000001", "owner", Some("admin"));
        assert!(q.starts_with("Make 76561198000000001 an owner? They are admin now."));
        assert!(q.contains("trust"));
        assert!(assign_question("console", "vip", None).starts_with("Give console the rank vip?"));
        // L5-22: a granted command acts one step above the base.
        assert!(base_note("player").contains("can act on plain players"));
        assert!(base_note("moderator").contains("reaches moderators"));
        assert!(
            refused_words("HTTP 409 rank-in-use")
                .unwrap()
                .contains("still holds")
        );
        assert!(delete_question("vip").starts_with("Delete the rank vip?"));
    }
}
