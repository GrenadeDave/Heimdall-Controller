//! L3-19: View and sync distance, per server or for all servers, on L4-27's
//! `GET/PUT /v1/world/distance[?node=]` (schema `heimdall.distance-settings.v1`).
//! The host writes the values into each server's cfg and the world's
//! Sandbox_config.sbc at that server's next start. Toolkit-free; the
//! Controller still judges every write.

use serde_json::{Value, json};

pub const PATH: &str = "/v1/world/distance";
pub const SCHEMA: &str = "heimdall.distance-settings.v1";
pub const VIEW: &str = "settings.viewDistance";
pub const SYNC: &str = "settings.syncDistance";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Values {
    pub view: i64,
    pub sync: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bound {
    pub min: i64,
    pub max: i64,
    pub warn_above: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Warning {
    pub code: String,
    pub field: String,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Distance {
    pub node: Option<String>,
    pub revision: i64,
    /// `node`, `cluster` or `server-cfg`.
    pub source: String,
    pub settings: Option<Values>,
    pub node_value: Option<Values>,
    pub cluster_value: Option<Values>,
    pub view: Bound,
    pub sync: Bound,
    pub warnings: Vec<Warning>,
    /// What the host wrote at this server's last start (`?node` only).
    pub applied: Option<(Values, i64)>,
}

fn int(v: &Value) -> Option<i64> {
    v.as_i64()
        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
}

fn values(v: &Value) -> Option<Values> {
    Some(Values {
        view: int(&v["viewDistance"])?,
        sync: int(&v["syncDistance"])?,
    })
}

fn bound(v: &Value) -> Option<Bound> {
    Some(Bound {
        min: int(&v["min"])?,
        max: int(&v["max"])?,
        warn_above: int(&v["warnAbove"]).unwrap_or(i64::MAX),
    })
}

pub fn parse_warnings(v: &Value) -> Vec<Warning> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|w| {
            Some(Warning {
                code: w["code"].as_str()?.to_string(),
                field: w["field"].as_str().unwrap_or_default().to_string(),
                message: w["message"].as_str().unwrap_or_default().to_string(),
            })
        })
        .collect()
}

pub fn parse(value: &Value) -> Option<Distance> {
    if value["schema"] != SCHEMA {
        return None;
    }
    let applied =
        values(&value["applied"]).map(|v| (v, int(&value["applied"]["unixMs"]).unwrap_or(0)));
    Some(Distance {
        node: value["node"].as_str().map(str::to_string),
        revision: int(&value["revision"])?,
        source: value["source"].as_str()?.to_string(),
        settings: values(&value["settings"]),
        node_value: values(&value["nodeValue"]),
        cluster_value: values(&value["clusterValue"]),
        view: bound(&value["bounds"]["viewDistance"])?,
        sync: bound(&value["bounds"]["syncDistance"])?,
        warnings: parse_warnings(&value["warnings"]),
        applied,
    })
}

/// The two boxes as typed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Form {
    pub view: String,
    pub sync: String,
}

/// What the boxes start with: the row this screen writes (the server's own,
/// or the All servers row), else what applies now, else empty.
pub fn form_of(d: &Distance) -> Form {
    let own = if d.node.is_some() {
        d.node_value
    } else {
        d.cluster_value
    };
    match own.or(d.settings) {
        Some(v) => Form {
            view: v.view.to_string(),
            sync: v.sync.to_string(),
        },
        None => Form::default(),
    }
}

/// Whether this screen's own row holds values (so it can be cleared).
pub fn has_own_row(d: &Distance) -> bool {
    if d.node.is_some() {
        d.node_value.is_some()
    } else {
        d.cluster_value.is_some()
    }
}

/// `15000` → `15,000 m`.
pub fn metres(n: i64) -> String {
    let digits = n.abs().to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    format!("{}{out} m", if n < 0 { "-" } else { "" })
}

pub fn label(name: &str, b: &Bound) -> String {
    format!(
        "{name}, metres ({} to {})",
        metres(b.min).trim_end_matches(" m"),
        metres(b.max).trim_end_matches(" m")
    )
}

/// One box: a whole number of metres in bounds. Commas and spaces are allowed
/// as the owner types them ("15,000").
fn check_one(name: &str, text: &str, b: &Bound) -> Result<i64, String> {
    let cleaned: String = text.chars().filter(|c| *c != ',' && *c != ' ').collect();
    let n: i64 = cleaned
        .parse()
        .map_err(|_| format!("{name} is a whole number of metres, like 15000."))?;
    if n < b.min || n > b.max {
        return Err(format!(
            "{name} must be between {} and {}.",
            metres(b.min),
            metres(b.max)
        ));
    }
    Ok(n)
}

/// The problems under each box, and the values when both are fine.
pub struct Checked {
    pub view_error: String,
    pub sync_error: String,
    pub values: Option<Values>,
}

pub fn check(form: &Form, d: &Distance) -> Checked {
    let view = check_one("View distance", &form.view, &d.view);
    let sync = check_one("Sync distance", &form.sync, &d.sync);
    let values = match (&view, &sync) {
        (Ok(view), Ok(sync)) => Some(Values {
            view: *view,
            sync: *sync,
        }),
        _ => None,
    };
    Checked {
        view_error: view.err().unwrap_or_default(),
        sync_error: sync.err().unwrap_or_default(),
        values,
    }
}

/// Warnings for values the owner typed (the Controller warns the same way on
/// save): above `warnAbove`, and sync distance beyond view distance.
pub fn warnings(v: &Values, d: &Distance) -> (String, String) {
    let view = if v.view > d.view.warn_above {
        format!(
            "Above {}, every player's game draws more grids: slower on weaker PCs, and more for the server to send.",
            metres(d.view.warn_above)
        )
    } else {
        String::new()
    };
    let mut sync = Vec::new();
    if v.sync > d.sync.warn_above {
        sync.push(format!(
            "Above {}, sync distance raises server CPU and bandwidth for every player.",
            metres(d.sync.warn_above)
        ));
    }
    if v.sync > v.view {
        sync.push(
            "Sync distance is beyond view distance: the server sends grids players can't see yet."
                .to_string(),
        );
    }
    (view, sync.join(" "))
}

pub fn unchanged(v: &Values, d: &Distance) -> bool {
    let own = if d.node.is_some() {
        d.node_value
    } else {
        d.cluster_value
    };
    own == Some(*v)
}

pub fn put_body(v: Option<&Values>, revision: i64) -> Value {
    match v {
        Some(v) => json!({
            "revision": revision,
            "settings": {"viewDistance": v.view, "syncDistance": v.sync},
        }),
        None => json!({"revision": revision, "settings": null}),
    }
}

/// Where the values in use come from.
pub fn source_text(d: &Distance) -> String {
    match (d.source.as_str(), d.node.is_some()) {
        ("node", _) => "this server's own values".into(),
        ("cluster", true) => "the All servers values".into(),
        ("cluster", false) => "these values, on every server without its own".into(),
        _ if d.node.is_some() => "nothing saved: this server keeps its own cfg values".into(),
        _ => "nothing saved: each server keeps its own cfg values".into(),
    }
}

/// The info rows (label, value).
pub fn info(d: &Distance, local: &dyn Fn(i64) -> String) -> Vec<(String, String)> {
    let pair = |v: &Values| format!("view {}, sync {}", metres(v.view), metres(v.sync));
    let mut rows = Vec::new();
    if let Some(v) = d.settings {
        rows.push(("Next start".to_string(), pair(&v)));
    }
    if d.node.is_some() {
        rows.push((
            "All servers".to_string(),
            d.cluster_value
                .map(|v| pair(&v))
                .unwrap_or_else(|| "nothing saved".into()),
        ));
        match d.applied {
            Some((v, ms)) => {
                let mut text = pair(&v);
                if ms > 0 {
                    text.push_str(&format!(" ({})", local(ms)));
                }
                if d.settings.is_some_and(|s| s != v) {
                    text.push_str(". The new values apply at its next restart");
                }
                rows.push(("Last start".to_string(), text));
            }
            None => rows.push((
                "Last start".to_string(),
                "not reported yet: the server hasn't started since this was added".into(),
            )),
        }
    }
    rows
}

/// A refusal in words, with the field it belongs to (`VIEW`, `SYNC` or "").
pub fn refusal(status: u16, body: Option<&Value>) -> (String, String) {
    let code = body.and_then(|b| b["error"].as_str()).unwrap_or_default();
    let field = body
        .and_then(|b| b["field"].as_str())
        .unwrap_or_default()
        .to_string();
    let message = body
        .and_then(|b| b["message"].as_str())
        .unwrap_or_default()
        .to_string();
    let text = match (status, code) {
        (409, "revision-conflict") => "Someone changed these distances since you loaded them. Nothing was saved. They have been read again: check them, then save again.".to_string(),
        (404, "unknown-node") if !message.is_empty() => message,
        (404, "unknown-node") => "Heimdall has never seen this server. Start it once, then set its distances.".into(),
        (400, "invalid-distance-settings") if !message.is_empty() => message,
        (400, "invalid-distance-settings") => "The Controller refused these values.".into(),
        (403, _) => "Only the operator token can change distances. This app is using a server's token.".into(),
        _ => crate::app::settings::sentence(status, body),
    };
    let field = if field == VIEW || field == SYNC {
        field
    } else {
        String::new()
    };
    (text, field)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(node: bool) -> Value {
        json!({"schema": SCHEMA, "node": if node { json!("node-a") } else { Value::Null },
            "revision": 3, "source": "cluster",
            "settings": {"viewDistance": 15000, "syncDistance": 3000},
            "nodeValue": null, "clusterValue": {"viewDistance": 15000, "syncDistance": 3000},
            "bounds": {"viewDistance": {"min": 1000, "max": 50000, "warnAbove": 20000},
                       "syncDistance": {"min": 1000, "max": 20000, "warnAbove": 10000}},
            "warnings": [{"code": "above-warn", "field": SYNC, "message": "x"}],
            "takesEffect": "next-restart",
            "applied": if node { json!({"viewDistance": 10000, "syncDistance": 3000, "unixMs": 5}) } else { Value::Null }})
    }

    #[test]
    fn parses_the_l4_27_shape() {
        let d = parse(&sample(true)).unwrap();
        assert_eq!(d.node.as_deref(), Some("node-a"));
        assert_eq!(d.revision, 3);
        assert_eq!(d.sync.warn_above, 10000);
        assert_eq!(d.warnings[0].field, SYNC);
        assert_eq!(d.applied.unwrap().0.view, 10000);
        // A node with no own row starts from what applies (the cluster's).
        assert_eq!(form_of(&d).view, "15000");
        assert!(!has_own_row(&d));
        assert!(parse(&json!({"schema": "other"})).is_none());
        let rows = info(&d, &|ms| format!("t{ms}"));
        assert_eq!(
            rows[2].1,
            "view 10,000 m, sync 3,000 m (t5). The new values apply at its next restart"
        );
        assert_eq!(source_text(&d), "the All servers values");
    }

    #[test]
    fn checks_bounds_whole_metres_and_warnings() {
        let d = parse(&sample(false)).unwrap();
        let c = check(
            &Form {
                view: "15,000".into(),
                sync: "999".into(),
            },
            &d,
        );
        assert!(c.view_error.is_empty());
        assert_eq!(
            c.sync_error,
            "Sync distance must be between 1,000 m and 20,000 m."
        );
        let c = check(
            &Form {
                view: "1.5".into(),
                sync: "12000".into(),
            },
            &d,
        );
        assert!(c.view_error.contains("whole number"));
        let v = Values {
            view: 8000,
            sync: 12000,
        };
        let (view, sync) = warnings(&v, &d);
        assert!(view.is_empty());
        assert!(sync.contains("Above 10,000 m") && sync.contains("beyond view distance"));
        assert_eq!(
            put_body(Some(&v), 3),
            json!({"revision": 3, "settings": {"viewDistance": 8000, "syncDistance": 12000}})
        );
        assert_eq!(put_body(None, 4)["settings"], Value::Null);
        assert!(unchanged(
            &Values {
                view: 15000,
                sync: 3000
            },
            &d
        ));
        assert_eq!(
            label("View distance", &d.view),
            "View distance, metres (1,000 to 50,000)"
        );
    }

    #[test]
    fn refusals_in_words_with_their_field() {
        let (t, f) = refusal(
            409,
            Some(&json!({"error": "revision-conflict", "current": 4})),
        );
        assert!(t.starts_with("Someone changed these distances"));
        assert!(f.is_empty());
        let (t, f) = refusal(
            400,
            Some(
                &json!({"error": "invalid-distance-settings", "field": SYNC, "message": "Sync distance must be a whole number of metres."}),
            ),
        );
        assert_eq!(t, "Sync distance must be a whole number of metres.");
        assert_eq!(f, SYNC);
        let (t, _) = refusal(404, Some(&json!({"error": "unknown-node"})));
        assert!(t.contains("never seen"));
        assert_eq!(metres(1234567), "1,234,567 m");
    }
}
