//! L5 admin commands: the rank model, the command catalogue and the authority
//! decision. See `heimdall/COMMANDS.md`.
//!
//! The plugin (`Heimdall.Native.Commands`) parses chat and asks the Controller
//! before it runs anything. Everything here is pure: the store
//! ([`store`], schema v7) persists ranks, bans, settings and the audit log,
//! and [`http`] exposes the routes.

#[path = "commands_ext.rs"]
pub mod ext;
#[path = "commands_http.rs"]
pub mod http;
#[path = "commands_kits.rs"]
pub mod kits;
#[path = "commands_pve.rs"]
pub mod pve;
#[path = "commands_respawn.rs"]
pub mod respawn;
#[path = "commands_settings.rs"]
pub mod settings;
#[path = "commands_store.rs"]
pub mod store;
#[path = "commands_welcome.rs"]
pub mod welcome;

pub use http::routes;

use serde::Serialize;
use std::collections::BTreeSet;

/// The four built-in rank levels, lowest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Player,
    Moderator,
    Admin,
    Owner,
}

impl Level {
    pub const ALL: [Level; 4] = [Level::Player, Level::Moderator, Level::Admin, Level::Owner];

    pub fn name(self) -> &'static str {
        match self {
            Level::Player => "player",
            Level::Moderator => "moderator",
            Level::Admin => "admin",
            Level::Owner => "owner",
        }
    }

    pub fn parse(value: &str) -> Option<Level> {
        Level::ALL.into_iter().find(|level| level.name() == value)
    }

    pub fn above(self) -> Option<Level> {
        match self {
            Level::Player => Some(Level::Moderator),
            Level::Moderator => Some(Level::Admin),
            Level::Admin => Some(Level::Owner),
            Level::Owner => None,
        }
    }

    pub fn below(self) -> Option<Level> {
        match self {
            Level::Player => None,
            Level::Moderator => Some(Level::Player),
            Level::Admin => Some(Level::Moderator),
            Level::Owner => Some(Level::Admin),
        }
    }
}

/// One command the plugin implements. `level` is the default minimum rank;
/// a custom rank may grant or deny it explicitly. Built-in commands borrow
/// `'static` text; SDK extension commands ([`ext`]) borrow their registration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CommandSpec<'a> {
    pub name: &'a str,
    pub level: Level,
    /// The command acts on another player: a target of equal or higher rank
    /// is protected unless the actor is an owner.
    pub targets_player: bool,
    /// Not reachable from chat: only the reserved `scheduler` / `vote`
    /// subjects may run it (see [`decide`]).
    pub internal: bool,
    pub usage: &'a str,
    pub summary: &'a str,
}

const fn command(
    name: &'static str,
    level: Level,
    targets_player: bool,
    usage: &'static str,
    summary: &'static str,
) -> CommandSpec<'static> {
    CommandSpec {
        name,
        level,
        targets_player,
        internal: false,
        usage,
        summary,
    }
}

const fn internal(name: &'static str, summary: &'static str) -> CommandSpec<'static> {
    CommandSpec {
        name,
        level: Level::Owner,
        targets_player: false,
        internal: true,
        usage: "",
        summary,
    }
}

/// The command set. Wire names are the chat words joined by `.`.
pub const CATALOG: [CommandSpec<'static>; 24] = [
    command(
        "help",
        Level::Player,
        false,
        "!help [command]",
        "List the commands your rank may use, or one command's usage.",
    ),
    command(
        "motd",
        Level::Player,
        false,
        "!motd",
        "Show the message of the day.",
    ),
    command(
        "players",
        Level::Player,
        false,
        "!players",
        "List online players.",
    ),
    command(
        "kick",
        Level::Moderator,
        true,
        "!kick <player> [reason]",
        "Disconnect a player.",
    ),
    command(
        "ban",
        Level::Admin,
        true,
        "!ban <player|steamId> [reason]",
        "Ban a player (persisted in the Controller) and disconnect them.",
    ),
    command(
        "unban",
        Level::Admin,
        false,
        "!unban <steamId>",
        "Lift a ban.",
    ),
    command(
        "tp",
        Level::Moderator,
        true,
        "!tp <player> | !tp <player> here | !tp <x> <y> <z>",
        "Teleport yourself to a player, a player to you, or yourself to coordinates.",
    ),
    command(
        "grids.list",
        Level::Moderator,
        false,
        "!grids list [player]",
        "List grids, optionally those owned by one player.",
    ),
    command(
        "grids.stop",
        Level::Moderator,
        false,
        "!grids stop <entityId|name>",
        "Stop a grid and everything physically connected to it.",
    ),
    command(
        "grids.delete",
        Level::Admin,
        false,
        "!grids delete <entityId|name>",
        "Archive a grid group (verified), then delete it and confirm on disk.",
    ),
    command(
        "say",
        Level::Moderator,
        false,
        "!say <text>",
        "Broadcast a server message.",
    ),
    command(
        "save",
        Level::Admin,
        false,
        "!save",
        "Save the world and confirm it reached disk.",
    ),
    command(
        "give",
        Level::Admin,
        false,
        "!give <player> <Type/Subtype> [amount]",
        "Put items in a player's inventory.",
    ),
    command(
        "promote",
        Level::Moderator,
        true,
        "!promote <player|steamId> [rank]",
        "Raise a player's rank (never to or above your own).",
    ),
    command(
        "demote",
        Level::Moderator,
        true,
        "!demote <player|steamId> [rank]",
        "Lower a player's rank.",
    ),
    command(
        "vote",
        Level::Player,
        false,
        "!vote restart | !vote day | !vote yes | !vote no",
        "Start or answer a vote.",
    ),
    command(
        "backup.list",
        Level::Player,
        false,
        "!backup list [player|steamId]",
        "List grid backups: your own, or (moderator+) another player's. Enforced by Heimdall.Native.Backup.",
    ),
    command(
        "backup.restore",
        Level::Player,
        false,
        "!backup restore <archiveId> [here]",
        "Restore a grid backup: your own near you, or (admin+) any. Enforced by Heimdall.Native.Backup.",
    ),
    command(
        "mute",
        Level::Moderator,
        true,
        "!mute <player|steamId> [minutes] [reason]",
        "Stop a player's global chat on every server (persisted in the Controller).",
    ),
    command(
        "unmute",
        Level::Moderator,
        false,
        "!unmute <player|steamId>",
        "Lift a chat mute.",
    ),
    command(
        "kits.list",
        Level::Player,
        false,
        "!kits list",
        "List the kits you can claim now (the player panel shows them all).",
    ),
    command(
        "kits.claim",
        Level::Player,
        false,
        "!kits claim <kitId> [revision]",
        "Claim a kit: its price is taken from your credits and its items go to your inventory.",
    ),
    internal("vote.day", "A passed vote: set the time of day."),
    internal(
        "vote.restart",
        "A passed vote: save, then request a restart.",
    ),
];

pub fn spec(name: &str) -> Option<&'static CommandSpec<'static>> {
    CATALOG.iter().find(|spec| spec.name == name)
}

/// SDK extension commands are named `ext.<plugin>.<command>`.
pub const EXTENSION_PREFIX: &str = "ext.";

/// `[a-z][a-z0-9-]{0,23}`.
pub fn valid_extension_word(value: &str) -> bool {
    (1..=24).contains(&value.len())
        && value.as_bytes()[0].is_ascii_lowercase()
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// A plugin ID may not shadow a built-in chat word (`!grids`, `!backup`, ...).
pub fn reserved_plugin_id(plugin: &str) -> bool {
    matches!(plugin, "ext" | "heimdall" | "sdk" | "all")
        || CATALOG
            .iter()
            .any(|spec| spec.name.split('.').next() == Some(plugin))
}

/// `ext.<plugin>.<command>` with valid words and an unreserved plugin ID:
/// returns `(plugin, command)`.
pub fn extension_name(name: &str) -> Option<(&str, &str)> {
    let rest = name.strip_prefix(EXTENSION_PREFIX)?;
    let (plugin, command) = rest.split_once('.')?;
    (valid_extension_word(plugin) && valid_extension_word(command) && !reserved_plugin_id(plugin))
        .then_some((plugin, command))
}

/// A built-in or custom rank.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rank {
    pub name: String,
    pub base: Level,
    pub grants: BTreeSet<String>,
    pub denies: BTreeSet<String>,
}

impl Rank {
    pub fn builtin(level: Level) -> Rank {
        Rank {
            name: level.name().to_string(),
            base: level,
            grants: BTreeSet::new(),
            denies: BTreeSet::new(),
        }
    }

    pub fn is_builtin(&self) -> bool {
        Level::parse(&self.name).is_some()
    }

    /// Deny beats grant, grant beats level. An owner may run every chat command.
    pub fn permits(&self, command: &CommandSpec<'_>) -> Result<&'static str, &'static str> {
        if command.internal {
            return Err("internal-command");
        }
        if self.base == Level::Owner {
            return Ok("owner");
        }
        if self.denies.contains(command.name) {
            return Err("denied-by-rank");
        }
        if self.grants.contains(command.name) {
            return Ok("granted");
        }
        if self.base >= command.level {
            Ok("rank-level")
        } else {
            Err("rank-too-low")
        }
    }

    /// The chat commands this rank may run, in catalogue order.
    pub fn allowed_commands(&self) -> Vec<&'static str> {
        CATALOG
            .iter()
            .filter(|spec| self.permits(spec).is_ok())
            .map(|spec| spec.name)
            .collect()
    }
}

/// Why a custom rank definition was refused.
#[derive(Debug, PartialEq, Eq)]
pub enum RankRefusal {
    Name,
    Builtin,
    Base,
    UnknownCommand,
    GrantAndDeny,
}

impl RankRefusal {
    pub fn code(&self) -> &'static str {
        match self {
            RankRefusal::Name => "invalid-rank-name",
            RankRefusal::Builtin => "builtin-rank",
            RankRefusal::Base => "invalid-rank-base",
            RankRefusal::UnknownCommand => "unknown-command",
            RankRefusal::GrantAndDeny => "grant-and-deny",
        }
    }
}

/// Build a custom rank. The base is player, moderator or admin: only the
/// operator credential holds owner, through an assignment to `owner`.
pub fn custom_rank(
    name: &str,
    base: &str,
    grants: &[String],
    denies: &[String],
) -> Result<Rank, RankRefusal> {
    if !valid_rank_name(name) {
        return Err(RankRefusal::Name);
    }
    if Level::parse(name).is_some() {
        return Err(RankRefusal::Builtin);
    }
    let base = match Level::parse(base) {
        Some(Level::Owner) | None => return Err(RankRefusal::Base),
        Some(level) => level,
    };
    let grants: BTreeSet<String> = grants.iter().cloned().collect();
    let denies: BTreeSet<String> = denies.iter().cloned().collect();
    let cap = CATALOG.len() + ext::MAX_PER_NODE;
    if grants.len() > cap || denies.len() > cap {
        return Err(RankRefusal::UnknownCommand);
    }
    // Extension names are checked by shape only: the plugin that registers
    // them may not be loaded yet.
    if grants
        .iter()
        .chain(denies.iter())
        .any(|c| spec(c).is_none_or(|spec| spec.internal) && extension_name(c).is_none())
    {
        return Err(RankRefusal::UnknownCommand);
    }
    if grants.intersection(&denies).next().is_some() {
        return Err(RankRefusal::GrantAndDeny);
    }
    Ok(Rank {
        name: name.to_string(),
        base,
        grants,
        denies,
    })
}

/// `[a-z0-9_-]{1,32}`.
pub fn valid_rank_name(value: &str) -> bool {
    (1..=32).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// Keen's Remote API chat, which has no player.
pub const CONSOLE: &str = "console";
/// Operator-defined auto-commands (`settings::AutoCommands`).
pub const SCHEDULER: &str = "scheduler";
/// The action of a vote that passed.
pub const VOTE: &str = "vote";

/// The scheduler may only run these (operator-defined schedules).
pub const SCHEDULABLE: [&str; 2] = ["say", "save"];

pub fn is_reserved(subject: &str) -> bool {
    matches!(subject, CONSOLE | SCHEDULER | VOTE)
}

/// A reserved subject, or a Steam ID: a nonzero decimal `u64` without leading
/// zeros.
pub fn valid_subject(value: &str) -> bool {
    if is_reserved(value) {
        return true;
    }
    !value.is_empty()
        && value.len() <= 20
        && !value.starts_with('0')
        && value.bytes().all(|b| b.is_ascii_digit())
        && value.parse::<u64>().is_ok_and(|id| id != 0)
}

/// A subject a rank can be assigned to or a ban applied to: a Steam ID or the
/// console. The scheduler and vote subjects have fixed, built-in powers.
pub fn assignable_subject(value: &str) -> bool {
    valid_subject(value) && value != SCHEDULER && value != VOTE
}

/// 32 lowercase hex digits, not all zero.
pub fn valid_request_id(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        && value.bytes().any(|b| b != b'0')
}

/// The authority decision for one command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Verdict {
    pub allowed: bool,
    pub reason: &'static str,
}

fn verdict(allowed: bool, reason: &'static str) -> Verdict {
    Verdict { allowed, reason }
}

/// `actor_subject` decides the reserved subjects; every other subject is
/// decided by its rank.
pub fn decide(
    actor_subject: &str,
    actor: &Rank,
    actor_banned: bool,
    command: &CommandSpec<'_>,
    target: Option<&Rank>,
) -> Verdict {
    match actor_subject {
        SCHEDULER => {
            return if SCHEDULABLE.contains(&command.name) {
                verdict(true, "operator-schedule")
            } else {
                verdict(false, "not-schedulable")
            };
        }
        VOTE => {
            return if command.internal && command.name.starts_with("vote.") {
                verdict(true, "vote-passed")
            } else {
                verdict(false, "not-a-vote-action")
            };
        }
        _ => {}
    }
    if actor_banned {
        return verdict(false, "actor-banned");
    }
    let permitted = match actor.permits(command) {
        Ok(reason) => reason,
        Err(reason) => return verdict(false, reason),
    };
    if command.targets_player
        && actor.base != Level::Owner
        && target.is_some_and(|target| outranks(target, actor, permitted, command))
    {
        return verdict(false, "target-outranks");
    }
    verdict(true, permitted)
}

/// L5-22: is `target` protected from `actor` running `command`?
///
/// - A built-in level protects as before: a target whose base is at or above the
///   actor's level for this command.
/// - The actor's level for a command they hold through a grant is one step above
///   their base, but never above the level the command needs. So a "helper" based on
///   player with `mute` acts as a moderator for `mute`: plain players yes, moderators
///   and up never.
/// - A target with the same base who may run the same command is a peer, and peers
///   are protected (helper to helper).
///
/// Owners are exempt (the caller checks).
fn outranks(target: &Rank, actor: &Rank, permitted: &str, command: &CommandSpec<'_>) -> bool {
    let level = if permitted == "granted" {
        let step = actor.base.above().unwrap_or(actor.base);
        actor.base.max(step.min(command.level))
    } else {
        actor.base
    };
    target.base >= level || (target.base >= actor.base && target.permits(command).is_ok())
}

/// The rank `!promote` / `!demote` would give the target. `requested` is the
/// rank named in chat (already looked up), or `None` for one built-in step.
/// Nobody reaches owner from chat, and a non-owner can only grant ranks
/// strictly below their own.
pub fn rank_change(
    promote: bool,
    actor: &Rank,
    target: &Rank,
    requested: Option<Rank>,
) -> Result<Rank, &'static str> {
    let new = match requested {
        Some(rank) => rank,
        None => {
            let step = if promote {
                target.base.above()
            } else {
                target.base.below()
            };
            match step {
                Some(level) => Rank::builtin(level),
                None if promote => return Err("already-highest"),
                None => return Err("already-lowest"),
            }
        }
    };
    may_give_rank(actor, &new)?;
    if new.name == target.name {
        return Err("no-change");
    }
    if promote && new.base < target.base {
        return Err("not-a-promotion");
    }
    if !promote && new.base > target.base {
        return Err("not-a-demotion");
    }
    Ok(new)
}

/// The caller's half of [`rank_change`]: may `actor` hand out `new` at all,
/// whoever the target is? Nobody reaches owner from chat, a non-owner only
/// gives ranks strictly below their own, and every grant of the new rank must
/// be a command the caller may run itself.
pub fn may_give_rank(actor: &Rank, new: &Rank) -> Result<(), &'static str> {
    if new.base == Level::Owner {
        return Err("owner-by-operator-only");
    }
    if actor.base != Level::Owner && new.base >= actor.base {
        return Err("rank-above-caller");
    }
    // L9-01: a custom rank's grants count too. A moderator may not hand out a
    // player-based rank that grants `give` or `ban`: every grant must be a
    // command the caller may run itself (an extension grant only when the
    // caller's own rank grants that same name).
    if actor.base != Level::Owner
        && new.grants.iter().any(|name| match spec(name) {
            Some(command) => actor.permits(command).is_err(),
            None => !actor.grants.contains(name) || actor.denies.contains(name),
        })
    {
        return Err("rank-above-caller");
    }
    Ok(())
}

/// L5-19 (COMMANDS.md §24): one command the actor may run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Capability {
    pub name: String,
    /// The effective level: the catalogue's, or the operator's override for `ext.*`.
    pub level: Level,
    pub targets_player: bool,
    /// [`decide`]'s reason: `rank-level`, `granted` or `owner`.
    pub reason: &'static str,
}

/// L5-19: what one actor may run, decided exactly as `/v1/commands/authorize` would.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Capabilities {
    pub commands: Vec<Capability>,
    /// At least one allowed command is moderator level or higher.
    pub staff: bool,
    /// The ranks `!promote` / `!demote` could set (caller rules only).
    pub ranks: Vec<String>,
}

/// Every command `decide` allows `actor` with no target: the catalogue in
/// order, then the node's extension commands (sorted by name; the bool is
/// "disabled by the operator", and those are left out). `ranks` lists the
/// built-in ranks below owner and the custom ranks, kept when
/// [`may_give_rank`] allows them and the actor may run `promote` or `demote`.
pub fn capabilities(
    actor_subject: &str,
    actor: &Rank,
    banned: bool,
    extensions: &[(CommandSpec<'_>, bool)],
    custom_ranks: &[Rank],
) -> Capabilities {
    let mut commands = Vec::new();
    let builtins = CATALOG
        .iter()
        .filter(|command| !command.internal)
        .map(|command| (*command, false));
    for (command, disabled) in builtins.chain(extensions.iter().copied()) {
        if disabled {
            continue;
        }
        let verdict = decide(actor_subject, actor, banned, &command, None);
        if verdict.allowed {
            commands.push(Capability {
                name: command.name.to_string(),
                level: command.level,
                targets_player: command.targets_player,
                reason: verdict.reason,
            });
        }
    }
    let staff = commands
        .iter()
        .any(|command| command.level >= Level::Moderator);
    let changes_ranks = commands
        .iter()
        .any(|command| command.name == "promote" || command.name == "demote");
    let ranks = if changes_ranks {
        [Level::Player, Level::Moderator, Level::Admin]
            .into_iter()
            .map(Rank::builtin)
            .chain(custom_ranks.iter().cloned())
            .filter(|rank| may_give_rank(actor, rank).is_ok())
            .map(|rank| rank.name)
            .collect()
    } else {
        Vec::new()
    };
    Capabilities {
        commands,
        staff,
        ranks,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(values: &[&str]) -> Vec<String> {
        values.iter().map(|v| v.to_string()).collect()
    }

    #[test]
    fn builtin_levels_follow_the_catalogue() {
        let player = Rank::builtin(Level::Player);
        assert_eq!(
            player.allowed_commands(),
            [
                "help",
                "motd",
                "players",
                "vote",
                "backup.list",
                "backup.restore",
                "kits.list",
                "kits.claim"
            ]
        );
        let moderator = Rank::builtin(Level::Moderator);
        assert!(moderator.permits(spec("kick").unwrap()).is_ok());
        assert_eq!(moderator.permits(spec("ban").unwrap()), Err("rank-too-low"));
        assert_eq!(
            moderator.permits(spec("save").unwrap()),
            Err("rank-too-low")
        );
        let admin = Rank::builtin(Level::Admin);
        let chat = CATALOG.iter().filter(|spec| !spec.internal).count();
        assert_eq!(admin.allowed_commands().len(), chat);
        assert_eq!(
            Rank::builtin(Level::Owner).permits(spec("ban").unwrap()),
            Ok("owner")
        );
        // Internal actions are never a rank's to run, not even an owner's.
        assert_eq!(
            Rank::builtin(Level::Owner).permits(spec("vote.restart").unwrap()),
            Err("internal-command")
        );
    }

    #[test]
    fn custom_rank_grants_and_denies_override_the_base() {
        let saver = custom_rank(
            "lab-console",
            "player",
            &names(&["save"]),
            &names(&["players"]),
        )
        .unwrap();
        assert_eq!(saver.permits(spec("save").unwrap()), Ok("granted"));
        assert_eq!(
            saver.permits(spec("players").unwrap()),
            Err("denied-by-rank")
        );
        assert_eq!(saver.permits(spec("help").unwrap()), Ok("rank-level"));
        assert_eq!(saver.permits(spec("ban").unwrap()), Err("rank-too-low"));
        assert_eq!(
            saver.allowed_commands(),
            [
                "help",
                "motd",
                "save",
                "vote",
                "backup.list",
                "backup.restore",
                "kits.list",
                "kits.claim"
            ]
        );
    }

    #[test]
    fn custom_rank_definitions_are_validated() {
        let none: Vec<String> = Vec::new();
        assert_eq!(
            custom_rank("Admin", "player", &none, &none),
            Err(RankRefusal::Name)
        );
        assert_eq!(
            custom_rank("admin", "player", &none, &none),
            Err(RankRefusal::Builtin)
        );
        assert_eq!(
            custom_rank("vip", "owner", &none, &none),
            Err(RankRefusal::Base)
        );
        assert_eq!(
            custom_rank("vip", "root", &none, &none),
            Err(RankRefusal::Base)
        );
        assert_eq!(
            custom_rank("vip", "player", &names(&["fly"]), &none),
            Err(RankRefusal::UnknownCommand)
        );
        assert_eq!(
            custom_rank("vip", "player", &names(&["vote.restart"]), &none),
            Err(RankRefusal::UnknownCommand)
        );
        assert_eq!(
            custom_rank("vip", "player", &names(&["tp"]), &names(&["tp"])),
            Err(RankRefusal::GrantAndDeny)
        );
        assert_eq!(
            custom_rank(&"x".repeat(33), "player", &none, &none),
            Err(RankRefusal::Name)
        );
        assert!(custom_rank("vip_2", "moderator", &none, &none).is_ok());
    }

    #[test]
    fn targets_of_equal_or_higher_rank_are_protected() {
        let moderator = Rank::builtin(Level::Moderator);
        let admin = Rank::builtin(Level::Admin);
        let owner = Rank::builtin(Level::Owner);
        let player = Rank::builtin(Level::Player);
        let kick = spec("kick").unwrap();
        let steam = "76561198000000001";
        assert!(decide(steam, &moderator, false, kick, Some(&player)).allowed);
        assert_eq!(
            decide(steam, &moderator, false, kick, Some(&moderator)).reason,
            "target-outranks"
        );
        assert_eq!(
            decide(steam, &admin, false, kick, Some(&owner)).reason,
            "target-outranks"
        );
        assert!(decide(steam, &owner, false, kick, Some(&owner)).allowed);
        // A command that does not target a player ignores the target rank.
        assert!(decide(steam, &admin, false, spec("save").unwrap(), Some(&owner)).allowed);
        assert_eq!(
            decide(steam, &admin, true, spec("help").unwrap(), None).reason,
            "actor-banned"
        );
    }

    #[test]
    fn granted_commands_reach_players_below_the_command_level() {
        // L5-22 (L2-30 #3): a custom rank based on player that holds a staff command.
        let none: Vec<String> = Vec::new();
        let helper = custom_rank(
            "helper",
            "player",
            &names(&["mute", "kick", "tp", "ban"]),
            &none,
        )
        .unwrap();
        let player = Rank::builtin(Level::Player);
        let moderator = Rank::builtin(Level::Moderator);
        let admin = Rank::builtin(Level::Admin);
        let owner = Rank::builtin(Level::Owner);
        let steam = "76561198000000001";
        for name in ["mute", "kick", "tp"] {
            let command = spec(name).unwrap();
            assert_eq!(
                decide(steam, &helper, false, command, Some(&player)),
                verdict(true, "granted"),
                "{name}"
            );
            assert_eq!(
                decide(steam, &helper, false, command, Some(&helper)).reason,
                "target-outranks",
                "{name}"
            );
            assert_eq!(
                decide(steam, &helper, false, command, Some(&moderator)).reason,
                "target-outranks",
                "{name}"
            );
            assert_eq!(
                decide(steam, &helper, false, command, Some(&admin)).reason,
                "target-outranks",
                "{name}"
            );
        }
        // A grant lifts one step at most: `ban` (admin) still can't reach a moderator.
        let ban = spec("ban").unwrap();
        assert!(decide(steam, &helper, false, ban, Some(&player)).allowed);
        assert_eq!(
            decide(steam, &helper, false, ban, Some(&moderator)).reason,
            "target-outranks"
        );
        // A player-based rank without the command is not a peer: still a plain player to the helper.
        let vip = custom_rank("vip", "player", &names(&["say"]), &none).unwrap();
        assert!(decide(steam, &helper, false, spec("mute").unwrap(), Some(&vip)).allowed);
        // Moderators may act on helpers; built-in levels are unchanged.
        assert!(
            decide(
                steam,
                &moderator,
                false,
                spec("mute").unwrap(),
                Some(&helper)
            )
            .allowed
        );
        assert_eq!(
            decide(
                steam,
                &moderator,
                false,
                spec("kick").unwrap(),
                Some(&moderator)
            )
            .reason,
            "target-outranks"
        );
        // A moderator-based rank with `ban` acts as admin for it: moderators yes, admins no.
        let senior = custom_rank("senior", "moderator", &names(&["ban"]), &none).unwrap();
        assert!(decide(steam, &senior, false, ban, Some(&moderator)).allowed);
        assert_eq!(
            decide(steam, &senior, false, ban, Some(&senior)).reason,
            "target-outranks"
        );
        assert_eq!(
            decide(steam, &senior, false, ban, Some(&admin)).reason,
            "target-outranks"
        );
        // Owners stay exempt and stay protected.
        assert_eq!(
            decide(steam, &helper, false, spec("mute").unwrap(), Some(&owner)).reason,
            "target-outranks"
        );
        assert!(decide(steam, &owner, false, spec("mute").unwrap(), Some(&owner)).allowed);
    }

    #[test]
    fn reserved_subjects_have_fixed_powers() {
        let player = Rank::builtin(Level::Player);
        assert_eq!(
            decide(SCHEDULER, &player, false, spec("save").unwrap(), None),
            verdict(true, "operator-schedule")
        );
        assert_eq!(
            decide(SCHEDULER, &player, false, spec("ban").unwrap(), None).reason,
            "not-schedulable"
        );
        assert_eq!(
            decide(VOTE, &player, false, spec("vote.day").unwrap(), None),
            verdict(true, "vote-passed")
        );
        assert_eq!(
            decide(VOTE, &player, false, spec("save").unwrap(), None).reason,
            "not-a-vote-action"
        );
        let owner = Rank::builtin(Level::Owner);
        assert_eq!(
            decide(
                "76561198000000001",
                &owner,
                false,
                spec("vote.day").unwrap(),
                None
            )
            .reason,
            "internal-command"
        );
        assert!(!assignable_subject(SCHEDULER) && !assignable_subject(VOTE));
        assert!(assignable_subject(CONSOLE) && assignable_subject("76561198000000001"));
    }

    #[test]
    fn rank_changes_never_reach_the_caller_or_owner() {
        let player = Rank::builtin(Level::Player);
        let moderator = Rank::builtin(Level::Moderator);
        let admin = Rank::builtin(Level::Admin);
        let owner = Rank::builtin(Level::Owner);
        let vip = custom_rank("vip", "player", &names(&["tp"]), &[]).unwrap();
        // One step up / down.
        assert_eq!(
            rank_change(true, &admin, &player, None),
            Ok(moderator.clone())
        );
        assert_eq!(
            rank_change(false, &admin, &moderator, None),
            Ok(player.clone())
        );
        // Never to or above the caller.
        assert_eq!(
            rank_change(true, &moderator, &player, None),
            Err("rank-above-caller")
        );
        assert_eq!(
            rank_change(true, &admin, &moderator, None),
            Err("rank-above-caller")
        );
        assert_eq!(
            rank_change(true, &admin, &player, Some(admin.clone())),
            Err("rank-above-caller")
        );
        // A moderator may hand out a custom player-based rank.
        assert_eq!(
            rank_change(true, &moderator, &player, Some(vip.clone())),
            Ok(vip.clone())
        );
        // L9-01: but not one whose grants go beyond the moderator's own.
        let giver = custom_rank("giver", "player", &names(&["give", "ban"]), &[]).unwrap();
        assert_eq!(
            rank_change(true, &moderator, &player, Some(giver.clone())),
            Err("rank-above-caller")
        );
        let plugin = custom_rank("plugin", "player", &names(&["ext.shop.refund"]), &[]).unwrap();
        assert_eq!(
            rank_change(true, &moderator, &player, Some(plugin.clone())),
            Err("rank-above-caller")
        );
        // A demotion into such a rank is refused the same way; an admin may
        // grant `give`, and an owner anything.
        let admin_giver = custom_rank("admin-giver", "moderator", &names(&["give"]), &[]).unwrap();
        assert_eq!(
            rank_change(false, &moderator, &admin, Some(giver.clone())),
            Err("rank-above-caller")
        );
        assert_eq!(
            rank_change(true, &admin, &player, Some(admin_giver.clone())),
            Ok(admin_giver)
        );
        assert_eq!(
            rank_change(true, &owner, &player, Some(plugin.clone())),
            Ok(plugin)
        );
        // Owner only through the operator, even for an owner.
        assert_eq!(
            rank_change(true, &owner, &admin, None),
            Err("owner-by-operator-only")
        );
        assert_eq!(
            rank_change(true, &owner, &moderator, None),
            Ok(admin.clone())
        );
        assert_eq!(
            rank_change(false, &admin, &player, None),
            Err("already-lowest")
        );
        assert_eq!(
            rank_change(true, &admin, &player, Some(player.clone())),
            Err("no-change")
        );
        assert_eq!(
            rank_change(true, &owner, &admin, Some(moderator.clone())),
            Err("not-a-promotion")
        );
        assert_eq!(
            rank_change(false, &owner, &player, Some(moderator)),
            Err("not-a-demotion")
        );
        // Demote a custom rank to its base's step down.
        assert_eq!(
            rank_change(false, &admin, &vip, Some(player.clone())),
            Ok(player)
        );
    }

    #[test]
    fn subjects_and_request_ids_are_canonical() {
        assert!(valid_subject("console"));
        assert!(valid_subject("scheduler") && valid_subject("vote"));
        assert!(valid_subject("76561198000000001"));
        assert!(valid_subject("18446744073709551615"));
        assert!(!valid_subject("18446744073709551616"));
        assert!(!valid_subject("0"));
        assert!(!valid_subject("0765"));
        assert!(!valid_subject("-1"));
        assert!(!valid_subject("Console"));
        assert!(!valid_subject(""));
        assert!(valid_request_id("0000000000000000000000000000000a"));
        assert!(!valid_request_id("00000000000000000000000000000000"));
        assert!(!valid_request_id("0000000000000000000000000000000A"));
        assert!(!valid_request_id("0000000000000000000000000000000"));
    }

    #[test]
    fn catalogue_names_are_unique_and_chat_commands_have_usage() {
        let unique: BTreeSet<_> = CATALOG.iter().map(|spec| spec.name).collect();
        assert_eq!(unique.len(), CATALOG.len());
        for spec in CATALOG {
            assert_eq!(spec.usage.starts_with('!'), !spec.internal, "{}", spec.name);
        }
    }

    fn extension(name: &str, level: Level) -> ext::ExtensionSpec {
        ext::ExtensionSpec {
            name: name.into(),
            plugin: "sample".into(),
            level,
            usage: format!("!sample {}", &name[11..]),
            summary: "A sample.".into(),
        }
    }

    #[test]
    fn capabilities_follow_decide() {
        let events = extension("ext.sample.events", Level::Moderator);
        let hello = extension("ext.sample.hello", Level::Player);
        let off = extension("ext.sample.off", Level::Player);
        let exts = [
            (events.as_spec(Level::Moderator), false),
            (hello.as_spec(Level::Player), false),
            (off.as_spec(Level::Player), true),
        ];
        let watcher = custom_rank(
            "watcher",
            "player",
            &names(&["kick", "ext.sample.events"]),
            &names(&["vote"]),
        )
        .unwrap();
        let helper = custom_rank("helper", "player", &[], &[]).unwrap();
        let customs = [helper.clone(), watcher.clone()];
        let subject = "76561198000000042";
        let listed = |caps: &Capabilities| -> Vec<String> {
            caps.commands.iter().map(|c| c.name.clone()).collect()
        };

        // A player: the player commands and one extension; no page, no ranks.
        let player = capabilities(
            subject,
            &Rank::builtin(Level::Player),
            false,
            &exts,
            &customs,
        );
        assert_eq!(
            listed(&player),
            names(&[
                "help",
                "motd",
                "players",
                "vote",
                "backup.list",
                "backup.restore",
                "kits.list",
                "kits.claim",
                "ext.sample.hello"
            ])
        );
        assert!(!player.staff);
        assert!(player.ranks.is_empty());

        // A custom player-based rank that grants kick sees the page with that
        // tool; its deny counts, and so does a granted extension.
        let caps = capabilities(subject, &watcher, false, &exts, &customs);
        let kick = caps.commands.iter().find(|c| c.name == "kick").unwrap();
        assert_eq!(
            (kick.level, kick.targets_player, kick.reason),
            (Level::Moderator, true, "granted")
        );
        assert!(
            caps.commands
                .iter()
                .any(|c| c.name == "ext.sample.events" && c.reason == "granted")
        );
        assert!(
            !caps
                .commands
                .iter()
                .any(|c| c.name == "vote" || c.name == "ext.sample.off")
        );
        assert!(caps.staff);
        assert!(caps.ranks.is_empty());

        // Every allowed command is exactly what decide allows.
        for rank in [
            Rank::builtin(Level::Moderator),
            Rank::builtin(Level::Admin),
            watcher.clone(),
        ] {
            let caps = capabilities(subject, &rank, false, &exts, &customs);
            for (command, disabled) in CATALOG
                .iter()
                .filter(|c| !c.internal)
                .map(|c| (*c, false))
                .chain(exts.iter().copied())
            {
                let allowed = !disabled && decide(subject, &rank, false, &command, None).allowed;
                assert_eq!(
                    caps.commands.iter().any(|c| c.name == command.name),
                    allowed,
                    "{} {}",
                    rank.name,
                    command.name
                );
            }
        }

        // Ranks: below the caller, and no grant the caller lacks.
        let moderator = capabilities(
            subject,
            &Rank::builtin(Level::Moderator),
            false,
            &exts,
            &customs,
        );
        assert_eq!(moderator.ranks, names(&["player", "helper"]));
        let admin = capabilities(
            subject,
            &Rank::builtin(Level::Admin),
            false,
            &exts,
            &customs,
        );
        assert_eq!(admin.ranks, names(&["player", "moderator", "helper"]));
        let owner = capabilities(
            subject,
            &Rank::builtin(Level::Owner),
            false,
            &exts,
            &customs,
        );
        assert_eq!(
            owner.ranks,
            names(&["player", "moderator", "admin", "helper", "watcher"])
        );
        assert!(owner.commands.iter().any(|c| c.name == "ext.sample.events"));
        assert!(!owner.commands.iter().any(|c| c.name == "ext.sample.off"));

        // An operator's level override counts; a banned actor gets nothing.
        let raised = [(events.as_spec(Level::Admin), false)];
        let caps = capabilities(
            subject,
            &Rank::builtin(Level::Moderator),
            false,
            &raised,
            &[],
        );
        assert!(!caps.commands.iter().any(|c| c.name == "ext.sample.events"));
        let banned = capabilities(subject, &Rank::builtin(Level::Admin), true, &exts, &customs);
        assert!(banned.commands.is_empty() && !banned.staff && banned.ranks.is_empty());
    }
}
