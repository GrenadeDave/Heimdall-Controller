//! L5-09: kits, Controller side (`heimdall/COMMANDS.md` section 17).
//!
//! The Controller owns the catalog and the claims log; the game server owns
//! the player's credits and inventory. A claim is:
//!
//! 1. **reserve** (here, one transaction): the claim row is written against the
//!    command's own authorized audit row (`kits.claim`), after the season,
//!    rank, cooldown and "one open claim per kit" checks. Idempotent by the
//!    command's request ID, so a resend never makes a second claim.
//! 2. **apply** (the node, one game frame): balance check, debit, add items and
//!    a world marker, all in memory together, so the world save holds all of
//!    them or none. A failed add refunds in the same frame.
//! 3. **outcome** (here): `delivered`, or `cancelled` with the reason. After a
//!    restart the node reconciles every open or recent claim against its
//!    world markers: no marker means the world never kept the change
//!    (`rolled-back`), so no charge and no items, and the cooldown is released.
//!
//! This module is the engine-free part: the catalog model and its validation,
//! seasonal windows (UTC), and each player's state for each kit.

use super::Level;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const CATALOG_SCHEMA: &str = "heimdall.kits.v1";
/// Most kits in the catalog (the player panel shows at most 40 at once).
pub const MAX_KITS: usize = 64;
/// Most kits a player snapshot carries.
pub const MAX_PLAYER_KITS: usize = 40;
pub const MAX_ITEMS: usize = 24;
pub const MAX_ITEM_AMOUNT: u32 = 1_000_000;
pub const MAX_ITEM_CHARS: usize = 120;
pub const MAX_ID_CHARS: usize = 32;
pub const MAX_TITLE_CHARS: usize = 48;
pub const MAX_SUMMARY_CHARS: usize = 200;
/// Highest price in Space Credits.
pub const MAX_PRICE: u64 = 1_000_000_000_000;
/// Longest repeat cooldown (one year).
pub const MAX_COOLDOWN_SECONDS: u32 = 31_536_000;
/// Base64 of a PNG of at most 16 KiB.
pub const MAX_ICON_BASE64_CHARS: usize = 21_848;
pub const DEFAULT_REVEAL_LEAD_SECONDS: u32 = 3 * 86_400;
pub const DEFAULT_GRACE_SECONDS: u32 = 86_400;
pub const MAX_LEAD_OR_GRACE_SECONDS: u32 = 30 * 86_400;
/// A yearly window plus its lead and grace must fit well inside a year.
pub const MAX_YEARLY_SPAN_MS: i64 = 330 * 86_400_000;
/// Earliest and latest window instants accepted (2000-01-01 .. 2200-01-01 UTC).
pub const MIN_UNIX_MS: i64 = 946_684_800_000;
pub const MAX_UNIX_MS: i64 = 7_258_118_400_000;
/// Most players per node sync.
pub const MAX_SYNC_PLAYERS: usize = 256;
/// Delivered claims a node re-checks against its world markers after a restart.
pub const RECONCILE_WINDOW_MS: i64 = 48 * 3_600_000;
/// L5-14: a reserve with no outcome for this long is listed back to its own
/// node (`stale`), which settles it from its world marker.
pub const STALE_RESERVE_MS: i64 = 10 * 60_000;
pub const MAX_REASON_CHARS: usize = 64;

const DAY_MS: i64 = 86_400_000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct KitItem {
    /// Keen's definition ID without the `MyObjectBuilder_` prefix, e.g.
    /// `Component/SteelPlate`. The node checks it exists in its game.
    pub item: String,
    pub amount: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CooldownMode {
    /// Each player may claim the kit once, ever (per kit ID).
    Once,
    /// Claim again `seconds` after the last delivered claim.
    Repeat,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Cooldown {
    pub mode: CooldownMode,
    #[serde(default)]
    pub seconds: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Season {
    /// The window opens (UTC, Unix ms).
    pub start_unix_ms: i64,
    /// The window closes; claims stay open for `graceSeconds` after it.
    pub end_unix_ms: i64,
    /// Shown as "coming soon" this long before it opens.
    #[serde(default = "default_lead")]
    pub reveal_lead_seconds: u32,
    #[serde(default = "default_grace")]
    pub grace_seconds: u32,
    /// Repeats every year on the same UTC month, day and time (29 Feb is 28
    /// Feb in other years). The length stays `end - start`.
    #[serde(default)]
    pub yearly: bool,
}

fn default_lead() -> u32 {
    DEFAULT_REVEAL_LEAD_SECONDS
}

fn default_grace() -> u32 {
    DEFAULT_GRACE_SECONDS
}

fn default_true() -> bool {
    true
}

fn default_rank() -> Level {
    Level::Player
}

/// One kit as the operator writes it (the editor body).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct KitDraft {
    pub title: String,
    #[serde(default)]
    pub summary: String,
    pub items: Vec<KitItem>,
    /// Space Credits taken from the player's own account; 0 is free.
    #[serde(default)]
    pub price: u64,
    pub cooldown: Cooldown,
    #[serde(default = "default_rank")]
    pub required_rank: Level,
    #[serde(default)]
    pub season: Option<Season>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Base64 PNG, at most 64x64 and 16 KiB (the node checks the size).
    #[serde(default)]
    pub icon_png: Option<String>,
    /// Reserved: grid prefabs are not delivered yet; must be absent or null.
    #[serde(default)]
    pub prefab: Option<String>,
}

/// A stored kit: the draft plus its ID and revision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Kit {
    pub id: String,
    pub revision: u32,
    pub draft: KitDraft,
}

impl Kit {
    pub fn to_json(&self) -> Value {
        let mut value = serde_json::to_value(&self.draft).unwrap_or_else(|_| json!({}));
        value["id"] = json!(self.id);
        value["revision"] = json!(self.revision);
        value
    }
}

/// `[a-z][a-z0-9-]{0,31}`.
pub fn valid_kit_id(value: &str) -> bool {
    let mut bytes = value.bytes();
    matches!(bytes.next(), Some(b'a'..=b'z'))
        && value.len() <= MAX_ID_CHARS
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// `Type/Subtype`, both `[A-Za-z0-9_]`, the subtype may also hold `-`, `.` and spaces.
pub fn valid_item(value: &str) -> bool {
    let Some((kind, subtype)) = value.split_once('/') else {
        return false;
    };
    value.len() <= MAX_ITEM_CHARS
        && !kind.is_empty()
        && !subtype.is_empty()
        && !kind.starts_with("MyObjectBuilder_")
        && kind.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && subtype
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b' '))
        && !subtype.starts_with(' ')
        && !subtype.ends_with(' ')
}

fn plain_text(value: &str, max: usize) -> bool {
    value.chars().count() <= max
        && !value
            .chars()
            .any(|c| c.is_control() || crate::presence::invisible(c))
}

fn valid_base64(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_ICON_BASE64_CHARS
        && value.len().is_multiple_of(4)
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
}

/// Check a draft; the error is the field that is wrong.
pub fn validate(draft: &KitDraft) -> Result<(), &'static str> {
    let title = draft.title.trim();
    if title.is_empty() || title != draft.title || !plain_text(title, MAX_TITLE_CHARS) {
        return Err("title");
    }
    if !plain_text(&draft.summary, MAX_SUMMARY_CHARS) {
        return Err("summary");
    }
    if draft.items.is_empty() || draft.items.len() > MAX_ITEMS {
        return Err("items");
    }
    let mut seen = std::collections::BTreeSet::new();
    for item in &draft.items {
        if !valid_item(&item.item) || item.amount == 0 || item.amount > MAX_ITEM_AMOUNT {
            return Err("items");
        }
        if !seen.insert(item.item.as_str()) {
            return Err("items");
        }
    }
    if draft.price > MAX_PRICE {
        return Err("price");
    }
    match draft.cooldown.mode {
        CooldownMode::Once if draft.cooldown.seconds != 0 => return Err("cooldown"),
        CooldownMode::Repeat if draft.cooldown.seconds > MAX_COOLDOWN_SECONDS => {
            return Err("cooldown");
        }
        _ => {}
    }
    if let Some(season) = &draft.season {
        validate_season(season)?;
    }
    if draft
        .icon_png
        .as_deref()
        .is_some_and(|icon| !valid_base64(icon))
    {
        return Err("iconPng");
    }
    if draft.prefab.is_some() {
        return Err("prefab");
    }
    Ok(())
}

fn validate_season(season: &Season) -> Result<(), &'static str> {
    let in_range = |value: i64| (MIN_UNIX_MS..=MAX_UNIX_MS).contains(&value);
    if !in_range(season.start_unix_ms)
        || !in_range(season.end_unix_ms)
        || season.end_unix_ms <= season.start_unix_ms
        || season.reveal_lead_seconds > MAX_LEAD_OR_GRACE_SECONDS
        || season.grace_seconds > MAX_LEAD_OR_GRACE_SECONDS
    {
        return Err("season");
    }
    if season.yearly {
        let span = season.end_unix_ms - season.start_unix_ms
            + i64::from(season.reveal_lead_seconds) * 1000
            + i64::from(season.grace_seconds) * 1000;
        if span > MAX_YEARLY_SPAN_MS {
            return Err("season");
        }
    }
    Ok(())
}

// ---- UTC civil dates (no time zone, no leap seconds) -------------------------

/// Days since 1970-01-01 for a proleptic Gregorian date (Howard Hinnant).
pub fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year - era * 400;
    let month = i64::from(month);
    let doy = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The date for days since 1970-01-01.
pub fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

fn leap(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

/// `at` moved to `year`, same UTC month, day and time; 29 Feb becomes 28 Feb.
pub fn same_moment_in_year(at: i64, year: i64) -> i64 {
    let days = at.div_euclid(DAY_MS);
    let time = at.rem_euclid(DAY_MS);
    let (_, month, day) = civil_from_days(days);
    let day = if month == 2 && day == 29 && !leap(year) {
        28
    } else {
        day
    };
    days_from_civil(year, month, day) * DAY_MS + time
}

fn year_of(at: i64) -> i64 {
    civil_from_days(at.div_euclid(DAY_MS)).0
}

/// Where a seasonal kit stands at `now`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Not shown. `reveal_at` is when it next shows, if ever.
    Hidden { reveal_at: Option<i64> },
    /// Shown, not claimable until `opens_at`.
    ComingSoon { opens_at: i64, closes_at: i64 },
    /// Claimable; the window closes at `closes_at`.
    Open { opens_at: i64, closes_at: i64 },
    /// The window has closed but claims are accepted until `claimable_until`.
    Grace {
        opens_at: i64,
        closes_at: i64,
        claimable_until: i64,
    },
}

impl Phase {
    pub fn claimable(self) -> bool {
        matches!(self, Phase::Open { .. } | Phase::Grace { .. })
    }

    pub fn visible(self) -> bool {
        !matches!(self, Phase::Hidden { .. })
    }

    pub fn name(self) -> &'static str {
        match self {
            Phase::Hidden { .. } => "hidden",
            Phase::ComingSoon { .. } => "coming-soon",
            Phase::Open { .. } => "open",
            Phase::Grace { .. } => "grace",
        }
    }
}

fn phase_of_occurrence(season: &Season, start: i64, now: i64) -> Phase {
    let end = start + (season.end_unix_ms - season.start_unix_ms);
    let reveal = start - i64::from(season.reveal_lead_seconds) * 1000;
    let until = end + i64::from(season.grace_seconds) * 1000;
    if now < reveal {
        Phase::Hidden {
            reveal_at: Some(reveal),
        }
    } else if now < start {
        Phase::ComingSoon {
            opens_at: start,
            closes_at: end,
        }
    } else if now < end {
        Phase::Open {
            opens_at: start,
            closes_at: end,
        }
    } else if now < until {
        Phase::Grace {
            opens_at: start,
            closes_at: end,
            claimable_until: until,
        }
    } else {
        Phase::Hidden { reveal_at: None }
    }
}

/// The season's phase at `now` (UTC). Every boundary is half-open: the
/// window opens exactly at `start`, closes exactly at `end`, and grace ends
/// exactly at `end + grace`.
pub fn phase(season: &Season, now: i64) -> Phase {
    if !season.yearly {
        return phase_of_occurrence(season, season.start_unix_ms, now);
    }
    let first = year_of(season.start_unix_ms);
    let this = year_of(now);
    let mut next_reveal: Option<i64> = None;
    for year in (this - 1)..=(this + 1) {
        if year < first {
            continue;
        }
        let start = same_moment_in_year(season.start_unix_ms, year);
        match phase_of_occurrence(season, start, now) {
            Phase::Hidden {
                reveal_at: Some(at),
            } => {
                next_reveal = Some(next_reveal.map_or(at, |best| best.min(at)));
            }
            Phase::Hidden { reveal_at: None } => {}
            visible => return visible,
        }
    }
    Phase::Hidden {
        reveal_at: next_reveal,
    }
}

/// The kit's phase: always open without a season.
pub fn kit_phase(draft: &KitDraft, now: i64) -> Phase {
    match &draft.season {
        Some(season) => phase(season, now),
        None => Phase::Open {
            opens_at: i64::MIN,
            closes_at: i64::MAX,
        },
    }
}

/// One claim as the state check needs it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaimFact {
    pub state: String,
    pub created_unix_ms: i64,
    pub resolved_unix_ms: Option<i64>,
}

/// A player's state for one kit, before the node's balance check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlayerState {
    Hidden,
    ComingSoon,
    Locked,
    Pending,
    Claimed,
    Cooldown { next_claim_at: i64 },
    Available,
}

impl PlayerState {
    pub fn name(self) -> &'static str {
        match self {
            PlayerState::Hidden => "hidden",
            PlayerState::ComingSoon => "coming-soon",
            PlayerState::Locked => "locked",
            PlayerState::Pending => "pending",
            PlayerState::Claimed => "claimed",
            PlayerState::Cooldown { .. } => "cooldown",
            PlayerState::Available => "available",
        }
    }

    /// The claim refusal reason for a state that is not available.
    pub fn refusal(self) -> Option<&'static str> {
        match self {
            PlayerState::Hidden => Some("not-in-season"),
            PlayerState::ComingSoon => Some("not-yet-open"),
            PlayerState::Locked => Some("rank-too-low"),
            PlayerState::Pending => Some("claim-pending"),
            PlayerState::Claimed => Some("already-claimed"),
            PlayerState::Cooldown { .. } => Some("cooldown"),
            PlayerState::Available => None,
        }
    }
}

/// The player's state for a kit. `claims` are that player's claims of that
/// kit ID (any revision), any order. Only `reserved` and `delivered` claims
/// count: a cancelled or rolled-back claim never took anything.
pub fn player_state(kit: &Kit, level: Level, claims: &[ClaimFact], now: i64) -> PlayerState {
    if !kit.draft.enabled {
        return PlayerState::Hidden;
    }
    let phase = kit_phase(&kit.draft, now);
    if !phase.visible() {
        return PlayerState::Hidden;
    }
    if !phase.claimable() {
        return PlayerState::ComingSoon;
    }
    if level < kit.draft.required_rank {
        return PlayerState::Locked;
    }
    if claims.iter().any(|claim| claim.state == "reserved") {
        return PlayerState::Pending;
    }
    let delivered = claims
        .iter()
        .filter(|claim| claim.state == "delivered")
        .map(|claim| claim.created_unix_ms)
        .max();
    match (kit.draft.cooldown.mode, delivered) {
        (_, None) => PlayerState::Available,
        (CooldownMode::Once, Some(_)) => PlayerState::Claimed,
        (CooldownMode::Repeat, Some(at)) => {
            let next = at.saturating_add(i64::from(kit.draft.cooldown.seconds) * 1000);
            if now < next {
                PlayerState::Cooldown {
                    next_claim_at: next,
                }
            } else {
                PlayerState::Available
            }
        }
    }
}

/// The season block of a snapshot entry.
pub fn season_json(phase: Phase) -> Value {
    match phase {
        Phase::ComingSoon {
            opens_at,
            closes_at,
        } => {
            json!({"state": "coming-soon", "opensAtUnixMs": opens_at, "closesAtUnixMs": closes_at})
        }
        Phase::Open {
            opens_at,
            closes_at,
        } => json!({"state": "open", "opensAtUnixMs": opens_at, "closesAtUnixMs": closes_at}),
        Phase::Grace {
            opens_at,
            closes_at,
            claimable_until,
        } => json!({
            "state": "grace",
            "opensAtUnixMs": opens_at,
            "closesAtUnixMs": closes_at,
            "claimableUntilUnixMs": claimable_until,
        }),
        Phase::Hidden { .. } => Value::Null,
    }
}

/// One snapshot entry for the node (the player panel's tile, less the
/// node-side balance check and the icon, which the node serves itself).
pub fn tile(kit: &Kit, state: PlayerState, now: i64) -> Value {
    let phase = kit_phase(&kit.draft, now);
    json!({
        "id": kit.id,
        "revision": kit.revision,
        "title": kit.draft.title,
        "summary": kit.draft.summary,
        "items": kit.draft.items,
        "price": kit.draft.price,
        "cooldown": kit.draft.cooldown,
        "requiredRank": kit.draft.required_rank,
        "state": state.name(),
        "nextClaimAtUnixMs": match state {
            PlayerState::Cooldown { next_claim_at } => json!(next_claim_at),
            _ => Value::Null,
        },
        "season": if kit.draft.season.is_some() { season_json(phase) } else { Value::Null },
        "hasIcon": kit.draft.icon_png.is_some(),
    })
}

/// Claim outcomes a node may report.
pub const OUTCOMES: [&str; 2] = ["delivered", "cancelled"];

/// Reasons a node may give for a cancelled claim (the claim took nothing).
pub const CANCEL_REASONS: [&str; 10] = [
    "insufficient-credits",
    "inventory-full",
    "player-absent",
    "unknown-item",
    "delivery-failed-refunded",
    "rolled-back",
    "kit-changed",
    "node-error",
    "timeout",
    // L5-14: a stale reserve the node never applied (no world marker).
    "reserve-expired",
];

/// `[a-z][a-z0-9-]*`, at most [`MAX_REASON_CHARS`].
pub fn valid_reason(value: &str) -> bool {
    let mut bytes = value.bytes();
    matches!(bytes.next(), Some(b'a'..=b'z'))
        && value.len() <= MAX_REASON_CHARS
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: i64 = 3_600_000;

    fn utc(year: i64, month: u32, day: u32, hour: i64) -> i64 {
        days_from_civil(year, month, day) * DAY_MS + hour * HOUR
    }

    fn draft() -> KitDraft {
        KitDraft {
            title: "Starter".into(),
            summary: "Plates and a drill.".into(),
            items: vec![KitItem {
                item: "Component/SteelPlate".into(),
                amount: 50,
            }],
            price: 0,
            cooldown: Cooldown {
                mode: CooldownMode::Repeat,
                seconds: 3600,
            },
            required_rank: Level::Player,
            season: None,
            enabled: true,
            icon_png: None,
            prefab: None,
        }
    }

    fn kit(draft: KitDraft) -> Kit {
        Kit {
            id: "starter".into(),
            revision: 1,
            draft,
        }
    }

    fn claim(state: &str, at: i64) -> ClaimFact {
        ClaimFact {
            state: state.into(),
            created_unix_ms: at,
            resolved_unix_ms: Some(at + 10),
        }
    }

    #[test]
    fn civil_dates_round_trip() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2000, 3, 1), 11_017);
        for days in [-1, 0, 59, 60, 11_016, 19_782, 20_000, 60_000] {
            let (y, m, d) = civil_from_days(days);
            assert_eq!(days_from_civil(y, m, d), days);
        }
        assert_eq!(civil_from_days(days_from_civil(2024, 2, 29)), (2024, 2, 29));
        assert_eq!(
            same_moment_in_year(utc(2024, 2, 29, 6), 2025),
            utc(2025, 2, 28, 6)
        );
        assert_eq!(
            same_moment_in_year(utc(2024, 2, 29, 6), 2028),
            utc(2028, 2, 29, 6)
        );
    }

    #[test]
    fn drafts_are_validated() {
        assert_eq!(validate(&draft()), Ok(()));
        let mut bad = draft();
        bad.items.clear();
        assert_eq!(validate(&bad), Err("items"));
        let mut bad = draft();
        bad.items.push(bad.items[0].clone());
        assert_eq!(validate(&bad), Err("items"));
        let mut bad = draft();
        bad.items[0].item = "MyObjectBuilder_Component/SteelPlate".into();
        assert_eq!(validate(&bad), Err("items"));
        let mut bad = draft();
        bad.items[0].amount = 0;
        assert_eq!(validate(&bad), Err("items"));
        let mut bad = draft();
        bad.title = " Starter".into();
        assert_eq!(validate(&bad), Err("title"));
        let mut bad = draft();
        bad.title = "Star\u{202e}ter".into();
        assert_eq!(validate(&bad), Err("title"));
        let mut bad = draft();
        bad.price = MAX_PRICE + 1;
        assert_eq!(validate(&bad), Err("price"));
        let mut bad = draft();
        bad.cooldown = Cooldown {
            mode: CooldownMode::Once,
            seconds: 5,
        };
        assert_eq!(validate(&bad), Err("cooldown"));
        let mut bad = draft();
        bad.prefab = Some("Rover".into());
        assert_eq!(validate(&bad), Err("prefab"));
        let mut bad = draft();
        bad.icon_png = Some("not base64!".into());
        assert_eq!(validate(&bad), Err("iconPng"));
        let mut bad = draft();
        bad.season = Some(Season {
            start_unix_ms: utc(2026, 12, 20, 0),
            end_unix_ms: utc(2026, 12, 20, 0),
            reveal_lead_seconds: 0,
            grace_seconds: 0,
            yearly: false,
        });
        assert_eq!(validate(&bad), Err("season"));
        let mut bad = draft();
        bad.season = Some(Season {
            start_unix_ms: utc(2026, 1, 1, 0),
            end_unix_ms: utc(2026, 12, 1, 0),
            reveal_lead_seconds: DEFAULT_REVEAL_LEAD_SECONDS,
            grace_seconds: DEFAULT_GRACE_SECONDS,
            yearly: true,
        });
        assert_eq!(validate(&bad), Err("season"));
        assert!(valid_kit_id("winter-2026"));
        assert!(!valid_kit_id("Winter"));
        assert!(!valid_kit_id("9lives"));
        assert!(!valid_kit_id(&"a".repeat(33)));
    }

    fn winter(yearly: bool) -> Season {
        Season {
            start_unix_ms: utc(2026, 12, 20, 0),
            end_unix_ms: utc(2027, 1, 3, 0),
            reveal_lead_seconds: DEFAULT_REVEAL_LEAD_SECONDS,
            grace_seconds: DEFAULT_GRACE_SECONDS,
            yearly,
        }
    }

    #[test]
    fn every_seasonal_boundary_is_half_open() {
        let season = winter(false);
        let reveal = utc(2026, 12, 17, 0);
        let start = utc(2026, 12, 20, 0);
        let end = utc(2027, 1, 3, 0);
        let until = utc(2027, 1, 4, 0);
        assert_eq!(
            phase(&season, reveal - 1),
            Phase::Hidden {
                reveal_at: Some(reveal)
            }
        );
        assert_eq!(phase(&season, reveal).name(), "coming-soon");
        assert_eq!(phase(&season, start - 1).name(), "coming-soon");
        assert_eq!(phase(&season, start).name(), "open");
        assert_eq!(phase(&season, end - 1).name(), "open");
        assert_eq!(
            phase(&season, end),
            Phase::Grace {
                opens_at: start,
                closes_at: end,
                claimable_until: until
            }
        );
        assert_eq!(phase(&season, until - 1).name(), "grace");
        assert_eq!(phase(&season, until), Phase::Hidden { reveal_at: None });
        assert!(!phase(&season, start - 1).claimable());
        assert!(phase(&season, until - 1).claimable());
    }

    #[test]
    fn yearly_windows_repeat_across_the_new_year_and_leap_days() {
        let season = winter(true);
        // Before the first occurrence: hidden until its reveal.
        assert_eq!(
            phase(&season, utc(2026, 6, 1, 0)),
            Phase::Hidden {
                reveal_at: Some(utc(2026, 12, 17, 0))
            }
        );
        // Grace of the first occurrence, read in the next year.
        assert_eq!(phase(&season, utc(2027, 1, 3, 12)).name(), "grace");
        // Between occurrences: hidden until next year's reveal.
        assert_eq!(
            phase(&season, utc(2027, 6, 1, 0)),
            Phase::Hidden {
                reveal_at: Some(utc(2027, 12, 17, 0))
            }
        );
        assert_eq!(phase(&season, utc(2027, 12, 17, 0)).name(), "coming-soon");
        assert_eq!(phase(&season, utc(2028, 1, 2, 23)).name(), "open");
        // 29 Feb start: 28 Feb in a common year.
        let leap_day = Season {
            start_unix_ms: utc(2028, 2, 29, 0),
            end_unix_ms: utc(2028, 3, 2, 0),
            reveal_lead_seconds: 0,
            grace_seconds: 0,
            yearly: true,
        };
        assert_eq!(phase(&leap_day, utc(2029, 2, 28, 0)).name(), "open");
        assert_eq!(phase(&leap_day, utc(2029, 3, 3, 0)).name(), "hidden");
        // No occurrence before the first year.
        assert_eq!(
            phase(&leap_day, utc(2027, 3, 1, 0)),
            Phase::Hidden {
                reveal_at: Some(utc(2028, 2, 29, 0))
            }
        );
    }

    #[test]
    fn player_state_orders_season_rank_pending_and_cooldown() {
        let now = utc(2026, 12, 25, 0);
        let mut seasonal = draft();
        seasonal.season = Some(winter(false));
        seasonal.required_rank = Level::Moderator;
        let seasonal = kit(seasonal);
        assert_eq!(
            player_state(&seasonal, Level::Player, &[], now),
            PlayerState::Locked
        );
        assert_eq!(
            player_state(&seasonal, Level::Moderator, &[], now),
            PlayerState::Available
        );
        assert_eq!(
            player_state(&seasonal, Level::Owner, &[], utc(2026, 12, 18, 0)),
            PlayerState::ComingSoon
        );
        assert_eq!(
            player_state(&seasonal, Level::Owner, &[], utc(2027, 2, 1, 0)),
            PlayerState::Hidden
        );

        let repeat = kit(draft());
        assert_eq!(
            player_state(&repeat, Level::Player, &[claim("reserved", now - 5)], now),
            PlayerState::Pending
        );
        assert_eq!(
            player_state(
                &repeat,
                Level::Player,
                &[claim("delivered", now - 1000)],
                now
            ),
            PlayerState::Cooldown {
                next_claim_at: now - 1000 + 3_600_000
            }
        );
        assert_eq!(
            player_state(
                &repeat,
                Level::Player,
                &[claim("delivered", now - 3_600_000)],
                now
            ),
            PlayerState::Available
        );
        // Cancelled and rolled-back claims took nothing.
        assert_eq!(
            player_state(
                &repeat,
                Level::Player,
                &[claim("cancelled", now - 5), claim("rolled-back", now - 6)],
                now
            ),
            PlayerState::Available
        );
        let mut once = draft();
        once.cooldown = Cooldown {
            mode: CooldownMode::Once,
            seconds: 0,
        };
        let once = kit(once);
        assert_eq!(
            player_state(&once, Level::Player, &[claim("delivered", 1)], now),
            PlayerState::Claimed
        );
        let mut off = draft();
        off.enabled = false;
        assert_eq!(
            player_state(&kit(off), Level::Owner, &[], now),
            PlayerState::Hidden
        );
    }

    #[test]
    fn the_editor_body_round_trips_with_defaults() {
        let body = json!({
            "title": "Winter",
            "items": [{"item": "Ingot/Iron", "amount": 100}],
            "cooldown": {"mode": "once"},
            "season": {"startUnixMs": utc(2026, 12, 20, 0), "endUnixMs": utc(2027, 1, 3, 0), "yearly": true},
        });
        let parsed: KitDraft = serde_json::from_value(body).unwrap();
        assert_eq!(parsed.required_rank, Level::Player);
        assert!(parsed.enabled);
        let season = parsed.season.unwrap();
        assert_eq!(season.reveal_lead_seconds, DEFAULT_REVEAL_LEAD_SECONDS);
        assert_eq!(season.grace_seconds, DEFAULT_GRACE_SECONDS);
        assert_eq!(validate(&parsed), Ok(()));
        assert!(
            serde_json::from_value::<KitDraft>(
                json!({"title": "x", "items": [], "cooldown": {"mode": "once"}, "extra": 1})
            )
            .is_err()
        );
    }
}
