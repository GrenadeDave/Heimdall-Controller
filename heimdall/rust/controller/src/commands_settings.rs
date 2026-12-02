//! L5 slice B: operator settings the plugin reads (`GET /v1/commands/settings`).
//! Each is stored as validated JSON in `command_settings` (schema v7) under
//! its key: `votes`, `auto`, `join`, (slice C) `extensions`, the
//! operator's overrides for SDK extension commands, and (slice D) `chat`, the
//! chat bus switch and the prefix for other servers' messages. Unknown fields
//! are refused.

use super::{Level, SCHEDULABLE, extension_name, valid_rank_name};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const KEYS: [&str; 8] = [
    "votes",
    "auto",
    "join",
    "extensions",
    "chat",
    "respawn",
    "pve",
    "staff",
];
/// Slice H: operator revokes of shared spawn points waiting for their node.
/// Internal: not a `KEYS` setting, never served to the plugin.
pub const RESPAWN_REVOKES_KEY: &str = "respawn-revokes";
/// Longest `chat.prefix`.
pub const MAX_CHAT_PREFIX_CHARS: usize = 32;
/// Most names the `extensions` setting may list (levels plus disabled).
pub const MAX_EXTENSION_OVERRIDES: usize = 256;
pub const MAX_AUTO_ENTRIES: usize = 32;
pub const MIN_AUTO_INTERVAL_SECONDS: u64 = 10;
pub const MAX_AUTO_INTERVAL_SECONDS: u64 = 7 * 24 * 3600;

/// `!vote restart|day`: thresholds are of the **online** players.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase", default)]
pub struct Votes {
    pub enabled: bool,
    /// Yes votes needed, as a percentage of online players (rounded up).
    pub threshold_percent: u32,
    /// And at least this many yes votes.
    pub minimum_voters: u32,
    pub duration_seconds: u32,
    /// After a vote ends (either way), no new vote of the same kind.
    pub cooldown_seconds: u32,
    /// `vote.day` sets the sun to this time (`SunRotationSetTime`, minutes into
    /// the world's day cycle; 0 is the world's initial sun position).
    pub day_time: f32,
    /// `request`: record a restart request for the host (L4) to act on.
    /// `exit`: save durably, then exit the process (the host restarts it).
    pub restart_mode: String,
}

impl Default for Votes {
    fn default() -> Self {
        Votes {
            enabled: true,
            threshold_percent: 60,
            minimum_voters: 2,
            duration_seconds: 60,
            cooldown_seconds: 600,
            day_time: 0.0,
            restart_mode: "request".into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct AutoEntry {
    pub id: String,
    /// `say` or `save`, run as the reserved `scheduler` subject (audited).
    pub command: String,
    #[serde(default)]
    pub text: Option<String>,
    pub every_seconds: u64,
    #[serde(default)]
    pub offset_seconds: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase", default)]
pub struct AutoCommands {
    pub enabled: bool,
    pub entries: Vec<AutoEntry>,
}

/// MOTD on join: sent privately once the player has a character, or after
/// `wait_seconds`. L5-18: `welcome` is when the player panel opens its
/// Welcome page (the MOTD and the rules): `first` (a player's first join on
/// the cluster, the default), `every` (each join) or `off`. While it is not
/// `off`, the Commands plugin keeps Keen's own message of the day blank.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase", default)]
pub struct Join {
    pub motd: bool,
    pub wait_seconds: u32,
    pub welcome: String,
}

/// L5-18: the values of `join.welcome`.
pub const WELCOME_MODES: [&str; 3] = ["first", "every", "off"];

impl Default for Join {
    fn default() -> Self {
        Join {
            motd: true,
            wait_seconds: 90,
            welcome: "first".into(),
        }
    }
}

/// Slice D: the chat bus (`heimdall/COMMANDS.md` section 12). Off until the
/// operator turns it on. `prefix` goes before a remote author's name;
/// `{node}` is replaced with the origin node.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase", default)]
pub struct Chat {
    pub bus: bool,
    pub prefix: String,
}

impl Default for Chat {
    fn default() -> Self {
        Chat {
            bus: false,
            prefix: "[{node}]".into(),
        }
    }
}

/// Slice H: shared faction respawn (`heimdall/COMMANDS.md` section 15). Off
/// until the operator turns it on.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase", default)]
pub struct Respawn {
    pub enabled: bool,
    /// Most factions one spawn point may name (extra tags are ignored).
    pub max_factions: u32,
    /// Also let factions at peace-and-friendly with the owner's faction spawn.
    pub include_allies: bool,
    /// After a shared respawn, the same player waits this long before using
    /// the same spawn point again.
    pub cooldown_seconds: u32,
    /// The spawn point's grid needs at least this many blocks.
    pub min_blocks: u32,
    /// Leaders and founders of the owner's faction may grant too.
    pub leaders_may_grant: bool,
}

impl Default for Respawn {
    fn default() -> Self {
        Respawn {
            enabled: false,
            max_factions: 3,
            include_allies: false,
            cooldown_seconds: 120,
            min_blocks: 1,
            leaders_may_grant: false,
        }
    }
}

/// L5-19 (COMMANDS.md §24.3): the panel's staff tools. `give_items` is the
/// owner's list for `give`'s item picker, as `Type/Subtype` ids; the node
/// drops ids its world doesn't define.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase", default)]
pub struct Staff {
    pub give_items: Vec<String>,
}

/// Most ids `staff.giveItems` may hold.
pub const MAX_GIVE_ITEMS: usize = 64;
/// Longest `Type/Subtype` id.
pub const MAX_ITEM_ID_CHARS: usize = 96;

/// The built-in list: common components, ingots and ores.
pub const DEFAULT_GIVE_ITEMS: [&str; 30] = [
    "Component/SteelPlate",
    "Component/InteriorPlate",
    "Component/Construction",
    "Component/MetalGrid",
    "Component/SmallTube",
    "Component/LargeTube",
    "Component/Motor",
    "Component/Computer",
    "Component/Display",
    "Component/BulletproofGlass",
    "Component/Girder",
    "Component/PowerCell",
    "Component/SolarCell",
    "Component/RadioCommunication",
    "Component/Detector",
    "Component/Thrust",
    "Component/Reactor",
    "Component/Superconductor",
    "Ingot/Iron",
    "Ingot/Nickel",
    "Ingot/Silicon",
    "Ingot/Cobalt",
    "Ingot/Magnesium",
    "Ingot/Silver",
    "Ingot/Gold",
    "Ingot/Platinum",
    "Ingot/Uranium",
    "Ore/Iron",
    "Ore/Ice",
    "Ore/Stone",
];

impl Default for Staff {
    fn default() -> Self {
        Staff {
            give_items: DEFAULT_GIVE_ITEMS.iter().map(|id| id.to_string()).collect(),
        }
    }
}

/// `Type/Subtype`: two non-empty words of `[A-Za-z0-9_.-]`, the type starting
/// with a letter. Chat splits `!give` on spaces, so no spaces.
pub fn valid_item_id(value: &str) -> bool {
    let word = |part: &str| {
        !part.is_empty()
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
    };
    value.len() <= MAX_ITEM_ID_CHARS
        && value.split_once('/').is_some_and(|(kind, subtype)| {
            word(kind) && word(subtype) && kind.as_bytes()[0].is_ascii_alphabetic()
        })
}

/// Validate one setting's JSON and return its canonical form.
pub fn validate(key: &str, value: &Value) -> Result<Value, &'static str> {
    match key {
        "votes" => {
            let votes: Votes =
                serde_json::from_value(value.clone()).map_err(|_| "invalid-settings")?;
            if !(1..=100).contains(&votes.threshold_percent)
                || !(1..=1000).contains(&votes.minimum_voters)
                || !(15..=600).contains(&votes.duration_seconds)
                || votes.cooldown_seconds > 86_400
                || !votes.day_time.is_finite()
                || !(0.0..=100_000.0).contains(&votes.day_time)
                || !matches!(votes.restart_mode.as_str(), "request" | "exit")
            {
                return Err("invalid-settings");
            }
            serde_json::to_value(votes).map_err(|_| "invalid-settings")
        }
        "auto" => {
            let auto: AutoCommands =
                serde_json::from_value(value.clone()).map_err(|_| "invalid-settings")?;
            if auto.entries.len() > MAX_AUTO_ENTRIES {
                return Err("invalid-settings");
            }
            let mut seen = std::collections::BTreeSet::new();
            for entry in &auto.entries {
                let text_ok = match entry.command.as_str() {
                    "say" => entry
                        .text
                        .as_ref()
                        .is_some_and(|t| !t.trim().is_empty() && t.chars().count() <= 256),
                    _ => entry.text.is_none(),
                };
                if !valid_rank_name(&entry.id)
                    || !seen.insert(entry.id.clone())
                    || !SCHEDULABLE.contains(&entry.command.as_str())
                    || !text_ok
                    || !(MIN_AUTO_INTERVAL_SECONDS..=MAX_AUTO_INTERVAL_SECONDS)
                        .contains(&entry.every_seconds)
                    || entry.offset_seconds >= entry.every_seconds
                {
                    return Err("invalid-settings");
                }
            }
            serde_json::to_value(auto).map_err(|_| "invalid-settings")
        }
        "join" => {
            let join: Join =
                serde_json::from_value(value.clone()).map_err(|_| "invalid-settings")?;
            if join.wait_seconds > 600 || !WELCOME_MODES.contains(&join.welcome.as_str()) {
                return Err("invalid-settings");
            }
            serde_json::to_value(join).map_err(|_| "invalid-settings")
        }
        "extensions" => {
            let overrides: Extensions =
                serde_json::from_value(value.clone()).map_err(|_| "invalid-settings")?;
            if overrides.levels.len() + overrides.disabled.len() + overrides.cooldown_seconds.len()
                > MAX_EXTENSION_OVERRIDES
                || overrides.cooldown_seconds.iter().any(|(name, seconds)| {
                    extension_name(name).is_none() || *seconds > MAX_EXTENSION_COOLDOWN_SECONDS
                })
                || overrides.levels.iter().any(|(name, level)| {
                    extension_name(name).is_none() || Level::parse(level).is_none()
                })
                || overrides
                    .disabled
                    .iter()
                    .any(|name| extension_name(name).is_none())
            {
                return Err("invalid-settings");
            }
            let mut overrides = overrides;
            overrides.disabled.sort();
            overrides.disabled.dedup();
            serde_json::to_value(overrides).map_err(|_| "invalid-settings")
        }
        "chat" => {
            let chat: Chat =
                serde_json::from_value(value.clone()).map_err(|_| "invalid-settings")?;
            if chat.prefix.chars().count() > MAX_CHAT_PREFIX_CHARS
                || chat.prefix.chars().any(char::is_control)
            {
                return Err("invalid-settings");
            }
            serde_json::to_value(chat).map_err(|_| "invalid-settings")
        }
        "respawn" => {
            let respawn: Respawn =
                serde_json::from_value(value.clone()).map_err(|_| "invalid-settings")?;
            if !(1..=16).contains(&respawn.max_factions)
                || respawn.cooldown_seconds > 86_400
                || !(1..=100_000).contains(&respawn.min_blocks)
            {
                return Err("invalid-settings");
            }
            serde_json::to_value(respawn).map_err(|_| "invalid-settings")
        }
        // L5-10: PvE protection (commands_pve.rs).
        "pve" => super::pve::validate(value),
        "staff" => {
            let mut staff: Staff =
                serde_json::from_value(value.clone()).map_err(|_| "invalid-settings")?;
            if staff.give_items.len() > MAX_GIVE_ITEMS
                || !staff.give_items.iter().all(|id| valid_item_id(id))
            {
                return Err("invalid-settings");
            }
            // Duplicates go; the owner's order stays.
            let mut seen = std::collections::BTreeSet::new();
            staff.give_items.retain(|id| seen.insert(id.clone()));
            serde_json::to_value(staff).map_err(|_| "invalid-settings")
        }
        _ => Err("unknown-setting"),
    }
}

/// Operator overrides for SDK extension commands (`commands::ext`): a
/// level per command name (`owner` makes it owner-only), and names that are
/// disabled outright.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase", default)]
pub struct Extensions {
    pub levels: std::collections::BTreeMap<String, String>,
    pub disabled: Vec<String>,
    /// L7: per-command cooldown in seconds (0..=3600), replacing the cooldown
    /// the plugin registered. The node's Commands plugin applies it, for chat
    /// and the player panel alike. Absent means the registered default.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub cooldown_seconds: std::collections::BTreeMap<String, u32>,
}

/// Longest cooldown the `extensions` setting may give a command.
pub const MAX_EXTENSION_COOLDOWN_SECONDS: u32 = 3600;

/// The default for a key that was never set.
pub fn default_value(key: &str) -> Value {
    match key {
        "votes" => serde_json::to_value(Votes::default()),
        "auto" => serde_json::to_value(AutoCommands::default()),
        "extensions" => serde_json::to_value(Extensions::default()),
        "chat" => serde_json::to_value(Chat::default()),
        "respawn" => serde_json::to_value(Respawn::default()),
        "pve" => serde_json::to_value(super::pve::Pve::default()),
        "staff" => serde_json::to_value(Staff::default()),
        RESPAWN_REVOKES_KEY => Ok(Value::Array(Vec::new())),
        _ => serde_json::to_value(Join::default()),
    }
    .unwrap_or(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn defaults_are_valid_and_canonical() {
        for key in KEYS {
            let value = default_value(key);
            assert_eq!(validate(key, &value), Ok(value.clone()), "{key}");
        }
        // Missing fields take the default.
        assert_eq!(
            validate("votes", &json!({"thresholdPercent": 75})).unwrap()["minimumVoters"],
            2
        );
    }

    #[test]
    fn extension_cooldown_override_bounds() {
        let ok = validate(
            "extensions",
            &json!({"cooldownSeconds": {"ext.panel.profile": 300, "ext.panel.ping": 0, "ext.sample.hello": 3600}}),
        )
        .unwrap();
        assert_eq!(ok["cooldownSeconds"]["ext.panel.profile"], 300);
        assert_eq!(ok["cooldownSeconds"]["ext.panel.ping"], 0);
        for bad in [
            json!({"cooldownSeconds": {"ext.panel.profile": 3601}}),
            json!({"cooldownSeconds": {"ext.panel.profile": -1}}),
            json!({"cooldownSeconds": {"ext.panel.profile": 1.5}}),
            json!({"cooldownSeconds": {"ext.panel.profile": "60"}}),
            json!({"cooldownSeconds": {"grids.list": 60}}),
            json!({"cooldownSeconds": {"panel.profile": 60}}),
            json!({"cooldownSeconds": ["ext.panel.profile"]}),
        ] {
            assert_eq!(
                validate("extensions", &bad),
                Err("invalid-settings"),
                "{bad}"
            );
        }
        // An empty map is the default and is not written back.
        let plain = validate("extensions", &json!({"cooldownSeconds": {}})).unwrap();
        assert!(plain.get("cooldownSeconds").is_none());
        assert_eq!(plain, default_value("extensions"));
    }

    #[test]
    fn staff_give_items_are_checked_and_deduplicated() {
        let ok = validate(
            "staff",
            &json!({"giveItems": ["Ore/Ice", "Component/SteelPlate", "Ore/Ice", "Ammo.Mod/My_Round-2"]}),
        )
        .unwrap();
        assert_eq!(
            ok["giveItems"],
            json!(["Ore/Ice", "Component/SteelPlate", "Ammo.Mod/My_Round-2"])
        );
        assert_eq!(
            validate("staff", &json!({})).unwrap(),
            default_value("staff")
        );
        assert_eq!(
            validate("staff", &json!({"giveItems": []})).unwrap()["giveItems"],
            json!([])
        );
        let many: Vec<String> = (0..=MAX_GIVE_ITEMS).map(|i| format!("Ore/X{i}")).collect();
        for bad in [
            json!({"giveItems": many}),
            json!({"giveItems": ["SteelPlate"]}),
            json!({"giveItems": ["Component/"]}),
            json!({"giveItems": ["/SteelPlate"]}),
            json!({"giveItems": ["Component/Steel Plate"]}),
            json!({"giveItems": ["Component/Steel\"Plate"]}),
            json!({"giveItems": ["Component/A/B"]}),
            json!({"giveItems": ["1Component/A"]}),
            json!({"giveItems": [format!("Component/{}", "x".repeat(MAX_ITEM_ID_CHARS))]}),
            json!({"giveItems": [7]}),
            json!({"extra": true}),
        ] {
            assert_eq!(validate("staff", &bad), Err("invalid-settings"), "{bad}");
        }
    }

    #[test]
    fn invalid_settings_are_refused() {
        let bad = [
            ("votes", json!({"thresholdPercent": 0})),
            ("votes", json!({"thresholdPercent": 101})),
            ("votes", json!({"durationSeconds": 5})),
            ("votes", json!({"restartMode": "reboot"})),
            ("votes", json!({"extra": 1})),
            (
                "auto",
                json!({"entries": [{"id": "a", "command": "ban", "everySeconds": 60}]}),
            ),
            (
                "auto",
                json!({"entries": [{"id": "a", "command": "say", "everySeconds": 60}]}),
            ),
            (
                "auto",
                json!({"entries": [{"id": "a", "command": "save", "text": "x", "everySeconds": 60}]}),
            ),
            (
                "auto",
                json!({"entries": [{"id": "a", "command": "save", "everySeconds": 5}]}),
            ),
            (
                "auto",
                json!({"entries": [{"id": "a", "command": "save", "everySeconds": 60, "offsetSeconds": 60}]}),
            ),
            (
                "auto",
                json!({"entries": [
                {"id": "a", "command": "save", "everySeconds": 60},
                {"id": "a", "command": "save", "everySeconds": 90}]}),
            ),
            (
                "auto",
                json!({"entries": [{"id": "Bad Id", "command": "save", "everySeconds": 60}]}),
            ),
            ("join", json!({"waitSeconds": 601})),
            ("join", json!({"welcome": "sometimes"})),
            ("join", json!({"welcome": true})),
            (
                "extensions",
                json!({"levels": {"ext.sample.hello": "boss"}}),
            ),
            ("extensions", json!({"levels": {"ext.grids.list": "admin"}})),
            ("extensions", json!({"disabled": ["sample.hello"]})),
            ("extensions", json!({"extra": []})),
            (
                "chat",
                json!({"prefix": "a very long prefix that is over 32 chars"}),
            ),
            ("chat", json!({"prefix": "line\nbreak"})),
            ("chat", json!({"bus": "yes"})),
            ("chat", json!({"extra": true})),
            ("respawn", json!({"maxFactions": 0})),
            ("respawn", json!({"maxFactions": 17})),
            ("respawn", json!({"cooldownSeconds": 86_401})),
            ("respawn", json!({"minBlocks": 0})),
            ("respawn", json!({"enabled": "yes"})),
            ("motd", json!({})),
        ];
        for (key, value) in bad {
            assert!(validate(key, &value).is_err(), "{key} {value}");
        }
        assert!(
            validate(
                "auto",
                &json!({"enabled": true, "entries": [
                    {"id": "notice", "command": "say", "text": "Restart at 04:00 UTC", "everySeconds": 900},
                    {"id": "hourly-save", "command": "save", "everySeconds": 3600, "offsetSeconds": 120}]})
            )
            .is_ok()
        );
    }
}
