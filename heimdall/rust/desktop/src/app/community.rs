//! Players & factions, cross-server chat and plugin commands (L3-08).
//! Toolkit-free parsers and rules for L1's registry and chat routes
//! (`heimdall/CLUSTER-REGISTRY.md`) and L5's extension commands
//! (`heimdall/COMMANDS.md` §11).

use crate::app::maintenance::{num, opt, text};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Strips characters that can spoof or reorder what an operator reads: bidi
/// embeddings, overrides and isolates (U+202A-202E, U+2066-2069), zero-width
/// and direction marks (U+200B-200F), the BOM (U+FEFF) and control characters.
/// Names and chat come from other servers (L5 strips them too; L5-07).
pub fn clean(s: &str) -> String {
    s.chars()
        .filter(|c| {
            !matches!(
                *c,
                '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{200B}'..='\u{200F}' | '\u{FEFF}'
            ) && !c.is_control()
        })
        .collect()
}

/// Display text from a JSON value, cleaned.
fn shown(v: &Value) -> String {
    clean(&text(v))
}

#[derive(Clone, Debug, PartialEq)]
pub struct Member {
    pub steam: String,
    pub rank: String,
    pub joined_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Faction {
    pub id: String,
    pub tag: String,
    pub name: String,
    pub description: String,
    pub open_join: bool,
    pub members: Vec<Member>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Relation {
    pub a: String,
    pub b: String,
    pub state: String,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Registry {
    pub factions: Vec<Faction>,
    pub relations: Vec<Relation>,
}

/// Founder first, then leaders, members, applicants.
pub fn rank_order(rank: &str) -> u8 {
    match rank {
        "founder" => 0,
        "leader" => 1,
        "member" => 2,
        "applicant" => 3,
        _ => 4,
    }
}

/// `GET /v1/factions` with `changed: true` (a full snapshot).
pub fn parse_factions(value: &Value) -> Option<Registry> {
    let list = value["factions"].as_array()?;
    let mut factions: Vec<Faction> = list
        .iter()
        .filter_map(|f| {
            let mut members: Vec<Member> = f["members"]
                .as_array()
                .map(|m| {
                    m.iter()
                        .filter_map(|m| {
                            Some(Member {
                                steam: opt(&m["steam"])?,
                                rank: shown(&m["rank"]),
                                joined_ms: num(&m["joinedUnixMs"]),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            members.sort_by(|x, y| {
                rank_order(&x.rank)
                    .cmp(&rank_order(&y.rank))
                    .then(x.steam.cmp(&y.steam))
            });
            Some(Faction {
                id: opt(&f["id"])?,
                tag: shown(&f["tag"]),
                name: shown(&f["name"]),
                description: shown(&f["description"]),
                open_join: f["openJoin"] == true,
                members,
            })
        })
        .collect();
    factions.sort_by_key(|f| f.tag.to_ascii_lowercase());
    let relations = value["relations"]
        .as_array()
        .map(|r| {
            r.iter()
                .filter_map(|r| {
                    Some(Relation {
                        a: opt(&r["a"])?,
                        b: opt(&r["b"])?,
                        state: shown(&r["state"]),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Some(Registry {
        factions,
        relations,
    })
}

impl Registry {
    pub fn tag_of(&self, id: &str) -> String {
        self.factions
            .iter()
            .find(|f| f.id == id)
            .map(|f| f.tag.clone())
            .unwrap_or_else(|| id.to_string())
    }

    /// "At war with [RED] · friends with [BLU]"; empty when every relation is
    /// peace (a missing row reads as peace).
    pub fn relations_text(&self, id: &str) -> String {
        let mut by_state: BTreeMap<&str, Vec<String>> = BTreeMap::new();
        for r in &self.relations {
            let other = if r.a == id {
                &r.b
            } else if r.b == id {
                &r.a
            } else {
                continue;
            };
            if r.state != "peace" {
                by_state
                    .entry(r.state.as_str())
                    .or_default()
                    .push(format!("[{}]", self.tag_of(other)));
            }
        }
        by_state
            .iter()
            .map(|(state, tags)| {
                let verb = match *state {
                    "war" => "At war with",
                    "friends" => "Friends with",
                    other => other,
                };
                format!("{verb} {}", tags.join(", "))
            })
            .collect::<Vec<_>>()
            .join(" · ")
    }

    /// Every member of every faction, by Steam ID, with their faction tag.
    pub fn players(&self) -> Vec<(String, String, String)> {
        let mut out: Vec<(String, String, String)> = self
            .factions
            .iter()
            .flat_map(|f| {
                f.members
                    .iter()
                    .map(|m| (m.steam.clone(), f.tag.clone(), m.rank.clone()))
            })
            .collect();
        out.sort();
        out
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Identity {
    pub steam: String,
    pub display_name: String,
    pub faction: Option<(String, String)>,
    pub reputation: Vec<(String, i64)>,
    pub block_limits: Vec<(String, u64)>,
    pub pcu: Option<u64>,
    pub updated_by: String,
    pub updated_ms: Option<u64>,
}

/// `GET /v1/identities/{steam}`.
pub fn parse_identity(value: &Value) -> Option<Identity> {
    let record = &value["record"];
    record.as_object()?;
    let pairs_i = |v: &Value| -> Vec<(String, i64)> {
        v.as_object()
            .map(|o| {
                o.iter()
                    .filter_map(|(k, v)| Some((k.clone(), v.as_i64()?)))
                    .collect()
            })
            .unwrap_or_default()
    };
    let block_limits = record["blockLimits"]
        .as_object()
        .map(|o| {
            o.iter()
                .filter_map(|(k, v)| Some((k.clone(), num(v)?)))
                .collect()
        })
        .unwrap_or_default();
    let faction = value["faction"]
        .as_object()
        .map(|f| (shown(&f["tag"]), shown(&f["rank"])));
    Some(Identity {
        steam: opt(&value["steam"])?,
        display_name: shown(&record["displayName"]),
        faction,
        reputation: pairs_i(&record["reputation"]),
        block_limits,
        pcu: num(&record["pcu"]),
        updated_by: shown(&value["updatedBy"]),
        updated_ms: num(&value["updatedUnixMs"]),
    })
}

impl Identity {
    pub fn faction_text(&self) -> String {
        match &self.faction {
            Some((tag, rank)) => format!("[{tag}] · {rank}"),
            None => "No faction".into(),
        }
    }

    pub fn reputation_text(&self) -> String {
        if self.reputation.is_empty() {
            return "None recorded".into();
        }
        self.reputation
            .iter()
            .map(|(tag, v)| format!("[{tag}] {v:+}"))
            .collect::<Vec<_>>()
            .join(" · ")
    }

    pub fn limits_text(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if let Some(pcu) = self.pcu {
            parts.push(format!("{pcu} PCU"));
        }
        parts.extend(self.block_limits.iter().map(|(k, v)| format!("{k} {v}")));
        if parts.is_empty() {
            "None recorded".into()
        } else {
            parts.join(" · ")
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ChatMessage {
    pub seq: u64,
    pub origin_node: String,
    pub author: String,
    pub author_name: String,
    pub text: String,
    pub at_ms: Option<u64>,
}

/// `GET /v1/chat`: the messages (oldest first) and the next cursor.
pub fn parse_chat(value: &Value) -> Option<(Vec<ChatMessage>, u64)> {
    let next = num(&value["next"])?;
    let messages = value["messages"]
        .as_array()?
        .iter()
        .filter_map(|m| {
            Some(ChatMessage {
                seq: num(&m["seq"])?,
                origin_node: shown(&m["originNode"]),
                author: shown(&m["author"]),
                author_name: shown(&m["authorName"]),
                text: shown(&m["text"]),
                at_ms: num(&m["atUnixMs"]),
            })
        })
        .collect();
    Some((messages, next))
}

/// Where to start reading so the view opens with recent history: the bus
/// gives no backlog for `after=latest`, so step back from its `next`.
pub fn backlog_cursor(next: u64, backlog: u64) -> u64 {
    next.saturating_sub(backlog)
}

/// Appends new messages, skipping any already shown, and keeps the newest `cap`.
pub fn merge_chat(shown: &mut Vec<ChatMessage>, new: Vec<ChatMessage>, cap: usize) {
    let last = shown.last().map(|m| m.seq);
    shown.extend(new.into_iter().filter(|m| last.is_none_or(|l| m.seq > l)));
    if shown.len() > cap {
        let drop = shown.len() - cap;
        shown.drain(..drop);
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Extension {
    pub node: String,
    pub name: String,
    pub plugin: String,
    pub level: String,
    pub effective_level: String,
    pub disabled: bool,
    pub usage: String,
    pub summary: String,
    pub registered_ms: Option<u64>,
}

/// `extensions` from `GET /v1/commands/catalog`, by node then name. A
/// Controller older than L5 slice C has no `extensions` field: `None`.
pub fn parse_extensions(catalog: &Value) -> Option<Vec<Extension>> {
    let mut list: Vec<Extension> = catalog["extensions"]
        .as_array()?
        .iter()
        .filter_map(|e| {
            Some(Extension {
                node: shown(&e["node"]),
                name: opt(&e["name"])?,
                plugin: shown(&e["plugin"]),
                level: shown(&e["level"]),
                effective_level: shown(&e["effectiveLevel"]),
                disabled: e["disabled"] == true,
                usage: shown(&e["usage"]),
                summary: shown(&e["summary"]),
                registered_ms: num(&e["registeredUnixMs"]),
            })
        })
        .collect();
    list.sort_by(|a, b| a.node.cmp(&b.node).then(a.name.cmp(&b.name)));
    Some(list)
}

impl Extension {
    /// How players type it: `ext.grids.list` → `!grids list`.
    pub fn chat_form(&self) -> String {
        let rest = self.name.strip_prefix("ext.").unwrap_or(&self.name);
        format!("!{}", rest.replacen('.', " ", 1))
    }
}

/// The operator's overrides (`extensions` in `GET /v1/commands/settings`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Overrides {
    pub levels: BTreeMap<String, String>,
    pub disabled: Vec<String>,
}

impl Overrides {
    pub fn from_settings(settings: &Value) -> Overrides {
        let e = &settings["extensions"];
        Overrides {
            levels: e["levels"]
                .as_object()
                .map(|o| {
                    o.iter()
                        .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
                        .collect()
                })
                .unwrap_or_default(),
            disabled: e["disabled"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default(),
        }
    }

    /// Sets a level; the plugin's own level clears the override instead.
    pub fn set_level(&mut self, name: &str, level: &str, plugin_level: &str) {
        if level == plugin_level {
            self.levels.remove(name);
        } else {
            self.levels.insert(name.to_string(), level.to_string());
        }
    }

    pub fn set_disabled(&mut self, name: &str, disabled: bool) {
        self.disabled.retain(|n| n != name);
        if disabled {
            self.disabled.push(name.to_string());
            self.disabled.sort();
        }
    }

    /// The `PUT /v1/commands/settings/extensions` body.
    pub fn body(&self) -> Value {
        json!({ "levels": self.levels, "disabled": self.disabled })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Online {
    pub steam: String,
    pub name: String,
    pub tag: String,
    pub node: String,
    pub joined_ms: Option<u64>,
}

/// `GET /v1/presence` (L5 slice E).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct PresenceList {
    /// "available", "warming" or "unavailable".
    pub state: String,
    pub count: u64,
    pub nodes: Vec<(String, u64)>,
    pub stale_nodes: Vec<String>,
    pub players: Vec<Online>,
}

pub fn parse_presence(value: &Value) -> Option<PresenceList> {
    let state = opt(&value["state"])?;
    let mut players: Vec<Online> = value["players"]
        .as_array()
        .map(|p| {
            p.iter()
                .filter_map(|p| {
                    Some(Online {
                        steam: opt(&p["steamId"])?,
                        name: shown(&p["name"]),
                        tag: shown(&p["factionTag"]),
                        node: shown(&p["node"]),
                        joined_ms: num(&p["joinedUnixMs"]),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    players.sort_by(|a, b| {
        a.node
            .cmp(&b.node)
            .then(a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Some(PresenceList {
        state,
        count: num(&value["count"]).unwrap_or(0),
        nodes: value["nodes"]
            .as_array()
            .map(|n| {
                n.iter()
                    .filter_map(|n| Some((opt(&n["node"])?, num(&n["count"])?)))
                    .collect()
            })
            .unwrap_or_default(),
        stale_nodes: value["staleNodes"]
            .as_array()
            .map(|n| n.iter().filter_map(opt).collect())
            .unwrap_or_default(),
        players,
    })
}

impl PresenceList {
    /// "3 players online on 2 servers", "Updating…" (warming after a
    /// Controller restart) or "Unavailable" — never a zero it doesn't know.
    pub fn summary(&self) -> String {
        match self.state.as_str() {
            "available" => {
                let servers = self.nodes.len();
                format!(
                    "{} player{} online on {} server{}",
                    self.count,
                    if self.count == 1 { "" } else { "s" },
                    servers,
                    if servers == 1 { "" } else { "s" }
                )
            }
            "warming" => crate::app::atlas::UPDATING.into(),
            _ => "Unavailable: no server has reported in the last 45 s".into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Mute {
    pub subject: String,
    pub reason: String,
    pub by: String,
    pub created_ms: Option<u64>,
    pub expires_ms: Option<u64>,
}

/// `GET /v1/commands/mutes` (L5 slice D).
pub fn parse_mutes(value: &Value) -> Option<Vec<Mute>> {
    Some(
        value["mutes"]
            .as_array()?
            .iter()
            .filter_map(|m| {
                Some(Mute {
                    subject: opt(&m["subject"])?,
                    reason: shown(&m["reason"]),
                    by: shown(&m["mutedBy"]),
                    created_ms: num(&m["createdUnixMs"]),
                    expires_ms: num(&m["expiresUnixMs"]),
                })
            })
            .collect(),
    )
}

/// The `PUT /v1/commands/mutes/{subject}` body for a duration choice.
pub fn mute_request(reason: &str, duration: &str, now_ms: u64) -> Result<Value, String> {
    let reason = reason.trim();
    if reason.is_empty() {
        return Err("Give a reason; it is kept in the audit log.".into());
    }
    let expires = match duration {
        "1 hour" => Some(now_ms + 3_600_000),
        "1 day" => Some(now_ms + 86_400_000),
        _ => None,
    };
    Ok(match expires {
        // The Controller takes 64-bit times as decimal strings.
        Some(at) => json!({ "reason": reason, "expiresUnixMs": at.to_string() }),
        None => json!({ "reason": reason }),
    })
}

#[derive(Clone, Debug, PartialEq)]
pub struct Known {
    pub steam: String,
    pub name: String,
    pub tag: Option<String>,
    pub rank: Option<String>,
    pub last_seen_node: Option<String>,
    pub updated_ms: Option<u64>,
}

/// `GET /v1/identities?after=&limit=` (L1 F3): one page, and the cursor for
/// the next (`None` on the last page).
pub fn parse_identity_page(value: &Value) -> Option<(Vec<Known>, Option<String>)> {
    let list = value["identities"]
        .as_array()?
        .iter()
        .filter_map(|k| {
            Some(Known {
                steam: opt(&k["steam"])?,
                name: shown(&k["displayName"]),
                tag: opt(&k["factionTag"]).map(|t| clean(&t)),
                rank: opt(&k["factionRank"]),
                last_seen_node: opt(&k["lastSeenNode"]),
                updated_ms: num(&k["updatedUnixMs"]),
            })
        })
        .collect();
    Some((list, opt(&value["next"])))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn factions_parse_sorted_with_relations_in_plain_words() {
        let v = json!({"schema": "heimdall.factions.v1", "changed": true, "sequence": "7",
            "factions": [
                {"id": "f2", "tag": "RED", "name": "Red Fleet", "description": "", "openJoin": false, "revision": "3",
                 "members": [{"steam": "2", "rank": "member", "joinedUnixMs": "5"},
                             {"steam": "1", "rank": "founder", "joinedUnixMs": "1"},
                             {"steam": "3", "rank": "leader"}]},
                {"id": "f1", "tag": "BLU", "name": "Blue Corp", "openJoin": true, "revision": "1",
                 "members": [{"steam": "9", "rank": "founder"}]}],
            "relations": [{"a": "f1", "b": "f2", "state": "war"}]});
        let r = parse_factions(&v).unwrap();
        assert_eq!(r.factions[0].tag, "BLU");
        let red = &r.factions[1];
        assert_eq!(
            red.members
                .iter()
                .map(|m| m.rank.as_str())
                .collect::<Vec<_>>(),
            ["founder", "leader", "member"]
        );
        assert_eq!(red.members[2].joined_ms, Some(5));
        assert_eq!(r.relations_text("f2"), "At war with [BLU]");
        assert_eq!(r.players().len(), 4);
        assert!(parse_factions(&json!({"changed": false})).is_none());
    }

    #[test]
    fn identity_parses_record_and_faction() {
        let v = json!({"schema": "heimdall.identity.v1", "steam": "76561198000000001", "revision": "2",
            "record": {"displayName": "Ada", "reputation": {"SPRT": -1500, "RED": 200},
                       "blockLimits": {"turrets": 20}, "pcu": 50000},
            "faction": {"id": "f2", "tag": "RED", "rank": "leader"},
            "updatedBy": "node:alpha", "updatedUnixMs": "1000"});
        let i = parse_identity(&v).unwrap();
        assert_eq!(i.display_name, "Ada");
        assert_eq!(i.faction_text(), "[RED] · leader");
        assert_eq!(i.reputation_text(), "[RED] +200 · [SPRT] -1500");
        assert_eq!(i.limits_text(), "50000 PCU · turrets 20");
        assert_eq!(i.updated_ms, Some(1000));
        let lone = json!({"steam": "5", "record": {"displayName": "Bo"}, "faction": null});
        assert_eq!(parse_identity(&lone).unwrap().faction_text(), "No faction");
    }

    #[test]
    fn chat_parses_merges_and_keeps_the_newest() {
        let v = json!({"schema": "heimdall.chat.v1", "next": "12",
            "messages": [{"seq": "10", "originNode": "alpha", "author": "1", "authorName": "Ada", "text": "hi", "atUnixMs": "5"},
                         {"seq": 11, "originNode": "beta", "author": "2", "authorName": "Bo", "text": "yo"}]});
        let (messages, next) = parse_chat(&v).unwrap();
        assert_eq!(next, 12);
        let mut shown = vec![messages[0].clone()];
        merge_chat(&mut shown, messages.clone(), 200);
        assert_eq!(shown.iter().map(|m| m.seq).collect::<Vec<_>>(), [10, 11]);
        merge_chat(&mut shown, messages, 1);
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].seq, 11);
        assert_eq!(backlog_cursor(12, 50), 0);
        assert_eq!(backlog_cursor(500, 50), 450);
    }

    #[test]
    fn extensions_and_overrides_round_trip() {
        let catalog = json!({"commands": [], "extensions": [
            {"node": "beta", "name": "ext.grids.list", "plugin": "grids", "level": "player", "effectiveLevel": "admin",
             "disabled": false, "usage": "!grids list", "summary": "List grids", "registeredUnixMs": 1},
            {"node": "alpha", "name": "ext.shop.buy", "plugin": "shop", "level": "player", "effectiveLevel": "player",
             "disabled": true, "usage": "", "summary": ""}]});
        let list = parse_extensions(&catalog).unwrap();
        assert_eq!(list[0].node, "alpha");
        assert_eq!(list[1].chat_form(), "!grids list");
        assert!(parse_extensions(&json!({"commands": []})).is_none());

        let mut o = Overrides::from_settings(
            &json!({"extensions": {"levels": {"ext.grids.list": "admin"}, "disabled": ["ext.shop.buy"]}}),
        );
        o.set_level("ext.grids.list", "player", "player");
        o.set_level("ext.shop.buy", "moderator", "player");
        o.set_disabled("ext.shop.buy", false);
        o.set_disabled("ext.grids.list", true);
        assert_eq!(
            o.body(),
            json!({"levels": {"ext.shop.buy": "moderator"}, "disabled": ["ext.grids.list"]})
        );
    }

    #[test]
    fn presence_list_sorted_with_an_honest_summary() {
        let v = json!({"schema": "heimdall.presence.v1", "state": "available", "count": 3,
            "nodes": [{"node": "node-a", "count": 2}, {"node": "node-b", "count": "1"}], "staleNodes": ["node-c"],
            "players": [{"steamId": "2", "name": "bo", "factionTag": "RED", "joinedUnixMs": 5, "node": "node-a"},
                        {"steamId": "1", "name": "Ada", "factionTag": "", "joinedUnixMs": "4", "node": "node-a"},
                        {"steamId": "3", "name": "Chen", "factionTag": "BLU", "node": "node-b"}]});
        let p = parse_presence(&v).unwrap();
        assert_eq!(
            p.players
                .iter()
                .map(|o| o.name.as_str())
                .collect::<Vec<_>>(),
            ["Ada", "bo", "Chen"]
        );
        assert_eq!(p.summary(), "3 players online on 2 servers");
        assert_eq!(p.stale_nodes, ["node-c"]);
        assert_eq!(p.players[0].joined_ms, Some(4));
        let warming = parse_presence(&json!({"state": "warming"})).unwrap();
        assert_eq!(warming.summary(), crate::app::atlas::UPDATING);
        assert!(parse_presence(&json!({})).is_none());
    }

    #[test]
    fn mutes_parse_and_requests_need_a_reason() {
        let v = json!({"schema": "heimdall.command-mutes.v1", "mutes": [
            {"subject": "76561198000000105", "reason": "spam", "mutedBy": "operator", "requestId": "x",
             "createdUnixMs": "10", "expiresUnixMs": null}]});
        let m = parse_mutes(&v).unwrap();
        assert_eq!(m[0].subject, "76561198000000105");
        assert_eq!(m[0].expires_ms, None);
        assert!(mute_request("  ", "1 hour", 0).is_err());
        assert_eq!(
            mute_request("spam", "1 hour", 1000).unwrap(),
            json!({"reason": "spam", "expiresUnixMs": "3601000"})
        );
        assert_eq!(
            mute_request("spam", "Until unmuted", 1000).unwrap(),
            json!({"reason": "spam"})
        );
    }

    #[test]
    fn identity_pages_parse_with_their_cursor() {
        let v = json!({"schema": "heimdall.identity-page.v1", "next": "76561198000000102",
            "identities": [{"steam": "76561198000000101", "displayName": "Ada", "factionTag": "RED",
                            "factionRank": "founder", "lastSeenNode": "alpha", "updatedUnixMs": 5},
                           {"steam": "76561198000000102", "displayName": "Bo", "factionTag": null,
                            "factionRank": null, "lastSeenNode": null, "updatedUnixMs": "6"}]});
        let (page, next) = parse_identity_page(&v).unwrap();
        assert_eq!(next.as_deref(), Some("76561198000000102"));
        assert_eq!(page[0].tag.as_deref(), Some("RED"));
        assert_eq!(page[1].tag, None);
        assert_eq!(page[1].updated_ms, Some(6));
        let last = json!({"identities": [], "next": null});
        assert_eq!(parse_identity_page(&last).unwrap().1, None);
    }

    #[test]
    fn display_text_loses_bidi_and_zero_width_characters() {
        assert_eq!(
            clean("Ad\u{202E}a\u{200B} V\u{2066}ance\u{FEFF}\u{7}"),
            "Ada Vance"
        );
        let v = json!({"next": 2, "messages": [{"seq": 1, "originNode": "a", "author": "1",
            "authorName": "Ev\u{202E}il", "text": "hi\u{200F}"}]});
        let (m, _) = parse_chat(&v).unwrap();
        assert_eq!(
            (m[0].author_name.as_str(), m[0].text.as_str()),
            ("Evil", "hi")
        );
    }
}
