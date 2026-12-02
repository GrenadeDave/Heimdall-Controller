//! Settings → Arcade prizes (L3-16): the owner's weekly prize switch, against
//! L8's `GET`/`PUT /v1/arcade/prizes` (heimdall/docs/ARCADE-DESIGN.md, L8 A3).
//!
//! Toolkit-free: parsing, the form, the PUT body, and the words. The switch
//! is off by default; boards can be left out one by one (`boardsOff`). A week
//! pays only if prizes are on when it closes, and prizes are play tokens,
//! never cashable. A 409 is never retried here: the tab reloads and says so.

use serde_json::{Value, json};

/// The route (operator token only).
pub const PATH: &str = "/v1/arcade/prizes";
/// The answer's schema.
pub const SCHEMA: &str = "heimdall.arcade.v1";
/// Who the Controller records as having changed the switch.
pub const BY: &str = "Heimdall app";

/// The boards a prize may be set on, in L8's order, with the owner's words.
pub const BOARDS: [(&str, &str); 6] = [
    ("snake", "Snake"),
    ("tower_drop", "Tower Drop"),
    ("uranium_rush", "Uranium Rush"),
    ("hanoi", "Hanoi"),
    ("mines", "Mines"),
    ("casino", "Casino (blackjack winnings)"),
];

/// The switch as loaded.
#[derive(Clone, Debug, PartialEq)]
pub struct Prizes {
    pub enabled: bool,
    pub boards_off: Vec<String>,
    pub revision: i64,
    pub updated_by: Option<String>,
    pub updated_unix_ms: Option<i64>,
    /// The Monday this week starts on, `YYYY-MM-DD` (cluster calendar).
    pub week_of: String,
    pub closes_unix_ms: Option<i64>,
}

/// What the owner can change: the switch, and one tick per board in
/// `BOARDS` order (ticked = the board can pay).
#[derive(Clone, Debug, PartialEq)]
pub struct PrizeForm {
    pub enabled: bool,
    pub boards_on: Vec<bool>,
}

pub fn parse_prizes(value: &Value) -> Option<Prizes> {
    if let Some(schema) = value.get("schema")
        && schema.as_str() != Some(SCHEMA)
    {
        return None;
    }
    let boards_off = match value.get("boardsOff") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|i| i.as_str().map(str::to_string))
            .collect::<Option<Vec<_>>>()?,
        Some(_) => return None,
    };
    Some(Prizes {
        enabled: value["enabled"].as_bool()?,
        boards_off,
        revision: value["revision"].as_i64()?,
        updated_by: value["updatedBy"]
            .as_str()
            .map(str::to_string)
            .filter(|s| !s.trim().is_empty()),
        updated_unix_ms: value["updatedUnixMs"].as_i64(),
        week_of: value["weekOf"].as_str().unwrap_or_default().to_string(),
        closes_unix_ms: value["closesUnixMs"].as_i64(),
    })
}

pub fn form_of(prizes: &Prizes) -> PrizeForm {
    PrizeForm {
        enabled: prizes.enabled,
        boards_on: BOARDS
            .iter()
            .map(|(key, _)| !prizes.boards_off.iter().any(|off| off == key))
            .collect(),
    }
}

/// The boards the form leaves out, in `BOARDS` order, then any entry of the
/// stored list this app doesn't know, kept exactly as the Controller sent it
/// (L9-13 low #5: a save must not switch a newer board back on).
fn boards_off(form: &PrizeForm, loaded: &Prizes) -> Vec<String> {
    let mut off: Vec<String> = BOARDS
        .iter()
        .zip(form.boards_on.iter().chain(std::iter::repeat(&true)))
        .filter(|(_, on)| !**on)
        .map(|((key, _), _)| (*key).to_string())
        .collect();
    for entry in &loaded.boards_off {
        if !BOARDS.iter().any(|(key, _)| key == entry) && !off.contains(entry) {
            off.push(entry.clone());
        }
    }
    off
}

/// True when saving the form would change nothing (no PUT is sent then, so
/// the revision and the audit stay as they are).
pub fn unchanged(form: &PrizeForm, loaded: &Prizes) -> bool {
    let mut stored: Vec<&str> = loaded.boards_off.iter().map(String::as_str).collect();
    stored.sort_unstable();
    stored.dedup();
    let wanted = boards_off(form, loaded);
    let mut wanted: Vec<&str> = wanted.iter().map(String::as_str).collect();
    wanted.sort_unstable();
    form.enabled == loaded.enabled && stored == wanted
}

/// `PUT /v1/arcade/prizes`: the revision as loaded (never a newer one read
/// behind the owner's back), and the whole `boardsOff` list.
pub fn put_body(form: &PrizeForm, loaded: &Prizes) -> Value {
    json!({
        "enabled": form.enabled,
        "revision": loaded.revision,
        "by": BY,
        "boardsOff": boards_off(form, loaded),
    })
}

/// One line for the chip and the status row.
pub fn status_text(form: &PrizeForm) -> (String, i32) {
    let on = form.boards_on.iter().filter(|b| **b).count();
    let total = BOARDS.len();
    if !form.enabled {
        return (
            "Off: this week won't pay. The boards keep running.".into(),
            0,
        );
    }
    match on {
        0 => (
            "On, but every board is left out, so nothing pays.".into(),
            2,
        ),
        n if n == total => ("On: every board pays when the week closes.".into(), 1),
        n => (
            format!("On: {n} of {total} boards pay when the week closes."),
            1,
        ),
    }
}

/// The chip's short label and tone.
pub fn chip(form: &PrizeForm) -> (&'static str, i32) {
    match (form.enabled, form.boards_on.iter().any(|b| *b)) {
        (false, _) => ("Prizes off", 0),
        (true, false) => ("On, no boards", 2),
        (true, true) => ("Prizes on", 1),
    }
}

/// "30 Nov – 6 Dec 2026", from the Monday the week starts on.
pub fn week_text(week_of: &str) -> String {
    let Some(monday) = parse_day(week_of) else {
        return String::new();
    };
    let (y1, m1, d1) = civil(monday);
    let (y2, m2, d2) = civil(monday + 6);
    if y1 != y2 {
        format!(
            "{d1} {} {y1} – {d2} {} {y2}",
            MONTHS[m1 as usize - 1],
            MONTHS[m2 as usize - 1]
        )
    } else if m1 != m2 {
        format!(
            "{d1} {} – {d2} {} {y2}",
            MONTHS[m1 as usize - 1],
            MONTHS[m2 as usize - 1]
        )
    } else {
        format!("{d1} – {d2} {} {y2}", MONTHS[m2 as usize - 1])
    }
}

/// When the week closes, with how long is left: "Mon 7 Dec 00:00 your time (in 5 days)".
pub fn closes_text(closes: Option<i64>, now: i64, label: &dyn Fn(i64) -> String) -> String {
    let Some(closes) = closes else {
        return "Not known".into();
    };
    let left = closes.saturating_sub(now);
    let when = label(closes);
    if left <= 0 {
        return format!("{when} (closing now)");
    }
    let hours = left / 3_600_000;
    let rest = if hours >= 48 {
        format!("in {} days", hours / 24)
    } else if hours >= 1 {
        format!("in {hours} h")
    } else {
        format!("in {} min", (left / 60_000).max(1))
    };
    format!("{when} ({rest})")
}

/// Who last changed the switch, and when.
pub fn changed_text(prizes: &Prizes, label: &dyn Fn(i64) -> String) -> String {
    match (&prizes.updated_by, prizes.updated_unix_ms) {
        (None, None) => "Never: prizes are off until you turn them on".into(),
        (Some(by), Some(at)) => format!("{} on {}", clip(by), label(at)),
        (Some(by), None) => clip(by),
        (None, Some(at)) => label(at),
    }
}

/// The Controller's own text, kept short (L9-12 note #10).
fn clip(text: &str) -> String {
    const MAX: usize = 64;
    if text.chars().count() <= MAX {
        text.to_string()
    } else {
        format!("{}…", text.chars().take(MAX).collect::<String>())
    }
}

/// A refused save or read in words an owner can act on.
pub fn sentence(status: u16, body: Option<&Value>) -> String {
    let code = body.and_then(|b| b["error"].as_str()).unwrap_or_default();
    match (status, code) {
        (409, "revision-mismatch") => "Someone changed the prize settings since you loaded them. Nothing was saved. They have been read again: check them, then save again.".into(),
        (400, "boards") => "The Controller doesn't know one of these boards, so nothing was saved. It may be older than this app.".into(),
        (403, "operator-required") | (403, _) => "Only the operator token can change prizes. This app is using a server's token.".into(),
        (400, "invalid-by") => "The Controller refused the name this app records changes under.".into(),
        (400, "enabled" | "boardsOff" | "revision") => format!("The Controller refused the {code} value."),
        _ => crate::app::settings::sentence(status, body),
    }
}

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// `YYYY-MM-DD` as days since 1970-01-01.
fn parse_day(text: &str) -> Option<i64> {
    let mut parts = text.split('-');
    let y: i64 = parts.next()?.parse().ok()?;
    let m: i64 = parts.next()?.parse().ok()?;
    let d: i64 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe - 719_468)
}

/// Days since 1970-01-01 as (year, month, day).
fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (
        if m <= 2 {
            yoe + era * 400 + 1
        } else {
            yoe + era * 400
        },
        m,
        d,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer() -> Value {
        json!({
            "schema": "heimdall.arcade.v1", "enabled": true, "boardsOff": ["mines", "casino"],
            "revision": 4, "updatedBy": "operator", "updatedUnixMs": 1_764_000_000_000_i64,
            "week": 2917, "weekOf": "2026-11-30", "closesUnixMs": 1_765_065_600_000_i64, "cashable": false
        })
    }

    #[test]
    fn parses_l8_answer_and_the_default() {
        let p = parse_prizes(&answer()).unwrap();
        assert!(p.enabled);
        assert_eq!(p.boards_off, ["mines", "casino"]);
        assert_eq!(p.revision, 4);
        assert_eq!(p.updated_by.as_deref(), Some("operator"));
        let off = parse_prizes(
            &json!({"schema": SCHEMA, "enabled": false, "boardsOff": [], "revision": 0,
            "updatedBy": null, "updatedUnixMs": null, "weekOf": "2026-11-30"}),
        )
        .unwrap();
        assert!(!off.enabled);
        assert_eq!(off.updated_by, None);
        assert!(
            parse_prizes(&json!({"schema": "other", "enabled": true, "revision": 1})).is_none()
        );
        assert!(parse_prizes(&json!({"enabled": "yes", "revision": 1})).is_none());
        assert!(parse_prizes(&json!({"enabled": true, "revision": 1, "boardsOff": [1]})).is_none());
    }

    #[test]
    fn form_body_and_unchanged() {
        let p = parse_prizes(&answer()).unwrap();
        let mut f = form_of(&p);
        assert_eq!(f.boards_on, [true, true, true, true, false, false]);
        assert!(unchanged(&f, &p));
        f.boards_on[4] = true;
        assert!(!unchanged(&f, &p));
        let body = put_body(&f, &p);
        assert_eq!(
            body,
            json!({"enabled": true, "revision": 4, "by": BY, "boardsOff": ["casino"]})
        );
        f.enabled = false;
        assert_eq!(put_body(&f, &p)["enabled"], false);
        // L8 stores boardsOff sorted; order doesn't make a change.
        let sorted = Prizes {
            boards_off: vec!["casino".into(), "mines".into()],
            ..p.clone()
        };
        assert!(unchanged(&form_of(&p), &sorted));
    }

    #[test]
    fn unknown_boards_stay_off_exactly_as_sent() {
        // L9-13 low #5: a board this app doesn't know (a newer Controller)
        // stays in boardsOff, byte for byte, whatever the form changes.
        let p = Prizes {
            boards_off: vec!["Asteroid-Run".into(), "mines".into()],
            ..parse_prizes(&answer()).unwrap()
        };
        let mut f = form_of(&p);
        assert!(unchanged(&f, &p));
        f.boards_on[4] = true; // mines back on
        assert!(!unchanged(&f, &p));
        assert_eq!(put_body(&f, &p)["boardsOff"], json!(["Asteroid-Run"]));
        f.boards_on[0] = false; // snake off
        assert_eq!(
            put_body(&f, &p)["boardsOff"],
            json!(["snake", "Asteroid-Run"])
        );
        f.enabled = false;
        assert_eq!(
            put_body(&f, &p)["boardsOff"],
            json!(["snake", "Asteroid-Run"])
        );
    }

    #[test]
    fn words_for_the_switch() {
        let p = parse_prizes(&answer()).unwrap();
        let mut f = form_of(&p);
        assert_eq!(
            status_text(&f).0,
            "On: 4 of 6 boards pay when the week closes."
        );
        assert_eq!(chip(&f), ("Prizes on", 1));
        f.boards_on = vec![false; 6];
        assert_eq!(chip(&f).0, "On, no boards");
        f.enabled = false;
        assert!(status_text(&f).0.starts_with("Off: this week won't pay"));
        assert_eq!(chip(&f), ("Prizes off", 0));
    }

    #[test]
    fn week_dates_and_closing() {
        assert_eq!(week_text("2026-11-30"), "30 Nov – 6 Dec 2026");
        assert_eq!(week_text("2026-12-07"), "7 – 13 Dec 2026");
        assert_eq!(week_text("2026-12-28"), "28 Dec 2026 – 3 Jan 2027");
        assert_eq!(week_text("nonsense"), "");
        let label = |ms: i64| format!("t{ms}");
        assert_eq!(
            closes_text(Some(10 * 86_400_000), 5 * 86_400_000, &label),
            "t864000000 (in 5 days)"
        );
        assert_eq!(closes_text(Some(7_200_000), 0, &label), "t7200000 (in 2 h)");
        assert_eq!(
            closes_text(Some(60_000), 59_000, &label),
            "t60000 (in 1 min)"
        );
        assert_eq!(closes_text(None, 0, &label), "Not known");
    }

    #[test]
    fn who_changed_it_and_refusals() {
        let label = |ms: i64| format!("t{ms}");
        let p = parse_prizes(&answer()).unwrap();
        assert_eq!(changed_text(&p, &label), "operator on t1764000000000");
        let never = Prizes {
            updated_by: None,
            updated_unix_ms: None,
            ..p.clone()
        };
        assert!(changed_text(&never, &label).starts_with("Never"));
        let long = Prizes {
            updated_by: Some("x".repeat(200)),
            ..p
        };
        assert!(changed_text(&long, &label).chars().count() < 100);
        assert!(sentence(409, Some(&json!({"error": "revision-mismatch"}))).contains("read again"));
        assert!(sentence(400, Some(&json!({"error": "boards"}))).contains("doesn't know"));
        assert!(
            sentence(403, Some(&json!({"error": "operator-required"}))).contains("operator token")
        );
    }
}
