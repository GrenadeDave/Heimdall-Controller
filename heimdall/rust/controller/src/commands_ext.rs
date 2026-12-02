//! L5 slice C: chat commands that third-party plugins register through
//! `Heimdall.Sdk` (see `heimdall/PLUGIN-ECOSYSTEM.md` and `heimdall/COMMANDS.md`
//! §11).
//!
//! A node's Commands plugin posts the set its SDK plugins registered
//! (`POST /v1/commands/extensions`). The set is held in memory per node and
//! replaced on every post: after a Controller restart a node re-registers
//! within its refresh interval, and until then its extension commands are
//! `unknown-command` (fail closed). A node is only ever authorized against
//! its **own** registration, so one node cannot change the rank another
//! node's command needs.
//!
//! The operator has the last word through the `extensions` setting: raise or
//! lower the level of any extension command, or disable it. A disabled
//! command is still authorized and audited, as `denied` with reason
//! `disabled-by-operator`.

use super::{CommandSpec, Level, extension_name};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub const REGISTRATION_SCHEMA: &str = "heimdall.command-extensions.v1";
/// Most extension commands one node may register.
pub const MAX_PER_NODE: usize = 64;
pub const MAX_USAGE_CHARS: usize = 128;
pub const MAX_SUMMARY_CHARS: usize = 256;

/// One registered extension command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtensionSpec {
    pub name: String,
    pub plugin: String,
    pub level: Level,
    pub usage: String,
    pub summary: String,
}

impl ExtensionSpec {
    /// The command as the rank model sees it, after operator overrides.
    /// Extension commands never target a player and are never internal.
    pub fn as_spec(&self, level: Level) -> CommandSpec<'_> {
        CommandSpec {
            name: &self.name,
            level,
            targets_player: false,
            internal: false,
            usage: &self.usage,
            summary: &self.summary,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct RegistrationBody {
    pub schema: String,
    pub commands: Vec<EntryBody>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct EntryBody {
    pub name: String,
    pub level: String,
    #[serde(default)]
    pub usage: String,
    #[serde(default)]
    pub summary: String,
}

/// Validate a registration. Bad entries are refused one by one (the rest are
/// kept); a bad schema or too many entries refuses the whole body.
pub fn validate(body: RegistrationBody) -> Result<(Vec<ExtensionSpec>, Vec<Value>), &'static str> {
    if body.schema != REGISTRATION_SCHEMA {
        return Err("schema");
    }
    if body.commands.len() > MAX_PER_NODE {
        return Err("too-many-commands");
    }
    let mut accepted: Vec<ExtensionSpec> = Vec::new();
    let mut refused = Vec::new();
    for entry in body.commands {
        let refusal = match extension_name(&entry.name) {
            None => Some("invalid-name"),
            Some(_) if accepted.iter().any(|spec| spec.name == entry.name) => {
                Some("duplicate-name")
            }
            Some(_) => match Level::parse(&entry.level) {
                // An extension command is at most admin: owner already runs
                // everything, and owner-only would be operator-only.
                None | Some(Level::Owner) => Some("invalid-level"),
                Some(_)
                    if entry.usage.chars().count() > MAX_USAGE_CHARS
                        || entry.summary.chars().count() > MAX_SUMMARY_CHARS
                        || entry
                            .usage
                            .chars()
                            .chain(entry.summary.chars())
                            .any(char::is_control) =>
                {
                    Some("invalid-text")
                }
                Some(level) => {
                    let (plugin, _) = extension_name(&entry.name).unwrap_or_default();
                    accepted.push(ExtensionSpec {
                        plugin: plugin.to_string(),
                        name: entry.name.clone(),
                        level,
                        usage: entry.usage.clone(),
                        summary: entry.summary.clone(),
                    });
                    None
                }
            },
        };
        if let Some(code) = refusal {
            refused.push(json!({"name": entry.name, "error": code}));
        }
    }
    Ok((accepted, refused))
}

/// The operator's `extensions` setting (validated by `settings`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Overrides {
    pub levels: BTreeMap<String, Level>,
    pub disabled: Vec<String>,
}

impl Overrides {
    pub fn from_setting(value: &Value) -> Overrides {
        let levels = value["levels"]
            .as_object()
            .map(|levels| {
                levels
                    .iter()
                    .filter_map(|(name, level)| {
                        Some((name.clone(), Level::parse(level.as_str()?)?))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let disabled = value["disabled"]
            .as_array()
            .map(|names| {
                names
                    .iter()
                    .filter_map(|name| name.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        Overrides { levels, disabled }
    }

    pub fn level(&self, spec: &ExtensionSpec) -> Level {
        self.levels.get(&spec.name).copied().unwrap_or(spec.level)
    }

    pub fn disabled(&self, name: &str) -> bool {
        self.disabled.iter().any(|disabled| disabled == name)
    }
}

/// Every node's current registration.
#[derive(Debug, Default)]
pub struct Registry {
    nodes: BTreeMap<String, (Vec<ExtensionSpec>, i64)>,
}

impl Registry {
    pub fn replace(&mut self, node: &str, commands: Vec<ExtensionSpec>, now: i64) {
        if commands.is_empty() {
            self.nodes.remove(node);
        } else {
            self.nodes.insert(node.to_string(), (commands, now));
        }
    }

    pub fn find(&self, node: &str, name: &str) -> Option<&ExtensionSpec> {
        self.nodes
            .get(node)?
            .0
            .iter()
            .find(|spec| spec.name == name)
    }

    /// L5-19: one node's registration (empty when it has none).
    pub fn of_node(&self, node: &str) -> &[ExtensionSpec] {
        self.nodes
            .get(node)
            .map(|(commands, _)| commands.as_slice())
            .unwrap_or_default()
    }

    pub fn to_json(&self, overrides: &Overrides) -> Vec<Value> {
        self.nodes
            .iter()
            .flat_map(|(node, (commands, at))| {
                commands.iter().map(move |spec| {
                    json!({
                        "node": node,
                        "name": spec.name,
                        "plugin": spec.plugin,
                        "level": spec.level.name(),
                        "effectiveLevel": overrides.level(spec).name(),
                        "disabled": overrides.disabled(&spec.name),
                        "usage": spec.usage,
                        "summary": spec.summary,
                        "registeredUnixMs": at,
                    })
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, level: &str) -> EntryBody {
        EntryBody {
            name: name.into(),
            level: level.into(),
            usage: "!sample hello [name]".into(),
            summary: "Say hello.".into(),
        }
    }

    #[test]
    fn registrations_are_validated_entry_by_entry() {
        let (accepted, refused) = validate(RegistrationBody {
            schema: REGISTRATION_SCHEMA.into(),
            commands: vec![
                entry("ext.sample.hello", "player"),
                entry("ext.sample.hello", "admin"),
                entry("ext.sample.boss", "owner"),
                entry("ext.grids.list", "player"),
                entry("ext.backup.x", "player"),
                entry("sample.hello", "player"),
                entry("ext.Sample.hello", "player"),
                entry("ext.sample.events", "moderator"),
            ],
        })
        .unwrap();
        let names: Vec<_> = accepted.iter().map(|spec| spec.name.as_str()).collect();
        assert_eq!(names, ["ext.sample.hello", "ext.sample.events"]);
        assert_eq!(accepted[0].plugin, "sample");
        let codes: Vec<_> = refused
            .iter()
            .map(|r| r["error"].as_str().unwrap())
            .collect();
        assert_eq!(
            codes,
            [
                "duplicate-name",
                "invalid-level",
                "invalid-name",
                "invalid-name",
                "invalid-name",
                "invalid-name"
            ]
        );
        assert_eq!(
            validate(RegistrationBody {
                schema: "x".into(),
                commands: vec![]
            })
            .unwrap_err(),
            "schema"
        );
        assert_eq!(
            validate(RegistrationBody {
                schema: REGISTRATION_SCHEMA.into(),
                commands: (0..=MAX_PER_NODE)
                    .map(|i| entry(&format!("ext.p.c{i}"), "player"))
                    .collect(),
            })
            .unwrap_err(),
            "too-many-commands"
        );
    }

    #[test]
    fn a_node_sees_only_its_own_registration_and_overrides_apply() {
        let (commands, _) = validate(RegistrationBody {
            schema: REGISTRATION_SCHEMA.into(),
            commands: vec![entry("ext.sample.hello", "player")],
        })
        .unwrap();
        let mut registry = Registry::default();
        registry.replace("alpha", commands, 1);
        assert!(registry.find("alpha", "ext.sample.hello").is_some());
        assert!(registry.find("beta", "ext.sample.hello").is_none());
        let overrides = Overrides::from_setting(&json!({
            "levels": {"ext.sample.hello": "admin"},
            "disabled": ["ext.sample.other"]
        }));
        let spec = registry.find("alpha", "ext.sample.hello").unwrap();
        assert_eq!(overrides.level(spec), Level::Admin);
        assert!(overrides.disabled("ext.sample.other"));
        assert_eq!(registry.to_json(&overrides)[0]["effectiveLevel"], "admin");
        registry.replace("alpha", Vec::new(), 2);
        assert!(registry.find("alpha", "ext.sample.hello").is_none());
    }
}
