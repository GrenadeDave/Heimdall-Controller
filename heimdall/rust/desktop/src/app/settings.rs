//! Server settings (L3-13): toolkit-free models for the Settings page.
//!
//! Every page reads and writes a store another lane owns; nothing here keeps
//! its own copy:
//!
//! | Page | Routes (operator token) | Owner |
//! |---|---|---|
//! | Kits | `GET /v1/kits/catalog`, `PUT`/`DELETE /v1/kits/catalog/{id}` (COMMANDS.md §17) | L5 |
//! | Block refresh | `GET`/`PUT /v1/refresh/settings`, `POST /v1/refresh/swaps/validate` (docs/BLOCK-REFRESH.md) | L2 |
//! | Lobby | `GET`/`PUT /v1/lobby/settings` (BRIDGE-CHANNEL.md) | L1 |
//! | Rules | `GET /v1/commands/settings`, `PUT /v1/commands/motd`, `PUT /v1/commands/settings/join` | L5 |
//!
//! Forms hold the operator's text as typed. `check_*` turns a form into the
//! request body, or into a list of problems in plain words, so nothing is
//! sent that the Controller would refuse for a reason we can see.

use serde_json::{Map, Value, json};

// ---------------------------------------------------------------------------
// Refusals in plain words
// ---------------------------------------------------------------------------

/// A refusal body's `error` (and `field`) in a sentence an owner can act on.
pub fn sentence(status: u16, body: Option<&Value>) -> String {
    let code = body.and_then(|b| b["error"].as_str()).unwrap_or_default();
    let field = body.and_then(|b| b["field"].as_str()).unwrap_or_default();
    // L7-10: the panel route words its own refusals; older ones don't.
    let message = body
        .and_then(|b| b["message"].as_str())
        .map(str::trim)
        .filter(|m| !m.is_empty());
    match code {
        "panel-settings-invalid" if message.is_some() => message.unwrap_or_default().into(),
        "kit-revision-conflict" => {
            "Someone changed this kit since you opened it. Reload, then make your change again."
                .to_string()
        }
        "kit-catalog-full" => "The catalog already has 64 kits. Delete one first.".into(),
        "invalid-field" => format!("The Controller refused the {} field.", field_name(field)),
        "refresh-settings-revision" => {
            "Someone saved block refresh settings since you loaded them. Reload, then save again."
                .into()
        }
        "refresh-settings-invalid" => {
            format!("The Controller refused the {} setting.", field_name(field))
        }
        "refresh-preview-first" => "Save once with Preview first. Apply is allowed only after a preview revision was saved.".into(),
        "refresh-catalog-missing" => "Swap rules need each server's block list first. Ask for a catalog (Block refresh → Check rules) and save again.".into(),
        "refresh-swaps-refused" => "Some swap rules don't fit. See the rules marked below.".into(),
        "timeout-out-of-range" => "The wait must be between 1 and 120 minutes.".into(),
        "lobby-node-unknown-address" => "Turning the lobby on needs a lobby server with a join address.".into(),
        "invalid-address" => "A join address isn't host:port (for example 203.0.113.5:27016).".into(),
        "invalid-node" => "A server name isn't valid.".into(),
        "too-many-addresses" => "There are more than 256 join addresses.".into(),
        "invalid-lobby-settings" => "The Controller refused the lobby settings.".into(),
        "invalid-motd" => "The rules text is too long (1,024 characters at most).".into(),
        "invalid-settings" => "The Controller refused that setting.".into(),
        "panel-settings-invalid" if field == "body" => "The Controller refused the panel settings. An older Controller doesn't store the spawn point or keep limit: clear them and save again.".into(),
        "panel-settings-invalid" => format!("The Controller refused the {} of the panel settings.", field_name(field)),
        "panel-settings-corrupt" => "The stored panel settings are damaged on the Controller. Save them again to replace them.".into(),
        "unknown-setting" | "not-found" if status == 404 => {
            "This Controller doesn't have that setting yet.".into()
        }
        "" if status == 404 => "This Controller doesn't have that page yet.".into(),
        "" => format!("The Controller answered HTTP {status}."),
        other => format!("The Controller refused it ({other})."),
    }
}

fn field_name(field: &str) -> &str {
    match field {
        "title" => "title",
        "summary" => "summary",
        "items" => "items",
        "price" => "price",
        "cooldown" => "cooldown",
        "season" => "season",
        "iconPng" => "icon",
        "requiredRank" => "rank",
        "spawn" => "spawn point",
        "keepLimitHours" => "keep limit",
        "" => "a",
        other => other,
    }
}

// ---------------------------------------------------------------------------
// Dates (UTC). Same calendar as the Controller's kits code.
// ---------------------------------------------------------------------------

const DAY_MS: i64 = 86_400_000;

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(m);
    let d = i64::from(d);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn leap(y: i64) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

fn month_days(y: i64, m: u32) -> u32 {
    match m {
        2 if leap(y) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// `YYYY-MM-DD HH:MM` (UTC).
pub fn format_utc(ms: i64) -> String {
    let (y, m, d) = civil_from_days(ms.div_euclid(DAY_MS));
    let minutes = ms.rem_euclid(DAY_MS) / 60_000;
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}",
        minutes / 60,
        minutes % 60
    )
}

/// Reads `YYYY-MM-DD` or `YYYY-MM-DD HH:MM` (UTC) into Unix ms.
pub fn parse_utc(text: &str) -> Option<i64> {
    let text = text.trim();
    let (date, time) = match text.split_once([' ', 'T']) {
        Some((date, time)) => (date, time.trim()),
        None => (text, "00:00"),
    };
    let mut parts = date.split('-');
    let y: i64 = parts.next()?.parse().ok()?;
    let m: u32 = parts.next()?.parse().ok()?;
    let d: u32 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || !(2000..=2199).contains(&y) || !(1..=12).contains(&m) {
        return None;
    }
    if d == 0 || d > month_days(y, m) {
        return None;
    }
    let (h, min) = time.split_once(':')?;
    let h: i64 = h.parse().ok()?;
    let min: i64 = min.parse().ok()?;
    if !(0..24).contains(&h) || !(0..60).contains(&min) {
        return None;
    }
    Some(days_from_civil(y, m, d) * DAY_MS + (h * 60 + min) * 60_000)
}

fn same_moment_in_year(at: i64, year: i64) -> i64 {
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

// ---------------------------------------------------------------------------
// Kits (L5, COMMANDS.md §17)
// ---------------------------------------------------------------------------

pub const RANKS: [&str; 4] = ["player", "moderator", "admin", "owner"];
const MAX_KITS: usize = 64;
const MAX_ITEMS: usize = 24;
const MAX_ITEM_AMOUNT: u64 = 1_000_000;
const MAX_TITLE: usize = 48;
const MAX_SUMMARY: usize = 200;
const MAX_PRICE: u64 = 1_000_000_000_000;
const MAX_COOLDOWN_HOURS: f64 = 8_760.0;
const MAX_LEAD_DAYS: f64 = 30.0;
const MAX_YEARLY_SPAN_MS: i64 = 330 * DAY_MS;

#[derive(Clone, Debug, PartialEq)]
pub struct Season {
    pub start: i64,
    pub end: i64,
    pub lead_seconds: i64,
    pub grace_seconds: i64,
    pub yearly: bool,
}

/// One stored kit, plus its raw JSON so a save keeps fields the form does
/// not edit (`iconPng`).
#[derive(Clone, Debug, PartialEq)]
pub struct Kit {
    pub id: String,
    pub revision: u64,
    pub title: String,
    pub summary: String,
    pub items: Vec<(String, u64)>,
    pub price: u64,
    pub once: bool,
    pub cooldown_seconds: u64,
    pub rank: String,
    pub season: Option<Season>,
    pub enabled: bool,
    pub has_icon: bool,
    pub raw: Value,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Catalog {
    pub revision: u64,
    pub kits: Vec<Kit>,
}

fn kit(value: &Value) -> Option<Kit> {
    let season = value
        .get("season")
        .filter(|s| s.is_object())
        .map(|s| Season {
            start: s["startUnixMs"].as_i64().unwrap_or_default(),
            end: s["endUnixMs"].as_i64().unwrap_or_default(),
            lead_seconds: s["revealLeadSeconds"].as_i64().unwrap_or(3 * 86_400),
            grace_seconds: s["graceSeconds"].as_i64().unwrap_or(86_400),
            yearly: s["yearly"].as_bool().unwrap_or(false),
        });
    Some(Kit {
        id: value["id"].as_str()?.to_string(),
        revision: value["revision"].as_u64()?,
        title: value["title"].as_str().unwrap_or_default().to_string(),
        summary: value["summary"].as_str().unwrap_or_default().to_string(),
        items: value["items"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(|i| Some((i["item"].as_str()?.to_string(), i["amount"].as_u64()?)))
                    .collect()
            })
            .unwrap_or_default(),
        price: value["price"].as_u64().unwrap_or_default(),
        once: value["cooldown"]["mode"].as_str() == Some("once"),
        cooldown_seconds: value["cooldown"]["seconds"].as_u64().unwrap_or_default(),
        rank: value["requiredRank"]
            .as_str()
            .unwrap_or("player")
            .to_string(),
        season,
        enabled: value["enabled"].as_bool().unwrap_or(true),
        has_icon: value["iconPng"].as_str().is_some_and(|s| !s.is_empty()),
        raw: value.clone(),
    })
}

/// `GET /v1/kits/catalog`: `{schema: "heimdall.kits.v1", catalogRevision, kits}`.
pub fn parse_catalog(value: &Value) -> Option<Catalog> {
    if value["schema"].as_str() != Some("heimdall.kits.v1") {
        return None;
    }
    let mut kits: Vec<Kit> = value["kits"].as_array()?.iter().filter_map(kit).collect();
    kits.sort_by_key(|kit| kit.title.to_lowercase());
    Some(Catalog {
        revision: value["catalogRevision"].as_u64().unwrap_or_default(),
        kits,
    })
}

/// Where a season stands at `now`, as the Controller computes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Hidden,
    ComingSoon { opens: i64 },
    Open { closes: i64 },
    Grace { until: i64 },
}

fn phase_once(season: &Season, start: i64, now: i64) -> Option<Phase> {
    let end = start + (season.end - season.start);
    let reveal = start - season.lead_seconds * 1000;
    let until = end + season.grace_seconds * 1000;
    if now < reveal || now >= until {
        None
    } else if now < start {
        Some(Phase::ComingSoon { opens: start })
    } else if now < end {
        Some(Phase::Open { closes: end })
    } else {
        Some(Phase::Grace { until })
    }
}

pub fn phase(season: &Season, now: i64) -> Phase {
    if !season.yearly {
        return phase_once(season, season.start, now).unwrap_or(Phase::Hidden);
    }
    let first = civil_from_days(season.start.div_euclid(DAY_MS)).0;
    let this = civil_from_days(now.div_euclid(DAY_MS)).0;
    ((this - 1)..=(this + 1))
        .filter(|year| *year >= first)
        .find_map(|year| phase_once(season, same_moment_in_year(season.start, year), now))
        .unwrap_or(Phase::Hidden)
}

/// The phase "now" in words, with `local` formatting the times shown.
pub fn phase_text(
    season: Option<&Season>,
    enabled: bool,
    now: i64,
    local: &dyn Fn(i64) -> String,
) -> String {
    if !enabled {
        return "Hidden: turned off".into();
    }
    let Some(season) = season else {
        return "Open all year".into();
    };
    match phase(season, now) {
        Phase::Hidden => "Hidden now: outside its season".into(),
        Phase::ComingSoon { opens } => format!("Coming soon: opens {}", local(opens)),
        Phase::Open { closes } => format!("Open: closes {}", local(closes)),
        Phase::Grace { until } => format!("Grace: claimable until {}", local(until)),
    }
}

/// Hours for the form: whole numbers without decimals.
fn hours(seconds: u64) -> String {
    if seconds.is_multiple_of(3600) {
        (seconds / 3600).to_string()
    } else {
        format!("{:.2}", seconds as f64 / 3600.0)
    }
}

fn days(seconds: i64) -> String {
    if seconds % 86_400 == 0 {
        (seconds / 86_400).to_string()
    } else {
        format!("{:.2}", seconds as f64 / 86_400.0)
    }
}

/// The kit form as the operator types it.
#[derive(Clone, Debug, PartialEq)]
pub struct KitForm {
    /// Empty for a new kit until it is typed.
    pub id: String,
    pub is_new: bool,
    pub title: String,
    pub summary: String,
    /// One stack per line: `Ingot/Iron 100` (also `x100`, `*100`, `=100`).
    pub items: String,
    pub price: String,
    /// "Repeat" or "Once".
    pub cooldown: String,
    pub cooldown_hours: String,
    pub rank: String,
    pub seasonal: bool,
    pub start: String,
    pub end: String,
    pub lead_days: String,
    pub grace_days: String,
    pub yearly: bool,
    pub enabled: bool,
}

impl Default for KitForm {
    fn default() -> Self {
        Self {
            id: String::new(),
            is_new: true,
            title: String::new(),
            summary: String::new(),
            items: String::new(),
            price: "0".into(),
            cooldown: "Repeat".into(),
            cooldown_hours: "24".into(),
            rank: "player".into(),
            seasonal: false,
            start: String::new(),
            end: String::new(),
            lead_days: "3".into(),
            grace_days: "1".into(),
            yearly: false,
            enabled: true,
        }
    }
}

pub fn form_from_kit(kit: &Kit) -> KitForm {
    let season = kit.season.as_ref();
    KitForm {
        id: kit.id.clone(),
        is_new: false,
        title: kit.title.clone(),
        summary: kit.summary.clone(),
        items: kit
            .items
            .iter()
            .map(|(item, amount)| format!("{item} {amount}"))
            .collect::<Vec<_>>()
            .join("\n"),
        price: kit.price.to_string(),
        cooldown: if kit.once { "Once" } else { "Repeat" }.into(),
        cooldown_hours: hours(kit.cooldown_seconds),
        rank: kit.rank.clone(),
        seasonal: season.is_some(),
        start: season.map(|s| format_utc(s.start)).unwrap_or_default(),
        end: season.map(|s| format_utc(s.end)).unwrap_or_default(),
        lead_days: season.map_or("3".into(), |s| days(s.lead_seconds)),
        grace_days: season.map_or("1".into(), |s| days(s.grace_seconds)),
        yearly: season.is_some_and(|s| s.yearly),
        enabled: kit.enabled,
    }
}

/// A suggested ID from a title: `Winter Pack` → `winter-pack`.
pub fn suggest_id(title: &str) -> String {
    let mut id = String::new();
    for c in title.trim().to_lowercase().chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            id.push(c);
        } else if !id.is_empty() && !id.ends_with('-') {
            id.push('-');
        }
    }
    let id = id.trim_matches('-');
    let id = id.trim_start_matches(|c: char| c.is_ascii_digit() || c == '-');
    id.chars()
        .take(32)
        .collect::<String>()
        .trim_end_matches('-')
        .to_string()
}

pub fn valid_kit_id(id: &str) -> bool {
    let mut bytes = id.bytes();
    matches!(bytes.next(), Some(b'a'..=b'z'))
        && id.len() <= 32
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn plain_text(text: &str) -> bool {
    !text.chars().any(|c| {
        c.is_control()
            || matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2064}' | '\u{FEFF}')
    })
}

fn valid_item(item: &str) -> bool {
    let Some((kind, subtype)) = item.split_once('/') else {
        return false;
    };
    item.len() <= 120
        && !kind.is_empty()
        && !subtype.is_empty()
        && !kind.starts_with("MyObjectBuilder_")
        && kind.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && subtype
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ' '))
        && !subtype.starts_with(' ')
        && !subtype.ends_with(' ')
}

/// Parses the item lines. Problems name the line.
fn parse_items(text: &str, problems: &mut Vec<String>) -> Vec<Value> {
    let mut items = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let line_no = n + 1;
        // `Type/Subtype 100`, `x100`, `x 100`, `* 100` or `=100`.
        let spaced = line.replace(['=', '*', '\t'], " ");
        let mut tokens: Vec<&str> = spaced.split_whitespace().collect();
        let amount = if tokens.len() > 1 {
            let last = tokens.pop().unwrap_or_default();
            if matches!(tokens.last(), Some(&("x" | "X"))) && tokens.len() > 1 {
                tokens.pop();
            }
            last.strip_prefix(['x', 'X']).unwrap_or(last)
        } else {
            "1"
        };
        let joined = tokens.join(" ");
        let item = joined.strip_prefix("MyObjectBuilder_").unwrap_or(&joined);
        let amount = amount.replace([',', '_'], "");
        if !valid_item(item) {
            problems.push(format!(
                "Item line {line_no}: \"{item}\" should be Type/Subtype, for example Ingot/Iron."
            ));
            continue;
        }
        let Ok(amount) = amount.parse::<u64>() else {
            problems.push(format!(
                "Item line {line_no}: the amount must be a whole number."
            ));
            continue;
        };
        if !(1..=MAX_ITEM_AMOUNT).contains(&amount) {
            problems.push(format!(
                "Item line {line_no}: the amount must be between 1 and 1,000,000."
            ));
            continue;
        }
        if seen.iter().any(|s| s.eq_ignore_ascii_case(item)) {
            problems.push(format!(
                "Item line {line_no}: {item} is listed twice. Add the amounts together."
            ));
            continue;
        }
        seen.push(item.to_string());
        items.push(json!({"item": item, "amount": amount}));
    }
    if items.is_empty() && problems.is_empty() {
        problems.push("Add at least one item, one per line: Ingot/Iron 100.".into());
    }
    if items.len() > MAX_ITEMS {
        problems.push(format!(
            "A kit holds at most {MAX_ITEMS} stacks; this one has {}.",
            items.len()
        ));
    }
    items
}

fn number(text: &str) -> Option<f64> {
    let text = text.trim().replace([',', '_'], "");
    text.parse::<f64>().ok().filter(|n| n.is_finite())
}

/// The kit form to `(id, PUT body)`, or every problem in plain words.
/// `existing` keeps the fields the form doesn't edit (the icon).
pub fn check_kit(
    form: &KitForm,
    existing: Option<&Kit>,
    kits_in_catalog: usize,
) -> Result<(String, Value), Vec<String>> {
    let mut problems = Vec::new();
    let id = form.id.trim().to_string();
    if form.is_new {
        if id.is_empty() {
            problems.push("Give the kit an ID: lowercase letters, digits and dashes, starting with a letter (for example winter-pack).".into());
        } else if !valid_kit_id(&id) {
            problems.push("The ID may use only lowercase letters, digits and dashes, must start with a letter, and is at most 32 characters.".into());
        }
        if kits_in_catalog >= MAX_KITS {
            problems.push("The catalog already has 64 kits. Delete one first.".into());
        }
    }
    let title = form.title.as_str();
    if title.trim().is_empty() {
        problems.push("Give the kit a title.".into());
    } else if title.trim() != title {
        problems.push("The title can't start or end with a space.".into());
    } else if title.chars().count() > MAX_TITLE {
        problems.push(format!(
            "The title is {} characters; the most is {MAX_TITLE}.",
            title.chars().count()
        ));
    } else if !plain_text(title) {
        problems.push("The title has a hidden or control character. Retype it.".into());
    }
    let summary = form.summary.as_str();
    if summary.chars().count() > MAX_SUMMARY {
        problems.push(format!(
            "The summary is {} characters; the most is {MAX_SUMMARY}.",
            summary.chars().count()
        ));
    } else if !summary.is_empty() && (summary.trim() != summary || !plain_text(summary)) {
        problems.push("The summary can't start or end with a space, or hold line breaks or hidden characters.".into());
    }
    let items = parse_items(&form.items, &mut problems);
    let price = match form.price.trim().replace([',', '_'], "").parse::<u64>() {
        Ok(p) if p <= MAX_PRICE => p,
        Ok(_) => {
            problems.push("The price can be at most 1,000,000,000,000 credits.".into());
            0
        }
        Err(_) => {
            problems.push("The price must be a whole number of Space Credits (0 is free).".into());
            0
        }
    };
    let cooldown = if form.cooldown == "Once" {
        json!({"mode": "once"})
    } else {
        match number(&form.cooldown_hours) {
            Some(h) if (0.0..=MAX_COOLDOWN_HOURS).contains(&h) => {
                json!({"mode": "repeat", "seconds": (h * 3600.0).round() as u64})
            }
            _ => {
                problems
                    .push("The wait between claims must be 0 to 8,760 hours (one year).".into());
                Value::Null
            }
        }
    };
    if !RANKS.contains(&form.rank.as_str()) {
        problems.push("Choose who may claim it: player, moderator, admin or owner.".into());
    }
    let season = if form.seasonal {
        let start = parse_utc(&form.start);
        let end = parse_utc(&form.end);
        if start.is_none() {
            problems.push("The season start must be a UTC date like 2026-12-20 18:00.".into());
        }
        if end.is_none() {
            problems.push("The season end must be a UTC date like 2027-01-06 18:00.".into());
        }
        let lead = number(&form.lead_days).filter(|d| (0.0..=MAX_LEAD_DAYS).contains(d));
        let grace = number(&form.grace_days).filter(|d| (0.0..=MAX_LEAD_DAYS).contains(d));
        if lead.is_none() {
            problems.push("\"Show early\" must be 0 to 30 days.".into());
        }
        if grace.is_none() {
            problems.push("\"Grace after the end\" must be 0 to 30 days.".into());
        }
        match (start, end, lead, grace) {
            (Some(s), Some(e), Some(l), Some(g)) => {
                let lead_s = (l * 86_400.0).round() as i64;
                let grace_s = (g * 86_400.0).round() as i64;
                if e <= s {
                    problems.push("The season must end after it starts.".into());
                } else if form.yearly && (e - s) + (lead_s + grace_s) * 1000 > MAX_YEARLY_SPAN_MS {
                    problems.push(
                        "A yearly season, with its early showing and grace, must fit in 330 days."
                            .into(),
                    );
                }
                json!({"startUnixMs": s, "endUnixMs": e, "revealLeadSeconds": lead_s, "graceSeconds": grace_s, "yearly": form.yearly})
            }
            _ => Value::Null,
        }
    } else {
        Value::Null
    };
    if !problems.is_empty() {
        return Err(problems);
    }
    let mut draft = Map::new();
    draft.insert("title".into(), json!(title));
    draft.insert("summary".into(), json!(summary));
    draft.insert("items".into(), Value::Array(items));
    draft.insert("price".into(), json!(price));
    draft.insert("cooldown".into(), cooldown);
    draft.insert("requiredRank".into(), json!(form.rank));
    draft.insert("season".into(), season);
    draft.insert("enabled".into(), json!(form.enabled));
    if let Some(icon) = existing
        .and_then(|k| k.raw.get("iconPng"))
        .filter(|v| v.is_string())
    {
        draft.insert("iconPng".into(), icon.clone());
    }
    let mut body = Map::new();
    if let Some(kit) = existing.filter(|_| !form.is_new) {
        body.insert("revision".into(), json!(kit.revision));
    }
    body.insert("kit".into(), Value::Object(draft));
    Ok((id, Value::Object(body)))
}

/// The same kit with only `enabled` flipped (the list's switch).
pub fn toggle_body(kit: &Kit) -> Value {
    let mut draft = kit.raw.clone();
    if let Some(obj) = draft.as_object_mut() {
        obj.remove("id");
        obj.remove("revision");
        obj.insert("enabled".into(), json!(!kit.enabled));
    }
    json!({"revision": kit.revision, "kit": draft})
}

/// One line for a kit row.
pub fn kit_line(kit: &Kit) -> String {
    let price = if kit.price == 0 {
        "free".to_string()
    } else {
        format!("{} SC", group(kit.price))
    };
    let cooldown = if kit.once {
        "once per player".to_string()
    } else if kit.cooldown_seconds == 0 {
        "no wait".to_string()
    } else {
        format!("every {} h", hours(kit.cooldown_seconds))
    };
    let stacks = match kit.items.len() {
        1 => "1 item".to_string(),
        n => format!("{n} items"),
    };
    let rank = if kit.rank == "player" {
        String::new()
    } else {
        format!(" · {}+", kit.rank)
    };
    format!("{stacks} · {price} · {cooldown}{rank}")
}

pub fn group(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

// ---------------------------------------------------------------------------
// Block refresh (L2-12, docs/BLOCK-REFRESH.md)
// ---------------------------------------------------------------------------

pub const SOURCE_NAMES: [(&str, &str); 13] = [
    ("mes", "Modular Encounters spawns"),
    ("encounter", "Keen encounters"),
    ("cargo-ship", "Cargo ships"),
    ("respawn-ship", "Respawn ships"),
    ("prefab", "Prefabs"),
    ("paste", "Blueprints and pastes"),
    ("projector", "Projector welds"),
    ("transfer", "Grids arriving from another server"),
    ("restore", "Backup restores"),
    ("fix-ship", "Fix ship (player panel)"),
    ("npc", "Other NPC grids"),
    ("other", "Anything else"),
    ("world-load", "Grids loading with the world"),
];

/// The plugin's default for a source: everything on except `world-load`.
pub fn source_default(source: &str) -> bool {
    source != "world-load"
}

pub fn source_label(source: &str) -> String {
    SOURCE_NAMES
        .iter()
        .find(|(s, _)| *s == source)
        .map_or_else(|| source.to_string(), |(_, label)| label.to_string())
}

#[derive(Clone, Debug, PartialEq)]
pub struct Refresh {
    pub revision: u64,
    pub ever_previewed: bool,
    pub updated_ms: i64,
    pub settings: Value,
    pub sources: Vec<String>,
}

pub fn parse_refresh(value: &Value) -> Option<Refresh> {
    let settings = value.get("settings").filter(|s| s.is_object())?.clone();
    let sources = value["sources"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|s| s.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_else(|| SOURCE_NAMES.iter().map(|(s, _)| s.to_string()).collect());
    Some(Refresh {
        revision: value["revision"].as_u64()?,
        ever_previewed: value["everPreviewed"].as_bool().unwrap_or(false),
        updated_ms: value["updatedUnixMs"].as_i64().unwrap_or_default(),
        settings,
        sources,
    })
}

#[derive(Clone, Debug, PartialEq)]
pub struct RefreshForm {
    pub enabled: bool,
    /// "Preview" or "Apply".
    pub mode: String,
    pub inventories: bool,
    /// (source, on), in the Controller's order.
    pub sources: Vec<(String, bool)>,
    /// One rule per line: `from -> to`, optionally `| source, source`.
    pub swaps: String,
    /// Per-server overrides, kept as they are (shown, not edited here).
    pub node_overrides: usize,
}

pub fn refresh_form(refresh: &Refresh) -> RefreshForm {
    let s = &refresh.settings;
    let sources = refresh
        .sources
        .iter()
        .map(|source| {
            let on = s["sources"][source.as_str()]
                .as_bool()
                .unwrap_or_else(|| source_default(source));
            (source.clone(), on)
        })
        .collect();
    let swaps = s["swaps"]
        .as_array()
        .map(|rules| {
            rules
                .iter()
                .map(|r| {
                    let mut line = format!(
                        "{} -> {}",
                        r["from"].as_str().unwrap_or_default(),
                        r["to"].as_str().unwrap_or_default()
                    );
                    if let Some(sources) = r["sources"].as_array() {
                        let names: Vec<&str> = sources.iter().filter_map(|s| s.as_str()).collect();
                        line.push_str(" | ");
                        line.push_str(&names.join(", "));
                    }
                    line
                })
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();
    RefreshForm {
        enabled: s["enabled"].as_bool().unwrap_or(false),
        mode: if s["mode"].as_str() == Some("apply") {
            "Apply"
        } else {
            "Preview"
        }
        .into(),
        inventories: s["refreshInventories"].as_bool().unwrap_or(true),
        sources,
        swaps,
        node_overrides: s["nodes"].as_object().map_or(0, |o| o.len()),
    }
}

fn block_id(text: &str) -> Option<String> {
    let text = text.trim();
    let mut parts = text.split('/');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(a), Some(b), None)
            if !a.trim().is_empty()
                && !b.trim().is_empty()
                && text.len() <= 200
                && !text.chars().any(char::is_control) =>
        {
            Some(text.to_string())
        }
        _ => None,
    }
}

/// The swap lines as `heimdall.refresh.settings/1` rules.
pub fn parse_swaps(text: &str, sources: &[String]) -> Result<Vec<Value>, Vec<String>> {
    let mut rules = Vec::new();
    let mut problems = Vec::new();
    let mut froms: Vec<String> = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line_no = n + 1;
        let (rule, only) = match line.split_once('|') {
            Some((rule, only)) => (rule, Some(only)),
            None => (line, None),
        };
        let Some((from, to)) = rule.split_once("->").or_else(|| rule.split_once('→')) else {
            problems.push(format!(
                "Swap line {line_no}: write it as Type/From -> Type/To."
            ));
            continue;
        };
        let (Some(from), Some(to)) = (block_id(from), block_id(to)) else {
            problems.push(format!(
                "Swap line {line_no}: both blocks must be TypeId/SubtypeId, for example CargoContainer/LargeBlockSmallContainer."
            ));
            continue;
        };
        let bare = |id: &str| {
            id.strip_prefix("MyObjectBuilder_")
                .unwrap_or(id)
                .to_string()
        };
        if froms.contains(&bare(&from)) {
            problems.push(format!(
                "Swap line {line_no}: {from} already has a rule. One rule per block."
            ));
            continue;
        }
        froms.push(bare(&from));
        let mut value = json!({"from": from, "to": to});
        if let Some(only) = only {
            let names: Vec<String> = only
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            if let Some(bad) = names.iter().find(|s| !sources.contains(s)) {
                problems.push(format!(
                    "Swap line {line_no}: \"{bad}\" isn't a source. Use: {}.",
                    sources.join(", ")
                ));
                continue;
            }
            if names.is_empty() {
                problems.push(format!(
                    "Swap line {line_no}: name at least one source after |, or remove the |."
                ));
                continue;
            }
            value["sources"] = json!(names);
        }
        rules.push(value);
    }
    for rule in &rules {
        let to = rule["to"].as_str().unwrap_or_default();
        if froms
            .iter()
            .any(|f| f == to.strip_prefix("MyObjectBuilder_").unwrap_or(to))
        {
            problems.push(format!(
                "{to} is itself swapped. Swap straight to the final block instead of a chain."
            ));
        }
    }
    if rules.len() > 256 {
        problems.push("At most 256 swap rules.".into());
    }
    if problems.is_empty() {
        Ok(rules)
    } else {
        Err(problems)
    }
}

/// The form onto the loaded settings (per-server overrides and unknown
/// fields stay as they were): `PUT /v1/refresh/settings` body.
pub fn check_refresh(form: &RefreshForm, loaded: &Refresh) -> Result<Value, Vec<String>> {
    let mut problems = Vec::new();
    let swaps = match parse_swaps(&form.swaps, &loaded.sources) {
        Ok(swaps) => swaps,
        Err(p) => {
            problems.extend(p);
            Vec::new()
        }
    };
    let apply = form.mode == "Apply";
    if form.enabled && apply && !loaded.ever_previewed {
        problems.push("Save once with Preview first: Apply is allowed only after a preview revision was saved.".into());
    }
    if !problems.is_empty() {
        return Err(problems);
    }
    let mut settings = loaded.settings.clone();
    settings["schema"] = json!("heimdall.refresh.settings/1");
    settings["enabled"] = json!(form.enabled);
    settings["mode"] = json!(if apply { "apply" } else { "preview" });
    settings["refreshInventories"] = json!(form.inventories);
    // Only sources that differ from the default are stored.
    let changed: Map<String, Value> = form
        .sources
        .iter()
        .filter(|(s, on)| *on != source_default(s))
        .map(|(s, on)| (s.clone(), json!(on)))
        .collect();
    settings["sources"] = Value::Object(changed);
    settings["swaps"] = Value::Array(swaps);
    Ok(json!({"revision": loaded.revision, "settings": settings}))
}

/// `refresh-swaps-refused` or a validate answer: one line per refused rule.
pub fn refused_swaps(body: &Value) -> Vec<String> {
    let report = if body["swaps"].is_object() {
        &body["swaps"]
    } else if body["report"].is_object() {
        &body["report"]
    } else {
        body
    };
    let mut lines = Vec::new();
    if let Some(nodes) = report["nodes"].as_object() {
        for (node, entry) in nodes {
            for rule in entry["rules"].as_array().into_iter().flatten() {
                if rule["accepted"].as_bool() == Some(false) {
                    lines.push(format!(
                        "{}: {} -> {}: {}",
                        node,
                        rule["from"].as_str().unwrap_or_default(),
                        rule["to"].as_str().unwrap_or_default(),
                        swap_reason(rule["reason"].as_str().unwrap_or_default())
                    ));
                }
            }
        }
    }
    lines
}

fn swap_reason(code: &str) -> String {
    let plain = match code {
        "unknown-from" | "from-unknown" => "the first block isn't on this server",
        "unknown-to" | "to-unknown" => "the new block isn't on this server",
        "type-mismatch" => "the blocks are different types",
        "grid-size-mismatch" => "one is a large-grid block and the other small",
        "size-mismatch" => "the blocks are different sizes",
        "mounts-mismatch" => "the mount points differ",
        "not-public" => "players can't build the new block",
        "chain" => "the new block is itself swapped",
        "duplicate" => "the block already has a rule",
        "no-catalog" | "catalog-missing" => "no block list from this server yet",
        "" => "refused",
        other => other,
    };
    plain.to_string()
}

// ---------------------------------------------------------------------------
// Restart lobby (L1-11, BRIDGE-CHANNEL.md)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub struct LobbyForm {
    pub enabled: bool,
    pub lobby_node: String,
    pub minutes: String,
    /// One per line: `node = host:port`.
    pub addresses: String,
}

pub fn lobby_form(value: &Value) -> Option<LobbyForm> {
    if value["schema"].as_str() != Some("heimdall.lobby-settings.v1") {
        return None;
    }
    let seconds = value["timeoutSeconds"].as_u64().unwrap_or(900);
    let addresses = value["addresses"]
        .as_object()
        .map(|a| {
            a.iter()
                .map(|(node, addr)| format!("{node} = {}", addr.as_str().unwrap_or_default()))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();
    Some(LobbyForm {
        enabled: value["enabled"].as_bool().unwrap_or(false),
        lobby_node: value["lobbyNode"].as_str().unwrap_or_default().to_string(),
        minutes: if seconds.is_multiple_of(60) {
            (seconds / 60).to_string()
        } else {
            format!("{:.1}", seconds as f64 / 60.0)
        },
        addresses,
    })
}

fn valid_node(node: &str) -> bool {
    !node.is_empty()
        && node.len() <= 64
        && node
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// `host:port` as the client mod accepts it.
pub fn valid_address(address: &str) -> bool {
    if address.is_empty() || address.len() > 255 {
        return false;
    }
    let (host, port) = if let Some(rest) = address.strip_prefix('[') {
        let Some((host, port)) = rest.split_once("]:") else {
            return false;
        };
        if host.is_empty()
            || !host
                .chars()
                .all(|c| c.is_ascii_hexdigit() || c == ':' || c == '.')
        {
            return false;
        }
        (host, port)
    } else {
        let Some((host, port)) = address.rsplit_once(':') else {
            return false;
        };
        if host.is_empty()
            || host.contains(':')
            || !host
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'))
        {
            return false;
        }
        (host, port)
    };
    let _ = host;
    port.len() <= 5
        && !port.is_empty()
        && port.chars().all(|c| c.is_ascii_digit())
        && port.parse::<u32>().is_ok_and(|p| (1..=65_535).contains(&p))
}

/// Each server's effective join address from `GET /v1/lobby` (L1-17):
/// `joinAddresses: {node: {address, source: public_host | lan | settings}}`
/// and `warnings: [text]`. An older Controller sends neither.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct JoinAddresses {
    /// "node-a: 203.0.113.5:27016 (automatic)", sorted by server.
    pub lines: Vec<String>,
    pub warnings: Vec<String>,
    /// Servers that have an address without one typed here.
    pub automatic: Vec<String>,
}

pub fn parse_join(value: &Value) -> JoinAddresses {
    let mut join = JoinAddresses::default();
    if let Some(map) = value["joinAddresses"].as_object() {
        let mut nodes: Vec<_> = map.iter().collect();
        nodes.sort_by(|a, b| a.0.cmp(b.0));
        for (node, entry) in nodes {
            let Some(address) = entry["address"].as_str() else {
                continue;
            };
            let source = entry["source"].as_str().unwrap_or_default();
            let how = match source {
                "settings" => "typed here",
                "public_host" => "automatic",
                "lan" => "automatic, LAN only",
                _ => "automatic",
            };
            if source != "settings" {
                join.automatic.push(node.clone());
            }
            join.lines.push(format!("{node}: {address} ({how})"));
        }
    }
    join.warnings = value["warnings"]
        .as_array()
        .map(|w| {
            w.iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();
    join
}

/// The lobby form to `PUT /v1/lobby/settings`, or its problems. Only the
/// addresses typed here are sent; `automatic` lists the servers whose address
/// the Controller already has from enrolment (L1-17).
pub fn check_lobby(form: &LobbyForm, automatic: &[String]) -> Result<Value, Vec<String>> {
    let mut problems = Vec::new();
    let minutes = number(&form.minutes).filter(|m| (1.0..=120.0).contains(m));
    if minutes.is_none() {
        problems.push("The wait must be between 1 and 120 minutes.".into());
    }
    let mut addresses = Map::new();
    for (n, line) in form.addresses.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Some((node, address)) = line.split_once('=') else {
            problems.push(format!(
                "Address line {}: write it as server = host:port.",
                n + 1
            ));
            continue;
        };
        let (node, address) = (node.trim(), address.trim());
        if !valid_node(node) {
            problems.push(format!(
                "Address line {}: \"{node}\" isn't a server name.",
                n + 1
            ));
        } else if !valid_address(address) {
            problems.push(format!(
                "Address line {}: \"{address}\" isn't host:port (for example 203.0.113.5:27016).",
                n + 1
            ));
        } else if addresses.contains_key(node) {
            problems.push(format!("Address line {}: {node} is listed twice.", n + 1));
        } else {
            addresses.insert(node.to_string(), json!(address));
        }
    }
    let lobby = form.lobby_node.trim();
    if form.enabled && lobby.is_empty() {
        problems.push("Choose which server is the lobby.".into());
    } else if form.enabled
        && !addresses.contains_key(lobby)
        && !automatic.iter().any(|n| n == lobby)
    {
        problems.push(format!(
            "The lobby server {lobby} needs a join address, so players can be moved there: type one, or start it once so it reports its own."
        ));
    }
    if !problems.is_empty() {
        return Err(problems);
    }
    Ok(json!({
        "schema": "heimdall.lobby-settings.v1",
        "enabled": form.enabled,
        "lobbyNode": lobby,
        "timeoutSeconds": (minutes.unwrap_or(15.0) * 60.0).round() as u64,
        "addresses": addresses,
    }))
}

// ---------------------------------------------------------------------------
// Server rules (the MOTD that L7's Server rules page and the join message show)
// ---------------------------------------------------------------------------

pub const MAX_RULES_CHARS: usize = 1024;

/// L5-18: when the player panel opens its Welcome page (`join.welcome`), as
/// `(Controller value, choice shown)`. The first is the default.
pub const WELCOME_CHOICES: [(&str, &str); 3] = [
    ("first", "First join"),
    ("every", "Every join"),
    ("off", "Off"),
];

/// The choice shown for a `join.welcome` value; anything unknown is the default.
pub fn welcome_label(value: &str) -> &'static str {
    WELCOME_CHOICES
        .iter()
        .find(|(code, _)| *code == value)
        .map_or(WELCOME_CHOICES[0].1, |(_, label)| label)
}

/// The `join.welcome` value for a choice shown; anything unknown is the default.
pub fn welcome_value(label: &str) -> &'static str {
    WELCOME_CHOICES
        .iter()
        .find(|(_, shown)| *shown == label)
        .map_or(WELCOME_CHOICES[0].0, |(code, _)| code)
}

#[derive(Clone, Debug, PartialEq)]
pub struct RulesForm {
    pub text: String,
    pub on_join: bool,
    pub wait_seconds: String,
    /// The choice shown ("First join", "Every join" or "Off").
    pub welcome: String,
}

/// `GET /v1/commands/settings`: `{schema: "heimdall.command-settings.v1", motd, join, ...}`.
pub fn rules_form(value: &Value) -> Option<RulesForm> {
    if value["schema"].as_str() != Some("heimdall.command-settings.v1") {
        return None;
    }
    Some(RulesForm {
        text: value["motd"].as_str().unwrap_or_default().to_string(),
        on_join: value["join"]["motd"].as_bool().unwrap_or(true),
        wait_seconds: value["join"]["waitSeconds"]
            .as_u64()
            .unwrap_or(90)
            .to_string(),
        welcome: welcome_label(value["join"]["welcome"].as_str().unwrap_or_default()).to_string(),
    })
}

/// The two writes: `(motd body, join body)`.
pub fn check_rules(form: &RulesForm) -> Result<(Value, Value), Vec<String>> {
    let mut problems = Vec::new();
    let text = form.text.replace("\r\n", "\n");
    let count = text.chars().count();
    if count > MAX_RULES_CHARS {
        problems.push(format!(
            "The rules are {count} characters; the most is {MAX_RULES_CHARS}. Shorten them by {}.",
            count - MAX_RULES_CHARS
        ));
    }
    let wait = form
        .wait_seconds
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|w| *w <= 600);
    if wait.is_none() {
        problems.push("The join wait must be 0 to 600 seconds.".into());
    }
    if !problems.is_empty() {
        return Err(problems);
    }
    Ok((
        json!({"motd": text}),
        json!({"motd": form.on_join, "waitSeconds": wait.unwrap_or(90), "welcome": welcome_value(&form.welcome)}),
    ))
}

// ---------------------------------------------------------------------------
// Player panel switches (L7-07a): `GET`/`PUT /v1/panel/settings[?node=]`.
// Without `node` it is the cluster default. Applied at the server's next start.
// ---------------------------------------------------------------------------

/// The choice that means "no ?node=": the cluster default.
pub const ALL_SERVERS: &str = "All servers";

#[derive(Clone, Debug, PartialEq)]
pub struct Panel {
    pub fix: bool,
    pub games: bool,
    /// "This server", "Cluster default" or "Default".
    pub source: String,
    /// Teleport's spawn point (world metres), if set.
    pub spawn: Option<[f64; 3]>,
    /// One respawn ship kept per this many hours (0 = no limit), if set.
    pub keep_hours: Option<u64>,
    /// L7-10: the Controller's own notes on what it read, e.g. a stored keep
    /// limit over 168 served as 168.
    pub notes: Vec<String>,
}

/// The Controller sends `{x, y, z}`; Commands' slot uses `[x, y, z]`.
fn point(value: &Value) -> Option<[f64; 3]> {
    if let Some([x, y, z]) = value.as_array().map(Vec::as_slice) {
        return Some([x.as_f64()?, y.as_f64()?, z.as_f64()?]);
    }
    Some([
        value["x"].as_f64()?,
        value["y"].as_f64()?,
        value["z"].as_f64()?,
    ])
}

/// `{node, settings: {fixEnabled, gamesEnabled, spawn?, keepLimitHours?},
/// source, nodeValue, clusterValue, defaults, takesEffect}`.
pub fn parse_panel(value: &Value) -> Panel {
    let settings = if value["settings"].is_object() {
        &value["settings"]
    } else {
        value
    };
    Panel {
        fix: settings["fixEnabled"].as_bool().unwrap_or(true),
        games: settings["gamesEnabled"].as_bool().unwrap_or(false),
        source: match value["source"].as_str() {
            Some("node") => "This server",
            Some("cluster") => "Cluster default",
            _ => "Default",
        }
        .into(),
        spawn: point(&settings["spawn"]),
        keep_hours: settings["keepLimitHours"]
            .as_f64()
            .map(|h| h.max(0.0) as u64),
        notes: value["notes"]
            .as_array()
            .map(|notes| {
                notes
                    .iter()
                    .filter_map(|n| n["text"].as_str())
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default(),
    }
}

/// What to show under the keep limit: the Controller's notes when it sends
/// them (L7-10), else the app's own note for an older Controller that still
/// serves a stored value over 168.
pub fn panel_note(panel: &Panel) -> String {
    if panel.notes.is_empty() {
        keep_note(panel.keep_hours)
    } else {
        panel.notes.join("\n")
    }
}

pub fn panel_path(node: &str) -> Option<String> {
    if node == ALL_SERVERS {
        Some("/v1/panel/settings".into())
    } else {
        valid_node(node).then(|| format!("/v1/panel/settings?node={node}"))
    }
}

/// A note when the stored keep limit is over the app's 7-day cap (set by
/// command): it is shown as it is, never refused on load. A save needs a
/// value the Controller accepts (0-168); `check_panel` says so.
pub fn keep_note(stored: Option<u64>) -> String {
    match stored {
        Some(hours) if hours > MAX_KEEP_HOURS => format!(
            "Stored as {hours} hours, set outside the app (over the 7-day limit). It stays as it is until you save here, and saving needs a value from 0 to 168."
        ),
        _ => String::new(),
    }
}

pub fn spawn_text(n: f64) -> String {
    if n.fract() == 0.0 {
        format!("{n:.0}")
    } else {
        n.to_string()
    }
}

pub const MAX_KEEP_HOURS: u64 = 168;
const KEEP_LIMIT_PROBLEM: &str =
    "The keep limit must be a whole number of hours from 0 to 168 (one week).";

/// The PUT body. A PUT replaces the stored value, and a missing optional
/// field means "not set", so `spawn` and `keepLimitHours` are sent only when
/// the owner filled them in. (An older Controller refuses them; see
/// `sentence`.)
pub fn check_panel(
    fix: bool,
    games: bool,
    xyz: [&str; 3],
    keep: &str,
    stored_keep: Option<u64>,
) -> Result<Value, Vec<String>> {
    let mut body = json!({"fixEnabled": fix, "gamesEnabled": games});
    let mut problems = Vec::new();
    let texts = xyz.map(str::trim);
    if !texts.iter().all(|t| t.is_empty()) {
        let parsed: Vec<Option<f64>> = texts.iter().map(|t| number(t)).collect();
        if parsed.iter().any(Option::is_none) {
            problems.push("The spawn point needs three numbers (X, Y, Z in metres), or leave all three empty for none.".to_string());
        } else {
            let [x, y, z] = [
                parsed[0].unwrap_or_default(),
                parsed[1].unwrap_or_default(),
                parsed[2].unwrap_or_default(),
            ];
            if [x, y, z].iter().any(|n| n.abs() > 1.0e9) {
                problems.push(
                    "The spawn point is too far out (each number at most 1,000,000,000 m).".into(),
                );
            } else {
                body["spawn"] = json!({"x": x, "y": y, "z": z});
            }
        }
    }
    let keep = keep.trim();
    if !keep.is_empty() {
        match keep.parse::<u64>() {
            Ok(hours) if hours <= MAX_KEEP_HOURS => body["keepLimitHours"] = json!(hours),
            // A larger value set outside the app (by command): the Controller
            // refuses it on save, and a save without it would drop it.
            Ok(hours) if Some(hours) == stored_keep => problems.push(format!(
                "Not saved, so the {hours} hours stays stored. The Controller only accepts 0-168 here: type a new keep limit to save this server's panel settings."
            )),
            // The Controller's own sentence (L7-10), so both say the same.
            _ => problems.push(KEEP_LIMIT_PROBLEM.into()),
        }
    }
    if problems.is_empty() {
        Ok(body)
    } else {
        Err(problems)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utc(text: &str) -> i64 {
        parse_utc(text).unwrap()
    }

    #[test]
    fn utc_dates_round_trip_and_refuse_bad_days() {
        assert_eq!(utc("2000-01-01 00:00"), 946_684_800_000);
        assert!(parse_utc("1999-12-31").is_none());
        assert_eq!(format_utc(utc("2026-12-20 18:30")), "2026-12-20 18:30");
        assert_eq!(utc("2028-02-29"), utc("2028-02-29 00:00"));
        assert_eq!(utc("2026-12-20T18:30"), utc("2026-12-20 18:30"));
        assert!(parse_utc("2027-02-29").is_none());
        assert!(parse_utc("2026-13-01").is_none());
        assert!(parse_utc("2026-12-20 24:00").is_none());
        assert!(parse_utc("20/12/2026").is_none());
    }

    #[test]
    fn catalog_parses_and_the_form_round_trips_to_the_same_draft() {
        let value = json!({"schema": "heimdall.kits.v1", "catalogRevision": 7, "kits": [
            {"id": "winter-pack", "revision": 3, "title": "Winter Pack", "summary": "Ice, ingots and a drill.",
             "items": [{"item": "Ingot/Iron", "amount": 100}, {"item": "PhysicalGunObject/HandDrillItem", "amount": 1}],
             "price": 5000, "cooldown": {"mode": "repeat", "seconds": 86400}, "requiredRank": "player",
             "season": {"startUnixMs": utc("2026-12-20 00:00"), "endUnixMs": utc("2027-01-06 00:00"), "revealLeadSeconds": 259200, "graceSeconds": 86400, "yearly": true},
             "enabled": true, "iconPng": "iVBORw0K", "prefab": null},
            {"id": "starter", "revision": 1, "title": "Starter", "items": [{"item": "Ore/Stone", "amount": 5}],
             "cooldown": {"mode": "once"}, "requiredRank": "moderator", "enabled": false}
        ]});
        let catalog = parse_catalog(&value).unwrap();
        assert_eq!(catalog.revision, 7);
        assert_eq!(catalog.kits[0].id, "starter", "sorted by title");
        let winter = &catalog.kits[1];
        assert!(winter.has_icon);
        assert_eq!(kit_line(winter), "2 items · 5,000 SC · every 24 h");
        assert_eq!(
            kit_line(&catalog.kits[0]),
            "1 item · free · once per player · moderator+"
        );

        let form = form_from_kit(winter);
        assert_eq!(
            form.items,
            "Ingot/Iron 100\nPhysicalGunObject/HandDrillItem 1"
        );
        assert_eq!(form.start, "2026-12-20 00:00");
        let (id, body) = check_kit(&form, Some(winter), 2).unwrap();
        assert_eq!(id, "winter-pack");
        assert_eq!(body["revision"], 3);
        let mut expected = winter.raw.clone();
        let obj = expected.as_object_mut().unwrap();
        obj.remove("id");
        obj.remove("revision");
        obj.remove("prefab");
        assert_eq!(
            body["kit"], expected,
            "an unchanged form saves the same kit, icon kept"
        );

        let toggled = toggle_body(&catalog.kits[0]);
        assert_eq!(toggled["revision"], 1);
        assert_eq!(toggled["kit"]["enabled"], true);
        assert!(toggled["kit"].get("id").is_none());

        assert!(parse_catalog(&json!({"schema": "other", "kits": []})).is_none());
    }

    #[test]
    fn kit_form_problems_are_plain_words() {
        let form = KitForm {
            id: "9 Bad".into(),
            title: " Padded".into(),
            items: "Ingot/Iron 100\nIron ingots 5\nIngot/Iron x3\nOre/Ice 0\nOre/Stone lots".into(),
            price: "-5".into(),
            cooldown_hours: "9000".into(),
            seasonal: true,
            start: "2026-12-20".into(),
            end: "2026-12-01".into(),
            lead_days: "31".into(),
            ..KitForm::default()
        };
        let problems = check_kit(&form, None, 64).unwrap_err();
        let all = problems.join("\n");
        for expected in [
            "The ID may use only lowercase letters",
            "already has 64 kits",
            "can't start or end with a space",
            "Item line 2: \"Iron ingots\" should be Type/Subtype",
            "Item line 3: Ingot/Iron is listed twice",
            "Item line 4: the amount must be between 1 and 1,000,000",
            "Item line 5: the amount must be a whole number",
            "whole number of Space Credits",
            "0 to 8,760 hours",
            "\"Show early\" must be 0 to 30 days",
        ] {
            assert!(all.contains(expected), "missing {expected:?} in:\n{all}");
        }
        let form = KitForm {
            id: "k".into(),
            title: "K".into(),
            items: "Ore/Ice 1".into(),
            seasonal: true,
            start: "2026-12-20".into(),
            end: "2026-12-01".into(),
            ..KitForm::default()
        };
        assert_eq!(
            check_kit(&form, None, 0).unwrap_err(),
            vec!["The season must end after it starts.".to_string()]
        );
        let empty = check_kit(
            &KitForm {
                id: "k".into(),
                title: "K".into(),
                ..KitForm::default()
            },
            None,
            0,
        )
        .unwrap_err();
        assert_eq!(
            empty,
            vec!["Add at least one item, one per line: Ingot/Iron 100.".to_string()]
        );
    }

    #[test]
    fn a_new_kit_has_no_revision_and_accepts_the_easy_item_forms() {
        let form = KitForm {
            id: suggest_id("Winter Pack 2026!"),
            title: "Winter Pack".into(),
            items: "MyObjectBuilder_Ingot/Iron x100\nOre/Ice=1,000\n\nComponent/SteelPlate * 20"
                .into(),
            price: "5,000".into(),
            cooldown: "Once".into(),
            ..KitForm::default()
        };
        assert_eq!(form.id, "winter-pack-2026");
        let (id, body) = check_kit(&form, None, 0).unwrap();
        assert_eq!(id, "winter-pack-2026");
        assert!(body.get("revision").is_none());
        assert_eq!(
            body["kit"]["items"],
            json!([
                {"item": "Ingot/Iron", "amount": 100},
                {"item": "Ore/Ice", "amount": 1000},
                {"item": "Component/SteelPlate", "amount": 20}
            ])
        );
        assert_eq!(body["kit"]["price"], 5000);
        assert_eq!(body["kit"]["cooldown"], json!({"mode": "once"}));
        assert_eq!(body["kit"]["season"], Value::Null);
        assert_eq!(suggest_id("42 Things"), "things");
    }

    #[test]
    fn season_phase_now_matches_the_controller_rules() {
        let season = Season {
            start: utc("2026-12-20 00:00"),
            end: utc("2027-01-06 00:00"),
            lead_seconds: 3 * 86_400,
            grace_seconds: 86_400,
            yearly: true,
        };
        let local = |ms: i64| format_utc(ms);
        assert_eq!(phase(&season, utc("2026-12-01")), Phase::Hidden);
        assert_eq!(
            phase(&season, utc("2026-12-17")),
            Phase::ComingSoon {
                opens: season.start
            }
        );
        assert_eq!(
            phase(&season, season.start),
            Phase::Open { closes: season.end }
        );
        assert_eq!(
            phase(&season, season.end),
            Phase::Grace {
                until: season.end + DAY_MS
            }
        );
        assert_eq!(phase(&season, season.end + DAY_MS), Phase::Hidden);
        // Yearly: next December, and the January tail of last year's window.
        assert!(matches!(
            phase(&season, utc("2027-12-21")),
            Phase::Open { .. }
        ));
        assert!(matches!(
            phase(&season, utc("2028-01-02")),
            Phase::Open { .. }
        ));
        // Never before its first year.
        assert_eq!(phase(&season, utc("2026-01-02")), Phase::Hidden);
        assert_eq!(
            phase_text(Some(&season), true, utc("2026-12-18"), &local),
            "Coming soon: opens 2026-12-20 00:00"
        );
        assert_eq!(phase_text(None, true, 0, &local), "Open all year");
        assert_eq!(phase_text(None, false, 0, &local), "Hidden: turned off");
    }

    fn refresh_answer() -> Value {
        json!({
            "settings": {"schema": "heimdall.refresh.settings/1", "enabled": false, "mode": "preview", "refreshInventories": true,
                         "sources": {"paste": false},
                         "swaps": [{"from": "Assembler/LargeAssembler", "to": "Assembler/ModAssembler", "sources": ["mes", "prefab"]}],
                         "nodes": {"beta": {"enabled": true, "mode": "apply"}}},
            "revision": 4, "updatedUnixMs": 1, "everPreviewed": false,
            "defaults": {}, "sources": SOURCE_NAMES.iter().map(|(s, _)| *s).collect::<Vec<_>>(), "limits": {}
        })
    }

    #[test]
    fn refresh_form_round_trips_and_keeps_server_overrides() {
        let loaded = parse_refresh(&refresh_answer()).unwrap();
        let form = refresh_form(&loaded);
        assert_eq!(form.mode, "Preview");
        assert_eq!(form.node_overrides, 1);
        assert_eq!(
            form.swaps,
            "Assembler/LargeAssembler -> Assembler/ModAssembler | mes, prefab"
        );
        assert!(form.sources.contains(&("paste".into(), false)));
        assert!(form.sources.contains(&("world-load".into(), false)));
        assert!(form.sources.contains(&("mes".into(), true)));
        let body = check_refresh(&form, &loaded).unwrap();
        assert_eq!(body["revision"], 4);
        assert_eq!(
            body["settings"], loaded.settings,
            "an unchanged form saves the same settings"
        );

        let mut on = form.clone();
        on.enabled = true;
        on.swaps.push_str(
            "\nCargoContainer/LargeBlockSmallContainer -> CargoContainer/ModSmallContainer",
        );
        let body = check_refresh(&on, &loaded).unwrap();
        assert_eq!(body["settings"]["enabled"], true);
        assert_eq!(
            body["settings"]["swaps"][1],
            json!({"from": "CargoContainer/LargeBlockSmallContainer", "to": "CargoContainer/ModSmallContainer"})
        );
        assert_eq!(body["settings"]["nodes"]["beta"]["mode"], "apply");

        let mut apply = form.clone();
        apply.enabled = true;
        apply.mode = "Apply".into();
        let problems = check_refresh(&apply, &loaded).unwrap_err();
        assert!(problems[0].starts_with("Save once with Preview first"));
    }

    #[test]
    fn swap_lines_refuse_chains_repeats_and_unknown_sources() {
        let sources: Vec<String> = SOURCE_NAMES.iter().map(|(s, _)| s.to_string()).collect();
        let problems = parse_swaps(
            "A/B -> A/C\nA/C -> A/D\nMyObjectBuilder_A/B -> A/E\nnot a rule\nA/X -> A/Y | mes, ships",
            &sources,
        )
        .unwrap_err();
        let all = problems.join("\n");
        assert!(
            all.contains("Swap line 3: MyObjectBuilder_A/B already has a rule"),
            "{all}"
        );
        assert!(all.contains("Swap line 4: write it as"), "{all}");
        assert!(all.contains("\"ships\" isn't a source"), "{all}");
        assert!(all.contains("A/C is itself swapped"), "{all}");
        assert_eq!(
            parse_swaps("# note\n\n", &sources).unwrap(),
            Vec::<Value>::new()
        );

        let refused = json!({"error": "refresh-swaps-refused", "swaps": {"nodes": {"alpha": {"rules": [
            {"from": "A/B", "to": "A/C", "accepted": true, "reason": ""},
            {"from": "A/X", "to": "A/Y", "accepted": false, "reason": "mounts-mismatch"}
        ]}}}});
        assert_eq!(
            refused_swaps(&refused),
            vec!["alpha: A/X -> A/Y: the mount points differ".to_string()]
        );
    }

    #[test]
    fn lobby_form_checks_minutes_addresses_and_the_lobby_address() {
        let value = json!({"schema": "heimdall.lobby-settings.v1", "enabled": true, "lobbyNode": "lobby",
                           "timeoutSeconds": 900, "addresses": {"lobby": "203.0.113.5:27016", "alpha": "[2001:db8::1]:27017"}});
        let form = lobby_form(&value).unwrap();
        assert_eq!(form.minutes, "15");
        assert_eq!(check_lobby(&form, &[]).unwrap(), value);

        let bad = LobbyForm {
            enabled: true,
            lobby_node: "lobby".into(),
            minutes: "0".into(),
            addresses: "alpha = example.com\nbeta 1.2.3.4:5\nalpha = 1.2.3.4:70000".into(),
        };
        let all = check_lobby(&bad, &[]).unwrap_err().join("\n");
        for expected in [
            "between 1 and 120 minutes",
            "Address line 1: \"example.com\" isn't host:port",
            "Address line 2: write it as server = host:port",
            "Address line 3: \"1.2.3.4:70000\" isn't host:port",
            "The lobby server lobby needs a join address",
        ] {
            assert!(all.contains(expected), "missing {expected:?} in:\n{all}");
        }
        let off = LobbyForm {
            enabled: false,
            lobby_node: String::new(),
            minutes: "2.5".into(),
            addresses: String::new(),
        };
        assert_eq!(check_lobby(&off, &[]).unwrap()["timeoutSeconds"], 150);

        // L1-17: the lobby server's enrolment address is enough; only typed
        // addresses are sent.
        let status = json!({"joinAddresses": {
                "lobby": {"address": "192.168.1.20:27301", "source": "lan"},
                "alpha": {"address": "203.0.113.5:27017", "source": "settings"},
                "beta": {"address": "play.example.net:27018", "source": "public_host"}},
            "warnings": ["lobby is reachable at 192.168.1.20:27301, a LAN address only."]});
        let join = parse_join(&status);
        assert_eq!(
            join.lines,
            [
                "alpha: 203.0.113.5:27017 (typed here)",
                "beta: play.example.net:27018 (automatic)",
                "lobby: 192.168.1.20:27301 (automatic, LAN only)"
            ]
        );
        assert_eq!(join.automatic, ["beta", "lobby"]);
        assert_eq!(join.warnings.len(), 1);
        let typed_one = LobbyForm {
            enabled: true,
            lobby_node: "lobby".into(),
            minutes: "15".into(),
            addresses: "alpha = 203.0.113.5:27017".into(),
        };
        assert!(check_lobby(&typed_one, &[]).is_err());
        let body = check_lobby(&typed_one, &join.automatic).unwrap();
        assert_eq!(body["addresses"], json!({"alpha": "203.0.113.5:27017"}));
        assert_eq!(parse_join(&json!({"held": []})), JoinAddresses::default());
    }

    #[test]
    fn rules_text_limit_and_join_wait() {
        let value = json!({"schema": "heimdall.command-settings.v1", "motd": "Be kind.", "join": {"motd": true, "waitSeconds": 90}});
        let form = rules_form(&value).unwrap();
        let (motd, join) = check_rules(&form).unwrap();
        assert_eq!(motd, json!({"motd": "Be kind."}));
        // An older Controller has no `welcome`: the default, first join.
        assert_eq!(form.welcome, "First join");
        assert_eq!(
            join,
            json!({"motd": true, "waitSeconds": 90, "welcome": "first"})
        );
        let every = json!({"schema": "heimdall.command-settings.v1", "motd": "", "join": {"motd": false, "waitSeconds": 0, "welcome": "every"}});
        let form = rules_form(&every).unwrap();
        assert_eq!(form.welcome, "Every join");
        assert_eq!(
            check_rules(&form).unwrap().1,
            json!({"motd": false, "waitSeconds": 0, "welcome": "every"})
        );
        assert_eq!(welcome_value("Off"), "off");
        assert_eq!(welcome_value("Sometimes"), "first");
        let long = RulesForm {
            text: "x".repeat(1030),
            on_join: false,
            wait_seconds: "601".into(),
            welcome: "Off".into(),
        };
        let problems = check_rules(&long).unwrap_err();
        assert!(problems[0].contains("1030 characters; the most is 1024. Shorten them by 6"));
        assert!(problems[1].contains("0 to 600 seconds"));
        let crlf = RulesForm {
            text: "a\r\nb".into(),
            on_join: true,
            wait_seconds: "0".into(),
            welcome: "First join".into(),
        };
        assert_eq!(check_rules(&crlf).unwrap().0["motd"], "a\nb");
    }

    #[test]
    fn refusals_become_sentences() {
        let body = json!({"error": "invalid-field", "field": "iconPng"});
        assert_eq!(
            sentence(400, Some(&body)),
            "The Controller refused the icon field."
        );
        let body = json!({"error": "kit-revision-conflict"});
        assert!(sentence(409, Some(&body)).starts_with("Someone changed this kit"));
        assert_eq!(
            sentence(404, None),
            "This Controller doesn't have that page yet."
        );
        assert_eq!(sentence(500, None), "The Controller answered HTTP 500.");
        assert_eq!(
            sentence(400, Some(&json!({"error": "new-code"}))),
            "The Controller refused it (new-code)."
        );
    }

    #[test]
    fn panel_settings_source_spawn_keep_and_body() {
        let answer = json!({"node": "node-a", "settings": {"fixEnabled": false, "gamesEnabled": true},
                            "source": "node", "defaults": {"fixEnabled": true, "gamesEnabled": false}, "takesEffect": "next-start"});
        let panel = parse_panel(&answer);
        assert_eq!(
            (panel.fix, panel.games, panel.source.as_str()),
            (false, true, "This server")
        );
        assert_eq!((panel.spawn, panel.keep_hours), (None, None));
        assert_eq!(parse_panel(&json!({})).source, "Default");
        assert_eq!(
            parse_panel(&json!({"source": "cluster"})).source,
            "Cluster default"
        );
        // Nothing filled in: only the two switches (an older Controller accepts it).
        assert_eq!(
            check_panel(true, false, ["", " ", ""], " ", None).unwrap(),
            json!({"fixEnabled": true, "gamesEnabled": false})
        );

        let set = json!({"settings": {"fixEnabled": true, "gamesEnabled": false,
                                      "spawn": {"x": 10000.0, "y": -5.5, "z": 0.0}, "keepLimitHours": 24},
                         "source": "cluster"});
        let panel = parse_panel(&set);
        assert_eq!(panel.spawn, Some([10000.0, -5.5, 0.0]));
        assert_eq!(panel.keep_hours, Some(24));
        assert_eq!(
            parse_panel(&json!({"settings": {"spawn": [1.0, 2.0, 3.0]}})).spawn,
            Some([1.0, 2.0, 3.0])
        );
        assert_eq!(spawn_text(10000.0), "10000");
        assert_eq!(spawn_text(-5.5), "-5.5");
        assert_eq!(
            check_panel(true, true, ["1,000", "2", "-3"], "0", None).unwrap(),
            json!({"fixEnabled": true, "gamesEnabled": true,
                   "spawn": {"x": 1000.0, "y": 2.0, "z": -3.0}, "keepLimitHours": 0})
        );
        let problems = check_panel(true, true, ["1", "", "3"], "169", None).unwrap_err();
        assert!(problems[0].starts_with("The spawn point needs three numbers"));
        assert!(problems[1].starts_with("The keep limit must be"));
        assert!(check_panel(true, true, ["1e10", "0", "0"], "", None).is_err());
        assert!(check_panel(true, true, ["", "", ""], "1.5", None).is_err());
        // Over 168, set by command: loaded and shown with a note. The
        // Controller's PUT refuses it and a PUT without it would drop it, so
        // the app refuses the save here and nothing is sent.
        let stored = parse_panel(&json!({"settings": {"keepLimitHours": 500}})).keep_hours;
        assert_eq!(stored, Some(500));
        assert!(keep_note(stored).starts_with("Stored as 500 hours"));
        assert_eq!(keep_note(Some(24)), "");
        let problems = check_panel(true, false, ["", "", ""], "500", stored).unwrap_err();
        assert!(
            problems[0].contains("500 hours stays stored"),
            "{problems:?}"
        );
        assert!(check_panel(true, false, ["", "", ""], "600", stored).is_err());
        assert_eq!(
            check_panel(true, false, ["", "", ""], "72", stored).unwrap()["keepLimitHours"],
            72
        );
        assert!(
            panel_note(&parse_panel(&json!({"settings": {"keepLimitHours": 500}})))
                .starts_with("Stored as 500 hours")
        );

        // L7-10: the Controller serves a stored 500 as 168 and says so in
        // `notes`; that text is shown, and 168 saves.
        let l7 = parse_panel(&json!({
            "settings": {"fixEnabled": true, "gamesEnabled": false, "keepLimitHours": 168},
            "source": "node",
            "notes": [{"row": "panel:node-c", "field": "keepLimitHours", "stored": 500, "readAs": 168,
                "text": "The stored keep limit of 500 hours is over the 168-hour maximum, so it is read as 168. Save the settings to store 168."}]
        }));
        assert_eq!(l7.keep_hours, Some(168));
        assert!(panel_note(&l7).starts_with("The stored keep limit of 500 hours"));
        assert_eq!(
            check_panel(true, false, ["", "", ""], "168", l7.keep_hours).unwrap()["keepLimitHours"],
            168
        );
        assert_eq!(
            panel_note(&parse_panel(&json!({"settings": {"keepLimitHours": 24}}))),
            ""
        );
        // The app's own check uses the Controller's sentence.
        assert_eq!(
            check_panel(true, false, ["", "", ""], "169", None).unwrap_err(),
            ["The keep limit must be a whole number of hours from 0 to 168 (one week)."]
        );

        // Refusals: the Controller's message wins (L7-10); without one, the
        // older wording stays.
        assert_eq!(
            sentence(
                400,
                Some(
                    &json!({"error": "panel-settings-invalid", "field": "keepLimitHours",
                    "message": "The keep limit must be a whole number of hours from 0 to 168 (one week)."})
                )
            ),
            "The keep limit must be a whole number of hours from 0 to 168 (one week)."
        );
        assert!(
            sentence(
                400,
                Some(&json!({"error": "panel-settings-invalid", "field": "body"}))
            )
            .contains("spawn point or keep limit")
        );
        assert_eq!(
            panel_path(ALL_SERVERS).as_deref(),
            Some("/v1/panel/settings")
        );
        assert_eq!(
            panel_path("node-a").as_deref(),
            Some("/v1/panel/settings?node=node-a")
        );
        assert!(panel_path("a b").is_none());
    }
}
