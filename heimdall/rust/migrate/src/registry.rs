//! Seeds the cluster registry (L1's Controller) with the imported world's
//! players and factions, before any node opens to players.
//!
//! Routes (controller `registry.rs` on master):
//! * `PUT /v1/identities/{steam}`: `{"schema":"heimdall.identity.v1","record":{...}}`
//! * `POST /v1/factions`: `{"requestId","founder","tag","name",...}`; replaying
//!   the same request ID returns the existing faction, so seeding is
//!   idempotent.
//! * `PUT /v1/factions/{id}/members/{steam}`: `{"rank","expectedRevision"}`.
//!
//! Only players with a platform (Steam) ID are seeded. NPC identities and
//! factions with no player member (pirates, economy traders) stay local to
//! every copy, which all share one world lineage.

use crate::save::SaveWorld;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

pub const IDENTITY_SCHEMA: &str = "heimdall.identity.v1";

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IdentitySeed {
    pub steam: String,
    pub body: Value,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FactionSeed {
    pub source_faction_id: String,
    pub request_id: String,
    pub founder: String,
    pub tag: String,
    pub name: String,
    /// Steam ID → rank, founder excluded.
    pub members: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SeedPlan {
    pub identities: Vec<IdentitySeed>,
    pub factions: Vec<FactionSeed>,
    /// What was left out, and why.
    pub skipped: Vec<String>,
}

fn fnv(text: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

fn clip(text: &str, max: usize) -> String {
    text.chars().filter(|c| !c.is_control()).take(max).collect()
}

fn valid_steam(id: &str) -> bool {
    (1..=20).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit()) && id != "0"
}

pub fn seed_plan(world: &SaveWorld) -> SeedPlan {
    let mut plan = SeedPlan::default();
    let mut steam_of: BTreeMap<i64, String> = BTreeMap::new();
    for player in &world.players {
        if !valid_steam(&player.client_id) {
            plan.skipped.push(format!(
                "player {} has no platform ID; not seeded",
                player.name
            ));
            continue;
        }
        if steam_of.contains_key(&player.identity_id) {
            continue;
        }
        steam_of.insert(player.identity_id, player.client_id.clone());
        let mut name = clip(&player.name, 64);
        if name.trim().is_empty() {
            name = format!("Player {}", player.client_id);
        }
        plan.identities.push(IdentitySeed {
            steam: player.client_id.clone(),
            body: json!({
                "schema": IDENTITY_SCHEMA,
                "record": { "displayName": name },
            }),
        });
    }
    for faction in &world.factions {
        let players: Vec<i64> = faction
            .members
            .iter()
            .copied()
            .filter(|id| steam_of.contains_key(id))
            .collect();
        if players.is_empty() {
            plan.skipped.push(format!(
                "faction {} [{}] has no player members; it stays local",
                faction.name, faction.tag
            ));
            continue;
        }
        let tag = clip(faction.tag.trim(), 8);
        let name = clip(faction.name.trim(), 64);
        if tag.is_empty() || name.is_empty() {
            plan.skipped.push(format!(
                "faction {} has no tag or name; not seeded",
                faction.faction_id
            ));
            continue;
        }
        let founder = players
            .iter()
            .find(|id| faction.founders.contains(id))
            .or_else(|| players.iter().find(|id| faction.leaders.contains(id)))
            .or(players.first())
            .copied()
            .expect("players is not empty");
        let members = players
            .iter()
            .filter(|id| **id != founder)
            .map(|id| {
                let rank = if faction.leaders.contains(id) {
                    "leader"
                } else {
                    "member"
                };
                (steam_of[id].clone(), rank.to_string())
            })
            .collect();
        plan.factions.push(FactionSeed {
            source_faction_id: faction.faction_id.to_string(),
            request_id: format!(
                "{:016x}{:016x}",
                faction.faction_id as u64,
                fnv(&world.session_name)
            ),
            founder: steam_of[&founder].clone(),
            tag,
            name,
            members,
        });
    }
    plan
}

// ---------------------------------------------------------------- HTTP client

#[derive(Clone, Debug, Serialize)]
pub struct HttpReply {
    pub status: u16,
    pub body: Value,
}

/// One HTTP/1.1 request to a loopback Controller (`addr` is `127.0.0.1:port`).
pub fn http(
    addr: &str,
    token: &str,
    method: &str,
    path: &str,
    body: Option<&Value>,
) -> Result<HttpReply, String> {
    let mut stream = TcpStream::connect(addr).map_err(|e| format!("connect {addr}: {e}"))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
    let payload = body.map(Value::to_string).unwrap_or_default();
    let mut request = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\nAccept: application/json\r\nConnection: close\r\nContent-Length: {}\r\n",
        payload.len()
    );
    if body.is_some() {
        request.push_str("Content-Type: application/json\r\n");
    }
    request.push_str("\r\n");
    request.push_str(&payload);
    stream
        .write_all(request.as_bytes())
        .map_err(|e| format!("send {method} {path}: {e}"))?;
    let mut raw = Vec::new();
    stream
        .read_to_end(&mut raw)
        .map_err(|e| format!("read {method} {path}: {e}"))?;
    parse_reply(&raw).ok_or_else(|| format!("{method} {path}: malformed HTTP reply"))
}

fn parse_reply(raw: &[u8]) -> Option<HttpReply> {
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = std::str::from_utf8(&raw[..split]).ok()?;
    let mut body = raw[split + 4..].to_vec();
    let status: u16 = head.split_whitespace().nth(1)?.parse().ok()?;
    let chunked = head.lines().any(|line| {
        let line = line.to_ascii_lowercase();
        line.starts_with("transfer-encoding:") && line.contains("chunked")
    });
    if chunked {
        body = dechunk(&body)?;
    }
    let body = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&body).into_owned()))
    };
    Some(HttpReply { status, body })
}

fn dechunk(mut data: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let line_end = data.windows(2).position(|w| w == b"\r\n")?;
        let size_text = std::str::from_utf8(&data[..line_end]).ok()?;
        let size = usize::from_str_radix(size_text.split(';').next()?.trim(), 16).ok()?;
        data = &data[line_end + 2..];
        if size == 0 {
            return Some(out);
        }
        out.extend_from_slice(data.get(..size)?);
        data = data.get(size + 2..)?;
    }
}

// ------------------------------------------------------------------ seeding

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SeedOutcome {
    pub identities_ok: usize,
    pub factions: Vec<FactionOutcome>,
    pub errors: Vec<String>,
    pub ok: bool,
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FactionOutcome {
    pub tag: String,
    pub registry_id: Option<String>,
    pub revision: Option<String>,
    pub replayed: bool,
    pub members_ok: usize,
}

fn text(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

pub fn run_seed(plan: &SeedPlan, addr: &str, token: &str) -> SeedOutcome {
    let mut outcome = SeedOutcome::default();
    for identity in &plan.identities {
        match http(
            addr,
            token,
            "PUT",
            &format!("/v1/identities/{}", identity.steam),
            Some(&identity.body),
        ) {
            Ok(reply) if reply.status == 200 => outcome.identities_ok += 1,
            Ok(reply) => outcome.errors.push(format!(
                "identity {}: HTTP {} {}",
                identity.steam, reply.status, reply.body
            )),
            Err(error) => outcome.errors.push(error),
        }
    }
    for faction in &plan.factions {
        let mut result = FactionOutcome {
            tag: faction.tag.clone(),
            ..FactionOutcome::default()
        };
        let body = json!({
            "requestId": faction.request_id,
            "founder": faction.founder,
            "tag": faction.tag,
            "name": faction.name,
        });
        match http(addr, token, "POST", "/v1/factions", Some(&body)) {
            Ok(reply) if reply.status == 200 || reply.status == 201 => {
                result.replayed = reply.status == 200;
                result.registry_id = reply.body.pointer("/faction/id").and_then(text);
                result.revision = reply.body.pointer("/faction/revision").and_then(text);
            }
            Ok(reply) => outcome.errors.push(format!(
                "faction {}: HTTP {} {}",
                faction.tag, reply.status, reply.body
            )),
            Err(error) => outcome.errors.push(error),
        }
        if let (Some(id), Some(mut revision)) =
            (result.registry_id.clone(), result.revision.clone())
        {
            for (steam, rank) in &faction.members {
                let body = json!({ "rank": rank, "expectedRevision": revision });
                match http(
                    addr,
                    token,
                    "PUT",
                    &format!("/v1/factions/{id}/members/{steam}"),
                    Some(&body),
                ) {
                    Ok(reply) if reply.status == 200 || reply.status == 201 => {
                        result.members_ok += 1;
                        if let Some(next) = reply
                            .body
                            .pointer("/faction/revision")
                            .or_else(|| reply.body.get("revision"))
                            .and_then(text)
                        {
                            revision = next;
                        }
                    }
                    Ok(reply) => outcome.errors.push(format!(
                        "faction {} member {steam}: HTTP {} {}",
                        faction.tag, reply.status, reply.body
                    )),
                    Err(error) => outcome.errors.push(error),
                }
            }
        }
        outcome.factions.push(result);
    }
    outcome.ok = outcome.errors.is_empty()
        && outcome.identities_ok == plan.identities.len()
        && outcome
            .factions
            .iter()
            .zip(&plan.factions)
            .all(|(done, seed)| {
                done.registry_id.is_some() && done.members_ok == seed.members.len()
            });
    outcome
}
