//! L1-11: the restart lobby.
//!
//! While a node restarts (planned, after the supervisor's countdown) or
//! recovers from a crash, its players wait on a lobby node and come back when
//! it is ready. Only the **connection** moves: the client is told to join
//! another server through the F0 redirect (client mod channel 18514,
//! `HeimdallMoveMessage`). No character is written, moved or copied by
//! anything here, so nothing can be lost or duplicated: the home node saves
//! the character where it stands and the player spawns there again.
//!
//! The flow:
//! 1. The supervisor reports `draining` when its countdown reaches 0, before
//!    the save. Every player on that node's presence list gets a hold and a
//!    move-to-lobby order. The home node's plugin collects its orders
//!    (`GET /v1/lobby/orders`), sends each move and acknowledges it. The
//!    supervisor waits for `GET /v1/lobby/nodes/{node}/drain` to say `done`
//!    (at most [`DRAIN_WAIT_SECONDS`]), then saves and stops.
//! 2. On the lobby, the lobby node's plugin shows each held player the notice
//!    from its orders ("Your server is restarting ...").
//! 3. The supervisor reports `ready` (its readiness signal, not a timer).
//!    Each held player who is on the lobby gets a move-home order, which the
//!    lobby node's plugin sends.
//! 4. A hold older than the owner's timeout (default 15 min) while home is not
//!    ready becomes `timed-out`: the player stays, the notice says so, and an
//!    operator alert is raised. A node reported `down` (no restart coming)
//!    makes its holds `home-unavailable`, with an alert.
//! 5. Crash: the supervisor reports `crashed`. Those players' sessions already
//!    dropped, so the server cannot reach them. Each one on the node's last
//!    presence list gets a hold; if they join the lobby before home is back
//!    they are sent home when it is ready. If they rejoin home directly, the
//!    hold is closed.
//!
//! State is in memory (no schema change): after a Controller restart there are
//! no holds, and held players stay on the lobby, where they can rejoin by
//! hand. The settings live in `lobby-settings.json` beside the database.
//! Everything is behind `--player-transfer`.

use crate::bridge::{Gate, Principal, Refusal};
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path as UrlPath, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use heimdall_authority::NodeId;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const SCHEMA: &str = "heimdall.lobby.v1";
pub const SETTINGS_SCHEMA: &str = "heimdall.lobby-settings.v1";
pub const ORDERS_SCHEMA: &str = "heimdall.lobby-orders.v1";
pub const ACK_SCHEMA: &str = "heimdall.lobby-ack.v1";
pub const LIFECYCLE_SCHEMA: &str = "heimdall.lobby-lifecycle.v1";
pub const SETTINGS_FILE: &str = "lobby-settings.json";

pub const DEFAULT_TIMEOUT_SECONDS: u64 = 900;
pub const MIN_TIMEOUT_SECONDS: u64 = 60;
pub const MAX_TIMEOUT_SECONDS: u64 = 7200;
/// The most a supervisor waits for the moves to go out before it saves.
pub const DRAIN_WAIT_SECONDS: u64 = 20;
/// A move order not acknowledged by then counts as unconfirmed.
pub const ACK_GRACE_MS: i64 = 30_000;
/// After a move home was sent, how long the player has to show up at home.
pub const RETURN_GRACE_MS: i64 = 300_000;
/// After a move home failed to send, wait this long before trying again.
pub const RETRY_MS: i64 = 10_000;
pub const MAX_RETURN_ATTEMPTS: u32 = 3;
pub const MAX_HOLDS: usize = 2048;
pub const MAX_ALERTS: usize = 100;
pub const MAX_RECENT: usize = 200;
pub const MAX_ADDRESSES: usize = 256;
pub const MAX_ACKS: usize = 512;
/// Same rule as the client mod's `HeimdallMoveMessage.MaxAddressLength`.
pub const MAX_ADDRESS_CHARS: usize = 255;
pub const SETTINGS_BODY_LIMIT: usize = 64 * 1024;
pub const ACK_BODY_LIMIT: usize = 64 * 1024;
pub const LIFECYCLE_BODY_LIMIT: usize = 4 * 1024;
const TICK_EVERY: Duration = Duration::from_secs(2);

// ---- settings ---------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Settings {
    pub schema: String,
    pub enabled: bool,
    #[serde(default)]
    pub lobby_node: String,
    #[serde(default = "default_timeout")]
    pub timeout_seconds: u64,
    #[serde(default)]
    pub addresses: BTreeMap<String, String>,
}

fn default_timeout() -> u64 {
    DEFAULT_TIMEOUT_SECONDS
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            schema: SETTINGS_SCHEMA.into(),
            enabled: false,
            lobby_node: String::new(),
            timeout_seconds: DEFAULT_TIMEOUT_SECONDS,
            addresses: BTreeMap::new(),
        }
    }
}

impl Settings {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.schema != SETTINGS_SCHEMA {
            return Err("invalid-lobby-settings");
        }
        if !(MIN_TIMEOUT_SECONDS..=MAX_TIMEOUT_SECONDS).contains(&self.timeout_seconds) {
            return Err("timeout-out-of-range");
        }
        if self.addresses.len() > MAX_ADDRESSES {
            return Err("too-many-addresses");
        }
        for (node, address) in &self.addresses {
            if NodeId::new(node).is_none() {
                return Err("invalid-node");
            }
            if !valid_address(address) {
                return Err("invalid-address");
            }
        }
        if !self.lobby_node.is_empty() && NodeId::new(&self.lobby_node).is_none() {
            return Err("invalid-node");
        }
        // The lobby node's address may also come from its enrollment (L1-17);
        // `Lobby::check_settings` checks that when the operator saves.
        if self.enabled && self.lobby_node.is_empty() {
            return Err("lobby-node-unknown-address");
        }
        Ok(())
    }

    pub fn to_json(&self) -> Value {
        json!({
            "schema": SETTINGS_SCHEMA,
            "enabled": self.enabled,
            "lobbyNode": self.lobby_node,
            "timeoutSeconds": self.timeout_seconds,
            "addresses": self.addresses,
        })
    }
}

/// `host:port` as the client mod accepts it (`HeimdallMoveMessage.ValidAddress`):
/// letters, digits, `.`, `-`, `:`, `[`, `]`; an IPv6 host in brackets; a
/// port of 1-65535 in at most five digits.
pub fn valid_address(address: &str) -> bool {
    if address.is_empty() || address.len() > MAX_ADDRESS_CHARS {
        return false;
    }
    if !address
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'[' | b']'))
    {
        return false;
    }
    let Some(colon) = address.rfind(':') else {
        return false;
    };
    if colon == 0 || colon == address.len() - 1 {
        return false;
    }
    let (host, port) = (&address[..colon], &address[colon + 1..]);
    if host.contains(':') && !(host.starts_with('[') && host.ends_with(']') && host.len() > 2) {
        return false;
    }
    port.len() <= 5
        && port
            .parse::<u32>()
            .is_ok_and(|port| (1..=65535).contains(&port))
}

pub fn load_settings(path: &Path) -> Settings {
    let Ok(bytes) = std::fs::read(path) else {
        return Settings::default();
    };
    match serde_json::from_slice::<Settings>(&bytes) {
        Ok(settings) if settings.validate().is_ok() => settings,
        _ => {
            eprintln!(
                "warning=lobby-settings-invalid path={} (lobby off until saved again)",
                path.display()
            );
            Settings::default()
        }
    }
}

pub fn save_settings(path: &Path, settings: &Settings) -> std::io::Result<()> {
    let text = serde_json::to_vec_pretty(&settings.to_json())?;
    let temporary = path.with_extension("json.tmp");
    std::fs::write(&temporary, text)?;
    std::fs::rename(&temporary, path)
}

// ---- state machine ----------------------------------------------------------

/// What the supervisor last said about a node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Ready (also the assumed phase of a node never reported).
    Up,
    /// Countdown over: moving players out, then save and stop.
    Draining,
    /// Stopped or loading; a restart is on its way.
    Restarting,
    /// Exited unexpectedly or killed by the watchdog; a restart is pending.
    Crashed,
    /// Stopped with no restart coming (operator stop, or retries exhausted).
    Down,
}

impl Phase {
    pub fn as_str(self) -> &'static str {
        match self {
            Phase::Up => "up",
            Phase::Draining => "draining",
            Phase::Restarting => "restarting",
            Phase::Crashed => "crashed",
            Phase::Down => "down",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    Draining,
    Restarting,
    Ready,
    Crashed,
    Down,
}

impl Event {
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "draining" => Event::Draining,
            "restarting" => Event::Restarting,
            "ready" => Event::Ready,
            "crashed" => Event::Crashed,
            "down" => Event::Down,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HoldState {
    /// A move to the lobby is being sent from home.
    Leaving,
    /// On (or on the way to) the lobby, waiting for home.
    Held,
    /// A move home was sent (or is being sent) from the lobby.
    Returning,
    /// Waited longer than the timeout; still held, operator alerted.
    TimedOut,
    /// Home is down with no restart coming, or cannot be reached.
    HomeUnavailable,
}

impl HoldState {
    pub fn as_str(self) -> &'static str {
        match self {
            HoldState::Leaving => "leaving",
            HoldState::Held => "held",
            HoldState::Returning => "returning",
            HoldState::TimedOut => "timed-out",
            HoldState::HomeUnavailable => "home-unavailable",
        }
    }

    fn waiting(self) -> bool {
        matches!(
            self,
            HoldState::Held | HoldState::TimedOut | HoldState::HomeUnavailable
        )
    }
}

#[derive(Clone, Debug)]
pub struct Hold {
    pub steam: u64,
    pub home: String,
    pub since_ms: i64,
    pub state: HoldState,
    /// Seen on the lobby's presence list.
    pub arrived: bool,
    /// Made from a crash: the player was never sent anywhere.
    pub crashed: bool,
    pub order: Option<u64>,
    /// When the last move home was sent.
    pub sent_ms: i64,
    pub attempts: u32,
    pub retry_at_ms: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OrderKind {
    ToLobby,
    Home,
}

#[derive(Clone, Debug)]
pub struct Order {
    pub id: u64,
    /// The node whose plugin sends it.
    pub node: String,
    pub steam: u64,
    pub address: String,
    pub kind: OrderKind,
    pub issued_ms: i64,
}

#[derive(Clone, Debug, Default)]
struct Drain {
    started_ms: i64,
    total: usize,
    sent: usize,
    failed: usize,
    unconfirmed: usize,
}

#[derive(Clone, Debug)]
pub struct Alert {
    pub code: &'static str,
    pub node: String,
    pub at_ms: i64,
    pub text: String,
}

/// Why a hold ended.
#[derive(Clone, Debug)]
pub struct Closed {
    pub steam: u64,
    pub home: String,
    pub outcome: &'static str,
    pub at_ms: i64,
}

/// Who is online where: each fresh node's Steam IDs (from presence).
pub type Roster = BTreeMap<String, BTreeSet<u64>>;

/// L1-17: what happens to a player who joined a node that isn't their home.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StrayAction {
    /// Redirect the client to the home node's address.
    Home,
    /// Home is down: redirect to the lobby, which sends them home when ready.
    Lobby,
    /// Nowhere to send them: they stay, with a chat message.
    Stay,
    /// L9-02 #1: sent home or to the lobby, but still connected when the
    /// grace ended (a client without the mod): disconnected by the node.
    Disconnected,
}

impl StrayAction {
    pub fn as_str(self) -> &'static str {
        match self {
            StrayAction::Home => "home",
            StrayAction::Lobby => "lobby",
            StrayAction::Stay => "stay",
            StrayAction::Disconnected => "disconnected",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StrayDecision {
    pub action: StrayAction,
    /// Where to send the client (`Home`, `Lobby`).
    pub address: Option<String>,
    /// Why, in one stable word.
    pub reason: &'static str,
    /// What the player is told in chat.
    pub notice: String,
}

/// One audited redirect decision.
#[derive(Clone, Debug)]
pub struct Redirect {
    pub steam: u64,
    pub node: String,
    pub home: String,
    pub action: StrayAction,
    pub reason: &'static str,
    pub address: Option<String>,
    pub at_ms: i64,
}

pub struct Lobby {
    settings: Settings,
    phases: BTreeMap<String, (Phase, i64)>,
    holds: BTreeMap<u64, Hold>,
    orders: BTreeMap<u64, Order>,
    next_order: u64,
    drains: BTreeMap<String, Drain>,
    alerts: VecDeque<Alert>,
    recent: VecDeque<Closed>,
    /// Nodes whose current outage already raised a timeout alert.
    timeout_alerted: BTreeSet<String>,
    /// L1-17: the latest home-redirect decisions (the audit, newest last).
    redirects: VecDeque<Redirect>,
    /// L1-17: join addresses the supervisor sent at enrollment (node →
    /// (address, only the LAN guess)). The settings' `addresses` override.
    joins: BTreeMap<String, (String, bool)>,
}

impl Lobby {
    pub fn new(settings: Settings) -> Self {
        Self {
            settings,
            phases: BTreeMap::new(),
            holds: BTreeMap::new(),
            orders: BTreeMap::new(),
            next_order: 1,
            drains: BTreeMap::new(),
            alerts: VecDeque::new(),
            recent: VecDeque::new(),
            timeout_alerted: BTreeSet::new(),
            redirects: VecDeque::new(),
            joins: BTreeMap::new(),
        }
    }

    /// L1-17: a player whose home is `home` joined `node` and already had
    /// `count` older characters there (from before their row). They are
    /// never deleted automatically; the operator is alerted to merge or
    /// remove them. One alert per player and node a minute.
    pub fn kept_characters(&mut self, node: &str, steam: u64, home: &str, count: u32, now: i64) {
        let text = format!(
            "Player {steam} (home {home}) joined {node} and has {count} older character(s) there. They were kept; check and remove them by hand if they duplicate the player's items."
        );
        if self.alerts.iter().any(|a| {
            a.code == "stray-characters-kept"
                && a.node == node
                && a.text == text
                && now - a.at_ms < 60_000
        }) {
            return;
        }
        if self.alerts.len() == MAX_ALERTS {
            self.alerts.pop_front();
        }
        self.alerts.push_back(Alert {
            code: "stray-characters-kept",
            node: node.to_owned(),
            at_ms: now,
            text,
        });
    }

    /// Settings the operator saves: valid on their own, and, when enabled,
    /// the lobby node has a join address, either in the settings or from
    /// its enrollment (L1-17). Refused `lobby-node-unknown-address` only when
    /// neither exists (the node hasn't enrolled yet).
    pub fn check_settings(&self, settings: &Settings) -> Result<(), &'static str> {
        settings.validate()?;
        if settings.enabled
            && !settings.addresses.contains_key(&settings.lobby_node)
            && !self.joins.contains_key(&settings.lobby_node)
        {
            return Err("lobby-node-unknown-address");
        }
        Ok(())
    }

    /// L9-02 #1: `node` disconnected `steam`, who ignored the move home and
    /// was still connected when the grace ended. Audited with the decisions.
    pub fn record_disconnect(&mut self, node: &str, steam: u64, home: &str, now: i64) {
        if self.redirects.len() == MAX_RECENT {
            self.redirects.pop_front();
        }
        self.redirects.push_back(Redirect {
            steam,
            node: node.to_owned(),
            home: home.to_owned(),
            action: StrayAction::Disconnected,
            reason: "ignored-move",
            address: self.address_of(home).cloned(),
            at_ms: now,
        });
    }

    /// L1-17: the supervisor's join address for `node`, from its enrollment.
    pub fn set_join_address(&mut self, node: &str, address: String, guessed: bool) {
        if self.joins.len() < MAX_ADDRESSES || self.joins.contains_key(node) {
            self.joins.insert(node.to_owned(), (address, guessed));
        }
    }

    /// Where players join `node`: the operator's settings first, then the
    /// address the supervisor sent at enrollment.
    pub fn address_of(&self, node: &str) -> Option<&String> {
        self.settings
            .addresses
            .get(node)
            .or_else(|| self.joins.get(node).map(|(address, _)| address))
    }

    /// Every node's effective join address and where it came from.
    pub fn join_addresses_json(&self) -> Value {
        let mut out = serde_json::Map::new();
        for (node, (address, guessed)) in &self.joins {
            out.insert(
                node.clone(),
                json!({"address": address, "source": if *guessed { "lan" } else { "public_host" }}),
            );
        }
        for (node, address) in &self.settings.addresses {
            out.insert(
                node.clone(),
                json!({"address": address, "source": "settings"}),
            );
        }
        Value::Object(out)
    }

    pub fn redirects(&self) -> impl Iterator<Item = &Redirect> {
        self.redirects.iter()
    }

    /// L1-17: `steam` joined `node`, but their row (and character) belongs to
    /// `home`. `home_bound` says whether `home` has a current enrollment (a
    /// running boot). Decides where the client goes, records the decision in
    /// the audit, and, when the lobby takes them, holds them there so the
    /// ordinary lobby tick sends them home once it is ready.
    pub fn stray(
        &mut self,
        node: &str,
        steam: u64,
        home: &str,
        home_bound: bool,
        now: i64,
    ) -> StrayDecision {
        let lobby = self.settings.lobby_node.clone();
        let home_up = home_bound && self.phase(home) == Phase::Up;
        let decision = if home_up {
            match self.address_of(home) {
                Some(address) => StrayDecision {
                    action: StrayAction::Home,
                    address: Some(address.clone()),
                    reason: "home-up",
                    notice: format!("Your character is on {home}. Moving you there..."),
                },
                None => {
                    self.alert(
                        "home-address-missing",
                        home,
                        format!("A player of {home} joined {node}, but the lobby settings have no join address for {home}."),
                        now,
                    );
                    StrayDecision {
                        action: StrayAction::Stay,
                        address: None,
                        reason: "home-address-missing",
                        notice: format!(
                            "Your character is on {home}, but this server can't send you there. Please join {home} directly."
                        ),
                    }
                }
            }
        } else if self.active() && home != lobby {
            if !self.holds.contains_key(&steam) && self.holds.len() < MAX_HOLDS {
                self.holds.insert(
                    steam,
                    Hold {
                        steam,
                        home: home.to_owned(),
                        since_ms: now,
                        state: HoldState::Held,
                        arrived: false,
                        crashed: true,
                        order: None,
                        sent_ms: 0,
                        attempts: 0,
                        retry_at_ms: 0,
                    },
                );
            }
            if node == lobby {
                StrayDecision {
                    action: StrayAction::Stay,
                    address: None,
                    reason: "home-down-waiting-in-lobby",
                    notice: format!(
                        "Your character is on {home}, which is offline. Wait here; you'll be sent there when it's back."
                    ),
                }
            } else {
                StrayDecision {
                    action: StrayAction::Lobby,
                    address: self.lobby_address().cloned(),
                    reason: "home-down",
                    notice: format!(
                        "Your character is on {home}, which is offline. Moving you to the lobby until it's back..."
                    ),
                }
            }
        } else {
            StrayDecision {
                action: StrayAction::Stay,
                address: None,
                reason: "home-down",
                notice: format!(
                    "Your character is on {home}, which is offline. You can stay here; your character is safe on {home}."
                ),
            }
        };
        if self.redirects.len() == MAX_RECENT {
            self.redirects.pop_front();
        }
        self.redirects.push_back(Redirect {
            steam,
            node: node.to_owned(),
            home: home.to_owned(),
            action: decision.action,
            reason: decision.reason,
            address: decision.address.clone(),
            at_ms: now,
        });
        decision
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    pub fn set_settings(&mut self, settings: Settings) {
        self.settings = settings;
    }

    /// On, with a lobby node that has an address.
    pub fn active(&self) -> bool {
        self.settings.enabled && self.lobby_address().is_some()
    }

    fn lobby_address(&self) -> Option<&String> {
        if self.settings.lobby_node.is_empty() {
            return None;
        }
        self.address_of(&self.settings.lobby_node)
    }

    pub fn phase(&self, node: &str) -> Phase {
        self.phases.get(node).map_or(Phase::Up, |(phase, _)| *phase)
    }

    pub fn hold(&self, steam: u64) -> Option<&Hold> {
        self.holds.get(&steam)
    }

    pub fn holds(&self) -> impl Iterator<Item = &Hold> {
        self.holds.values()
    }

    pub fn alerts(&self) -> impl Iterator<Item = &Alert> {
        self.alerts.iter()
    }

    pub fn recent(&self) -> impl Iterator<Item = &Closed> {
        self.recent.iter()
    }

    fn alert(&mut self, code: &'static str, node: &str, text: String, now: i64) {
        if self
            .alerts
            .iter()
            .any(|a| a.code == code && a.node == node && now - a.at_ms < 60_000)
        {
            return;
        }
        if self.alerts.len() == MAX_ALERTS {
            self.alerts.pop_front();
        }
        self.alerts.push_back(Alert {
            code,
            node: node.to_owned(),
            at_ms: now,
            text,
        });
    }

    fn close(&mut self, steam: u64, outcome: &'static str, now: i64) {
        if let Some(hold) = self.holds.remove(&steam) {
            if let Some(order) = hold.order {
                self.orders.remove(&order);
            }
            if self.recent.len() == MAX_RECENT {
                self.recent.pop_front();
            }
            self.recent.push_back(Closed {
                steam,
                home: hold.home,
                outcome,
                at_ms: now,
            });
        }
    }

    fn issue(&mut self, node: &str, steam: u64, address: String, kind: OrderKind, now: i64) -> u64 {
        let id = self.next_order;
        self.next_order += 1;
        self.orders.insert(
            id,
            Order {
                id,
                node: node.to_owned(),
                steam,
                address,
                kind,
                issued_ms: now,
            },
        );
        id
    }

    /// A supervisor event. Returns the reply body for the supervisor.
    pub fn lifecycle(&mut self, node: &str, event: Event, roster: &Roster, now: i64) -> Value {
        let lobby = self.settings.lobby_node.clone();
        let phase = match event {
            Event::Draining => Phase::Draining,
            Event::Restarting => Phase::Restarting,
            Event::Ready => Phase::Up,
            Event::Crashed => Phase::Crashed,
            Event::Down => Phase::Down,
        };
        let changed = self.phase(node) != phase;
        if changed || !self.phases.contains_key(node) {
            self.phases.insert(node.to_owned(), (phase, now));
        }
        let mut players = 0usize;
        let mut note = "ok";
        match event {
            Event::Draining if !self.active() => note = "disabled",
            Event::Draining if node == lobby => note = "is-lobby",
            Event::Draining if !roster.contains_key(&lobby) || self.phase(&lobby) != Phase::Up => {
                note = "lobby-unavailable";
                self.alert(
                    "lobby-unavailable",
                    &lobby,
                    format!(
                        "{node} is restarting, but the lobby node {lobby} is not online, so its players were not moved."
                    ),
                    now,
                );
            }
            Event::Draining => {
                let address = self.lobby_address().cloned().unwrap_or_default();
                // A second restart: a move home not sent yet is called off.
                let mut cancel = Vec::new();
                for hold in self.holds.values_mut() {
                    if hold.home == node && hold.state == HoldState::Returning {
                        if let Some(order) = hold.order.take() {
                            cancel.push(order);
                        }
                        hold.state = HoldState::Held;
                        hold.since_ms = now;
                    }
                }
                for order in cancel {
                    self.orders.remove(&order);
                }
                let online: Vec<u64> = roster
                    .get(node)
                    .map(|set| set.iter().copied().collect())
                    .unwrap_or_default();
                for steam in online {
                    if let Some(hold) = self.holds.get(&steam)
                        && hold.state == HoldState::Leaving
                        && hold.order.is_some()
                    {
                        continue;
                    }
                    if !self.holds.contains_key(&steam) && self.holds.len() >= MAX_HOLDS {
                        self.alert(
                            "lobby-full",
                            node,
                            format!("The lobby holds {MAX_HOLDS} players; the rest of {node} were not moved."),
                            now,
                        );
                        break;
                    }
                    if let Some(old) = self.holds.get(&steam).and_then(|hold| hold.order) {
                        self.orders.remove(&old);
                    }
                    let order = self.issue(node, steam, address.clone(), OrderKind::ToLobby, now);
                    self.holds.insert(
                        steam,
                        Hold {
                            steam,
                            home: node.to_owned(),
                            since_ms: now,
                            state: HoldState::Leaving,
                            arrived: false,
                            crashed: false,
                            order: Some(order),
                            sent_ms: 0,
                            attempts: 0,
                            retry_at_ms: 0,
                        },
                    );
                    players += 1;
                }
                self.drains.insert(
                    node.to_owned(),
                    Drain {
                        started_ms: now,
                        total: players,
                        ..Drain::default()
                    },
                );
                self.timeout_alerted.remove(node);
            }
            Event::Crashed => {
                // Moves still waiting on the crashed node will never go out.
                let stuck: Vec<u64> = self
                    .orders
                    .values()
                    .filter(|order| order.node == node)
                    .map(|order| order.id)
                    .collect();
                for id in stuck {
                    if let Some(order) = self.orders.remove(&id)
                        && let Some(hold) = self.holds.get_mut(&order.steam)
                    {
                        hold.order = None;
                        if matches!(hold.state, HoldState::Leaving | HoldState::Returning) {
                            hold.state = HoldState::Held;
                        }
                    }
                }
                if self.active() && node != lobby {
                    let online: Vec<u64> = roster
                        .get(node)
                        .map(|set| set.iter().copied().collect())
                        .unwrap_or_default();
                    for steam in online {
                        if self.holds.contains_key(&steam) || self.holds.len() >= MAX_HOLDS {
                            continue;
                        }
                        self.holds.insert(
                            steam,
                            Hold {
                                steam,
                                home: node.to_owned(),
                                since_ms: now,
                                state: HoldState::Held,
                                arrived: false,
                                crashed: true,
                                order: None,
                                sent_ms: 0,
                                attempts: 0,
                                retry_at_ms: 0,
                            },
                        );
                        players += 1;
                    }
                    self.alert(
                        "home-crashed",
                        node,
                        format!(
                            "{node} crashed; {players} players were disconnected. Players who join the lobby are sent back when it is ready."
                        ),
                        now,
                    );
                }
            }
            Event::Down => {
                let mut any = false;
                for hold in self.holds.values_mut() {
                    if hold.home == node && hold.state != HoldState::Leaving {
                        hold.state = HoldState::HomeUnavailable;
                        any = true;
                    }
                }
                if any {
                    self.alert(
                        "home-unavailable",
                        node,
                        format!("{node} stopped with no restart coming; its players are waiting in the lobby."),
                        now,
                    );
                }
            }
            Event::Ready => {
                self.timeout_alerted.remove(node);
                for hold in self.holds.values_mut() {
                    if hold.home == node && hold.state.waiting() {
                        hold.state = HoldState::Held;
                        hold.attempts = 0;
                        hold.retry_at_ms = 0;
                    }
                }
            }
            Event::Restarting => {}
        }
        self.tick(roster, now);
        json!({
            "schema": LIFECYCLE_SCHEMA,
            "node": node,
            "phase": self.phase(node).as_str(),
            "lobby": note,
            "players": players,
            "waitSeconds": if event == Event::Draining && players > 0 { DRAIN_WAIT_SECONDS } else { 0 },
        })
    }

    /// The moves `node`'s plugin must send now.
    pub fn orders_for(&self, node: &str) -> Vec<&Order> {
        self.orders
            .values()
            .filter(|order| order.node == node)
            .collect()
    }

    /// The plugin reports one order as sent (or not). Unknown orders and
    /// another node's orders are ignored (`false`).
    pub fn ack(&mut self, node: &str, id: u64, sent: bool, now: i64) -> bool {
        match self.orders.get(&id) {
            Some(order) if order.node == node => {}
            _ => return false,
        }
        let order = self.orders.remove(&id).expect("checked above");
        let Some(hold) = self.holds.get_mut(&order.steam) else {
            return true;
        };
        if hold.order != Some(id) {
            return true;
        }
        hold.order = None;
        match order.kind {
            OrderKind::ToLobby => {
                if let Some(drain) = self.drains.get_mut(&hold.home) {
                    if sent {
                        drain.sent += 1;
                    } else {
                        drain.failed += 1;
                    }
                }
                if sent {
                    hold.state = HoldState::Held;
                } else {
                    let home = hold.home.clone();
                    self.close(order.steam, "move-failed", now);
                    self.alert(
                        "move-failed",
                        &home,
                        format!("{home} could not send a player to the lobby; they get the normal restart."),
                        now,
                    );
                }
            }
            OrderKind::Home => {
                if sent {
                    hold.sent_ms = now;
                } else {
                    hold.attempts += 1;
                    hold.retry_at_ms = now + RETRY_MS;
                    if hold.attempts >= MAX_RETURN_ATTEMPTS {
                        hold.state = HoldState::HomeUnavailable;
                        let home = hold.home.clone();
                        self.alert(
                            "move-failed",
                            &home,
                            format!("The lobby could not send players back to {home}; they are still in the lobby."),
                            now,
                        );
                    } else {
                        hold.state = HoldState::Held;
                    }
                }
            }
        }
        true
    }

    pub fn drain_status(&self, node: &str) -> Value {
        let pending = self
            .orders
            .values()
            .filter(|order| order.node == node && order.kind == OrderKind::ToLobby)
            .count();
        let drain = self.drains.get(node).cloned().unwrap_or_default();
        json!({
            "schema": LIFECYCLE_SCHEMA,
            "node": node,
            "phase": self.phase(node).as_str(),
            "total": drain.total,
            "sent": drain.sent,
            "failed": drain.failed,
            "unconfirmed": drain.unconfirmed,
            "pending": pending,
            "startedUnixMs": drain.started_ms,
            "done": pending == 0,
        })
    }

    /// Advance every hold against who is online now.
    pub fn tick(&mut self, roster: &Roster, now: i64) {
        let lobby = self.settings.lobby_node.clone();
        let empty = BTreeSet::new();
        let on_lobby = roster.get(&lobby).unwrap_or(&empty);
        let timeout_ms = i64::try_from(self.settings.timeout_seconds)
            .unwrap_or(i64::MAX / 1000)
            .saturating_mul(1000);
        let mut closing: Vec<(u64, &'static str)> = Vec::new();
        let mut timed_out: BTreeSet<String> = BTreeSet::new();
        let mut missing_address: BTreeSet<String> = BTreeSet::new();
        let mut issue: Vec<(u64, String)> = Vec::new();
        let phases = self.phases.clone();
        let phase_of = |node: &str| phases.get(node).map_or((Phase::Up, 0), |entry| *entry);
        for hold in self.holds.values_mut() {
            let (home_phase, home_since) = phase_of(&hold.home);
            let home_up = home_phase == Phase::Up;
            let at_lobby = on_lobby.contains(&hold.steam);
            let at_home = home_up
                && roster
                    .get(&hold.home)
                    .is_some_and(|set| set.contains(&hold.steam));
            if at_lobby {
                hold.arrived = true;
            }
            // A move to the lobby that was never acknowledged.
            if hold.state == HoldState::Leaving {
                let stale = hold.order.is_none_or(|id| {
                    self.orders
                        .get(&id)
                        .is_none_or(|order| now - order.issued_ms > ACK_GRACE_MS)
                });
                if stale {
                    if let Some(id) = hold.order.take() {
                        self.orders.remove(&id);
                        if let Some(drain) = self.drains.get_mut(&hold.home) {
                            drain.unconfirmed += 1;
                        }
                    }
                    hold.state = HoldState::Held;
                } else {
                    continue;
                }
            }
            if at_home {
                closing.push((hold.steam, "returned"));
                continue;
            }
            if hold.state == HoldState::Returning {
                if hold.order.is_none() && hold.sent_ms > 0 && now - hold.sent_ms > RETURN_GRACE_MS
                {
                    closing.push((hold.steam, "returned-unconfirmed"));
                }
                continue;
            }
            if hold.arrived && !at_lobby {
                closing.push((hold.steam, "left-lobby"));
                continue;
            }
            if !hold.arrived {
                let never = (home_up && now - home_since > RETURN_GRACE_MS)
                    || now - hold.since_ms > timeout_ms.saturating_mul(2);
                if never {
                    closing.push((hold.steam, "never-arrived"));
                    continue;
                }
            }
            if home_up
                && hold.arrived
                && hold.state.waiting()
                && hold.attempts < MAX_RETURN_ATTEMPTS
                && now >= hold.retry_at_ms
            {
                let address = self
                    .settings
                    .addresses
                    .get(&hold.home)
                    .or_else(|| self.joins.get(&hold.home).map(|(address, _)| address));
                match address {
                    Some(address) => issue.push((hold.steam, address.clone())),
                    None => {
                        if hold.state != HoldState::HomeUnavailable {
                            hold.state = HoldState::HomeUnavailable;
                            missing_address.insert(hold.home.clone());
                        }
                    }
                }
                continue;
            }
            if hold.state == HoldState::Held && !home_up && now - hold.since_ms > timeout_ms {
                hold.state = HoldState::TimedOut;
                timed_out.insert(hold.home.clone());
            }
        }
        for (steam, address) in issue {
            let order = self.issue(&lobby, steam, address, OrderKind::Home, now);
            if let Some(hold) = self.holds.get_mut(&steam) {
                hold.order = Some(order);
                hold.state = HoldState::Returning;
            }
        }
        for (steam, outcome) in closing {
            self.close(steam, outcome, now);
        }
        for node in timed_out {
            if self.timeout_alerted.insert(node.clone()) {
                let minutes = self.settings.timeout_seconds / 60;
                self.alert(
                    "lobby-timeout",
                    &node,
                    format!("{node} has not come back after {minutes} min; its players are waiting in the lobby."),
                    now,
                );
            }
        }
        for node in missing_address {
            self.alert(
                "home-address-missing",
                &node,
                format!("{node} is ready, but the lobby settings have no join address for it."),
                now,
            );
        }
    }

    /// What the lobby shows each held player now.
    pub fn notices(&self, roster: &Roster, now: i64) -> Vec<Value> {
        let empty = BTreeSet::new();
        let on_lobby = roster.get(&self.settings.lobby_node).unwrap_or(&empty);
        self.holds
            .values()
            .filter(|hold| on_lobby.contains(&hold.steam) && hold.state != HoldState::Leaving)
            .map(|hold| {
                let waited = (now - hold.since_ms).max(0) / 1000;
                let home = &hold.home;
                let text = match hold.state {
                    HoldState::Returning => format!("{home} is ready. Sending you back now..."),
                    HoldState::TimedOut => format!(
                        "{home} is taking longer than expected to restart. You can wait here; the server operator has been told."
                    ),
                    HoldState::HomeUnavailable => format!(
                        "{home} is offline. You can wait here; the server operator has been told."
                    ),
                    _ => format!(
                        "Your server ({home}) is restarting. You'll be sent back automatically when it's ready. Waiting {}m {:02}s.",
                        waited / 60,
                        waited % 60
                    ),
                };
                json!({
                    "steamId": hold.steam.to_string(),
                    "home": home,
                    "state": hold.state.as_str(),
                    "homePhase": self.phase(home).as_str(),
                    "waitedSeconds": waited,
                    "timeoutSeconds": self.settings.timeout_seconds,
                    "text": text,
                })
            })
            .collect()
    }

    pub fn orders_json(&self, node: &str, roster: &Roster, now: i64) -> Value {
        let moves: Vec<Value> = self
            .orders_for(node)
            .into_iter()
            .map(|order| {
                json!({
                    "order": order.id.to_string(),
                    "steamId": order.steam.to_string(),
                    "address": order.address,
                    "kind": match order.kind { OrderKind::ToLobby => "to-lobby", OrderKind::Home => "home" },
                })
            })
            .collect();
        let notices = if node == self.settings.lobby_node {
            self.notices(roster, now)
        } else {
            Vec::new()
        };
        json!({
            "schema": ORDERS_SCHEMA,
            "node": node,
            "active": self.active(),
            "moves": moves,
            "notices": notices,
        })
    }

    pub fn to_json(&self, now: i64) -> Value {
        let holds: Vec<Value> = self
            .holds
            .values()
            .map(|hold| {
                json!({
                    "steamId": hold.steam.to_string(),
                    "home": hold.home,
                    "state": hold.state.as_str(),
                    "arrived": hold.arrived,
                    "crash": hold.crashed,
                    "sinceUnixMs": hold.since_ms,
                    "waitedSeconds": (now - hold.since_ms).max(0) / 1000,
                })
            })
            .collect();
        let nodes: BTreeMap<&String, Value> = self
            .phases
            .iter()
            .map(|(node, (phase, since))| {
                (node, json!({"phase": phase.as_str(), "sinceUnixMs": since}))
            })
            .collect();
        let alerts: Vec<Value> = self
            .alerts
            .iter()
            .map(|alert| {
                json!({"code": alert.code, "node": alert.node, "atUnixMs": alert.at_ms, "text": alert.text})
            })
            .collect();
        let recent: Vec<Value> = self
            .recent
            .iter()
            .map(|closed| {
                json!({"steamId": closed.steam.to_string(), "home": closed.home, "outcome": closed.outcome, "atUnixMs": closed.at_ms})
            })
            .collect();
        json!({
            "schema": SCHEMA,
            "active": self.active(),
            "settings": self.settings.to_json(),
            "nodes": nodes,
            "held": holds,
            "alerts": alerts,
            "recent": recent,
            "joinAddresses": self.join_addresses_json(),
            "warnings": self.joins.iter()
                .filter(|(node, (_, guessed))| *guessed && !self.settings.addresses.contains_key(*node))
                .map(|(node, (address, _))| format!("{node} is reachable at {address}, a LAN address only: set public_host in supervisor.toml so remote players can be sent home."))
                .collect::<Vec<String>>(),
            "redirects": self.redirects.iter().map(|r| json!({
                "steamId": r.steam.to_string(),
                "node": r.node,
                "home": r.home,
                "action": r.action.as_str(),
                "reason": r.reason,
                "address": r.address,
                "atUnixMs": r.at_ms,
            })).collect::<Vec<Value>>(),
        })
    }
}

/// The lobby the routes serve, for the rest of the Controller (L1-17: the
/// home redirect decides on it). `None` until [`routes`] runs.
static CURRENT: Mutex<Option<Arc<Mutex<Lobby>>>> = Mutex::new(None);

pub fn current() -> Option<Arc<Mutex<Lobby>>> {
    CURRENT.lock().ok().and_then(|slot| slot.clone())
}

/// Every fresh node's online Steam IDs, from L5's presence registry.
pub fn roster_from_presence(now: i64) -> Roster {
    let snapshot = match crate::presence::global().lock() {
        Ok(registry) => registry.to_json(now),
        Err(_) => return Roster::new(),
    };
    roster_from_json(&snapshot)
}

/// The roster in a `heimdall.presence.v1` body (`nodes[].node`, `players[]`).
pub fn roster_from_json(snapshot: &Value) -> Roster {
    let mut roster = Roster::new();
    for node in snapshot["nodes"].as_array().into_iter().flatten() {
        if let Some(name) = node["node"].as_str() {
            roster.entry(name.to_owned()).or_default();
        }
    }
    for player in snapshot["players"].as_array().into_iter().flatten() {
        let (Some(node), Some(steam)) = (
            player["node"].as_str(),
            player["steamId"]
                .as_str()
                .and_then(|s| s.parse::<u64>().ok()),
        ) else {
            continue;
        };
        roster.entry(node.to_owned()).or_default().insert(steam);
    }
    roster
}

// ---- HTTP -------------------------------------------------------------------

struct Shared {
    gate: Arc<Gate>,
    lobby: Arc<Mutex<Lobby>>,
    settings_path: PathBuf,
    enabled: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LifecycleBody {
    #[serde(default)]
    schema: Option<String>,
    event: String,
    #[serde(default)]
    boot: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AckBody {
    schema: String,
    orders: Vec<AckEntry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AckEntry {
    order: String,
    sent: bool,
}

/// The lobby routes. Every route answers `404 player-transfer-disabled`
/// without `--player-transfer`. With it, a background tick advances holds
/// every 2 s against presence.
pub fn routes(gate: Arc<Gate>, database: &Path, player_transfer: bool) -> Router {
    let settings_path = database
        .parent()
        .map(|dir| dir.join(SETTINGS_FILE))
        .unwrap_or_else(|| PathBuf::from(SETTINGS_FILE));
    let settings = if player_transfer {
        load_settings(&settings_path)
    } else {
        Settings::default()
    };
    let lobby = Arc::new(Mutex::new(Lobby::new(settings)));
    if let Ok(mut slot) = CURRENT.lock() {
        *slot = Some(lobby.clone());
    }
    if player_transfer && let Ok(runtime) = tokio::runtime::Handle::try_current() {
        let ticking = lobby.clone();
        runtime.spawn(async move {
            let mut every = tokio::time::interval(TICK_EVERY);
            loop {
                every.tick().await;
                let now = crate::presence::now_ms();
                let roster = roster_from_presence(now);
                if let Ok(mut lobby) = ticking.lock() {
                    lobby.tick(&roster, now);
                }
            }
        });
    }
    Router::new()
        .route("/v1/lobby", get(status))
        .route(
            "/v1/lobby/settings",
            get(get_settings)
                .put(put_settings)
                .layer(DefaultBodyLimit::max(SETTINGS_BODY_LIMIT)),
        )
        .route(
            "/v1/lobby/nodes/{node}/lifecycle",
            post(lifecycle).layer(DefaultBodyLimit::max(LIFECYCLE_BODY_LIMIT)),
        )
        .route("/v1/lobby/nodes/{node}/drain", get(drain))
        .route("/v1/lobby/orders", get(orders))
        .route(
            "/v1/lobby/strays/disconnected",
            post(stray_disconnected).layer(DefaultBodyLimit::max(LIFECYCLE_BODY_LIMIT)),
        )
        .route(
            "/v1/lobby/strays/kept",
            post(stray_kept).layer(DefaultBodyLimit::max(LIFECYCLE_BODY_LIMIT)),
        )
        .route(
            "/v1/lobby/orders/ack",
            post(ack).layer(DefaultBodyLimit::max(ACK_BODY_LIMIT)),
        )
        .with_state(Arc::new(Shared {
            gate,
            lobby,
            settings_path,
            enabled: player_transfer,
        }))
}

fn respond(status: StatusCode, body: Value) -> Response {
    let mut response = (status, Json(body)).into_response();
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    if status == StatusCode::UNAUTHORIZED {
        response.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            header::HeaderValue::from_static("Bearer"),
        );
    }
    response
}

fn code(status: StatusCode, code: &str) -> Response {
    respond(status, json!({"error": code}))
}

fn refused(refusal: Refusal) -> Response {
    code(
        StatusCode::from_u16(refusal.status).unwrap_or(StatusCode::FORBIDDEN),
        refusal.code,
    )
}

fn principal(shared: &Shared, headers: &HeaderMap) -> Result<Principal, Box<Response>> {
    if !shared.enabled {
        return Err(Box::new(code(
            StatusCode::NOT_FOUND,
            "player-transfer-disabled",
        )));
    }
    let authorization = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok());
    shared
        .gate
        .authenticate(authorization)
        .map_err(|refusal| Box::new(refused(refusal)))
}

fn operator(shared: &Shared, headers: &HeaderMap) -> Result<(), Box<Response>> {
    match principal(shared, headers)? {
        Principal::Operator => Ok(()),
        Principal::Node(_) => Err(Box::new(refused(Refusal::OPERATOR_REQUIRED))),
    }
}

fn internal() -> Response {
    code(StatusCode::INTERNAL_SERVER_ERROR, "internal")
}

async fn status(State(shared): State<Arc<Shared>>, headers: HeaderMap) -> Response {
    if let Err(response) = operator(&shared, &headers) {
        return *response;
    }
    let now = crate::presence::now_ms();
    match shared.lobby.lock() {
        Ok(lobby) => respond(StatusCode::OK, lobby.to_json(now)),
        Err(_) => internal(),
    }
}

async fn get_settings(State(shared): State<Arc<Shared>>, headers: HeaderMap) -> Response {
    if let Err(response) = operator(&shared, &headers) {
        return *response;
    }
    match shared.lobby.lock() {
        Ok(lobby) => respond(StatusCode::OK, lobby.settings().to_json()),
        Err(_) => internal(),
    }
}

async fn put_settings(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Err(response) = operator(&shared, &headers) {
        return *response;
    }
    let settings: Settings = match serde_json::from_slice(&body) {
        Ok(settings) => settings,
        Err(_) => return code(StatusCode::BAD_REQUEST, "invalid-lobby-settings"),
    };
    let Ok(mut lobby) = shared.lobby.lock() else {
        return internal();
    };
    if let Err(reason) = lobby.check_settings(&settings) {
        return code(StatusCode::BAD_REQUEST, reason);
    }
    if let Err(error) = save_settings(&shared.settings_path, &settings) {
        eprintln!(
            "error=lobby-settings-not-saved path={} detail={error}",
            shared.settings_path.display()
        );
        return code(
            StatusCode::INTERNAL_SERVER_ERROR,
            "lobby-settings-not-saved",
        );
    }
    lobby.set_settings(settings);
    respond(StatusCode::OK, lobby.settings().to_json())
}

async fn lifecycle(
    State(shared): State<Arc<Shared>>,
    UrlPath(node): UrlPath<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Err(response) = operator(&shared, &headers) {
        return *response;
    }
    if NodeId::new(&node).is_none() {
        return code(StatusCode::BAD_REQUEST, "invalid-node");
    }
    let body: LifecycleBody = match serde_json::from_slice(&body) {
        Ok(body) => body,
        Err(_) => return code(StatusCode::BAD_REQUEST, "invalid-lifecycle"),
    };
    if body
        .schema
        .as_deref()
        .is_some_and(|s| s != LIFECYCLE_SCHEMA)
        || body.boot.as_ref().is_some_and(|boot| boot.len() > 128)
    {
        return code(StatusCode::BAD_REQUEST, "invalid-lifecycle");
    }
    let Some(event) = Event::parse(&body.event) else {
        return code(StatusCode::BAD_REQUEST, "invalid-lifecycle");
    };
    let now = crate::presence::now_ms();
    let roster = roster_from_presence(now);
    let Ok(mut lobby) = shared.lobby.lock() else {
        return internal();
    };
    let reply = lobby.lifecycle(&node, event, &roster, now);
    drop(lobby);
    // Never `println!`: a closed stdout must not take the handler down.
    let _ = writeln!(
        std::io::stdout().lock(),
        "event=lobby-lifecycle node={node} lifecycle={} boot={} players={} lobby={}",
        body.event,
        body.boot.as_deref().unwrap_or("-"),
        reply["players"],
        reply["lobby"].as_str().unwrap_or("-"),
    );
    respond(StatusCode::OK, reply)
}

async fn drain(
    State(shared): State<Arc<Shared>>,
    UrlPath(node): UrlPath<String>,
    headers: HeaderMap,
) -> Response {
    if let Err(response) = operator(&shared, &headers) {
        return *response;
    }
    if NodeId::new(&node).is_none() {
        return code(StatusCode::BAD_REQUEST, "invalid-node");
    }
    match shared.lobby.lock() {
        Ok(lobby) => respond(StatusCode::OK, lobby.drain_status(&node)),
        Err(_) => internal(),
    }
}

async fn orders(State(shared): State<Arc<Shared>>, headers: HeaderMap) -> Response {
    let session = match principal(&shared, &headers) {
        Ok(Principal::Node(session)) => session,
        Ok(Principal::Operator) => return refused(Refusal::NODE_REQUIRED),
        Err(response) => return *response,
    };
    let now = crate::presence::now_ms();
    let roster = roster_from_presence(now);
    match shared.lobby.lock() {
        Ok(lobby) => respond(
            StatusCode::OK,
            lobby.orders_json(session.node.as_str(), &roster, now),
        ),
        Err(_) => internal(),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct KeptBody {
    schema: String,
    steam_id: String,
    home: String,
    count: u32,
}

pub const KEPT_SCHEMA: &str = "heimdall.stray-kept.v1";
pub const DISCONNECTED_SCHEMA: &str = "heimdall.stray-disconnected.v1";

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct DisconnectedBody {
    schema: String,
    steam_id: String,
    home: String,
}

/// L9-02 #1, node only: this node disconnected a player who ignored the move
/// home. Audited in `GET /v1/lobby` → `redirects` (action `disconnected`).
async fn stray_disconnected(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let session = match principal(&shared, &headers) {
        Ok(Principal::Node(session)) => session,
        Ok(Principal::Operator) => return refused(Refusal::NODE_REQUIRED),
        Err(response) => return *response,
    };
    let body: DisconnectedBody = match serde_json::from_slice(&body) {
        Ok(body) => body,
        Err(_) => return code(StatusCode::BAD_REQUEST, "invalid-disconnected"),
    };
    let steam = body
        .steam_id
        .parse::<u64>()
        .ok()
        .filter(|_| crate::chat::valid_steam(&body.steam_id));
    let (Some(steam), true, true) = (
        steam,
        body.schema == DISCONNECTED_SCHEMA,
        NodeId::new(&body.home).is_some_and(|home| home.as_str() == body.home),
    ) else {
        return code(StatusCode::BAD_REQUEST, "invalid-disconnected");
    };
    let now = crate::presence::now_ms();
    let Ok(mut lobby) = shared.lobby.lock() else {
        return internal();
    };
    lobby.record_disconnect(session.node.as_str(), steam, &body.home, now);
    drop(lobby);
    let _ = writeln!(
        std::io::stdout().lock(),
        "event=stray-disconnected node={} steam={steam} home={}",
        session.node.as_str(),
        body.home
    );
    respond(
        StatusCode::OK,
        json!({"schema": DISCONNECTED_SCHEMA, "audited": true}),
    )
}

/// L1-17, node only: a player sent home (or told to stay) already had older
/// characters on this node. Raises the `stray-characters-kept` alert.
async fn stray_kept(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let session = match principal(&shared, &headers) {
        Ok(Principal::Node(session)) => session,
        Ok(Principal::Operator) => return refused(Refusal::NODE_REQUIRED),
        Err(response) => return *response,
    };
    let body: KeptBody = match serde_json::from_slice(&body) {
        Ok(body) => body,
        Err(_) => return code(StatusCode::BAD_REQUEST, "invalid-kept"),
    };
    let steam = body
        .steam_id
        .parse::<u64>()
        .ok()
        .filter(|_| crate::chat::valid_steam(&body.steam_id));
    let (Some(steam), true, true) = (
        steam,
        body.schema == KEPT_SCHEMA && (1..=1000).contains(&body.count),
        NodeId::new(&body.home).is_some_and(|home| home.as_str() == body.home),
    ) else {
        return code(StatusCode::BAD_REQUEST, "invalid-kept");
    };
    let now = crate::presence::now_ms();
    let Ok(mut lobby) = shared.lobby.lock() else {
        return internal();
    };
    lobby.kept_characters(session.node.as_str(), steam, &body.home, body.count, now);
    drop(lobby);
    let _ = writeln!(
        std::io::stdout().lock(),
        "event=stray-characters-kept node={} steam={steam} home={} count={}",
        session.node.as_str(),
        body.home,
        body.count
    );
    respond(
        StatusCode::OK,
        json!({"schema": KEPT_SCHEMA, "alerted": true}),
    )
}

async fn ack(State(shared): State<Arc<Shared>>, headers: HeaderMap, body: Bytes) -> Response {
    let session = match principal(&shared, &headers) {
        Ok(Principal::Node(session)) => session,
        Ok(Principal::Operator) => return refused(Refusal::NODE_REQUIRED),
        Err(response) => return *response,
    };
    let body: AckBody = match serde_json::from_slice(&body) {
        Ok(body) => body,
        Err(_) => return code(StatusCode::BAD_REQUEST, "invalid-ack"),
    };
    if body.schema != ACK_SCHEMA || body.orders.len() > MAX_ACKS {
        return code(StatusCode::BAD_REQUEST, "invalid-ack");
    }
    let now = crate::presence::now_ms();
    let Ok(mut lobby) = shared.lobby.lock() else {
        return internal();
    };
    let mut applied = 0usize;
    let mut ignored = 0usize;
    for entry in body.orders {
        let applied_one = entry
            .order
            .parse::<u64>()
            .ok()
            .is_some_and(|id| lobby.ack(session.node.as_str(), id, entry.sent, now));
        if applied_one {
            applied += 1;
        } else {
            ignored += 1;
        }
    }
    respond(
        StatusCode::OK,
        json!({"schema": ACK_SCHEMA, "applied": applied, "ignored": ignored}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: u64 = 76561198000000101;
    const B: u64 = 76561198000000102;
    const C: u64 = 76561198000000103;

    fn settings() -> Settings {
        let mut addresses = BTreeMap::new();
        addresses.insert("home".to_owned(), "127.0.0.1:27116".to_owned());
        addresses.insert("lobby".to_owned(), "127.0.0.1:27118".to_owned());
        Settings {
            schema: SETTINGS_SCHEMA.into(),
            enabled: true,
            lobby_node: "lobby".into(),
            timeout_seconds: 900,
            addresses,
        }
    }

    fn roster(entries: &[(&str, &[u64])]) -> Roster {
        entries
            .iter()
            .map(|(node, steams)| ((*node).to_owned(), steams.iter().copied().collect()))
            .collect()
    }

    fn send_all(lobby: &mut Lobby, node: &str, now: i64) -> Vec<(u64, String)> {
        let orders: Vec<(u64, u64, String)> = lobby
            .orders_for(node)
            .into_iter()
            .map(|order| (order.id, order.steam, order.address.clone()))
            .collect();
        for (id, _, _) in &orders {
            assert!(lobby.ack(node, *id, true, now));
        }
        orders
            .into_iter()
            .map(|(_, steam, address)| (steam, address))
            .collect()
    }

    /// L1-17: a player who joined "other" but whose character is on "home"
    /// is sent home when it runs, to the lobby (and later home) when it
    /// doesn't, and stays otherwise. Every decision is in the audit.
    #[test]
    fn a_stray_player_is_sent_home_or_to_the_lobby_or_stays() {
        let now = 1_000_000;
        let mut lobby = Lobby::new(settings());
        let home = lobby.stray("other", A, "home", true, now);
        assert_eq!(
            (home.action, home.address.as_deref(), home.reason),
            (StrayAction::Home, Some("127.0.0.1:27116"), "home-up")
        );
        assert!(lobby.hold(A).is_none());

        // Home restarting (or not enrolled): the lobby takes them, with a
        // hold, and the ordinary tick sends them home once it is ready.
        lobby.lifecycle("home", Event::Restarting, &roster(&[("lobby", &[])]), now);
        let waiting = lobby.stray("other", B, "home", true, now);
        assert_eq!(
            (waiting.action, waiting.address.as_deref()),
            (StrayAction::Lobby, Some("127.0.0.1:27118"))
        );
        assert_eq!(lobby.hold(B).map(|hold| hold.state), Some(HoldState::Held));
        let unbound = Lobby::new(settings()).stray("other", B, "home", false, now);
        assert_eq!(unbound.action, StrayAction::Lobby);
        lobby.tick(&roster(&[("lobby", &[B])]), now + 1000);
        lobby.lifecycle(
            "home",
            Event::Ready,
            &roster(&[("lobby", &[B])]),
            now + 2000,
        );
        assert_eq!(
            send_all(&mut lobby, "lobby", now + 2000),
            vec![(B, "127.0.0.1:27116".to_owned())]
        );

        // Already on the lobby: stay there, held.
        lobby.lifecycle("home", Event::Down, &roster(&[]), now + 3000);
        let on_lobby = lobby.stray("lobby", C, "home", true, now + 3000);
        assert_eq!(
            (on_lobby.action, on_lobby.reason),
            (StrayAction::Stay, "home-down-waiting-in-lobby")
        );
        assert!(lobby.hold(C).is_some());

        // No lobby: stay, with a message. No address for home: stay, alert.
        let mut off = settings();
        off.enabled = false;
        let mut plain = Lobby::new(off);
        plain.lifecycle("home", Event::Down, &roster(&[]), now);
        let stay = plain.stray("other", A, "home", true, now);
        assert_eq!((stay.action, stay.address), (StrayAction::Stay, None));
        assert!(stay.notice.contains("safe on home"));
        let mut no_address = settings();
        no_address.addresses.remove("home");
        no_address.enabled = false;
        let mut lost = Lobby::new(no_address);
        let missing = lost.stray("other", A, "home", true, now);
        assert_eq!(
            (missing.action, missing.reason),
            (StrayAction::Stay, "home-address-missing")
        );
        assert!(
            lost.alerts()
                .any(|alert| alert.code == "home-address-missing")
        );

        // The audit, newest last, in the status body.
        let audit: Vec<(u64, &str)> = lobby
            .redirects()
            .map(|r| (r.steam, r.action.as_str()))
            .collect();
        assert_eq!(audit, vec![(A, "home"), (B, "lobby"), (C, "stay")]);
        assert_eq!(lobby.to_json(now)["redirects"][0]["home"], "home");
    }

    /// L1-17: the supervisor's enrollment address is used when the operator
    /// named none; the operator's always wins. A LAN guess is a warning. Old
    /// characters on the wrong node raise one alert per player.
    #[test]
    fn enrollment_join_addresses_fill_in_and_older_characters_alert() {
        let now = 1_000_000;
        let mut plain = settings();
        plain.addresses.remove("home");
        let mut lobby = Lobby::new(plain);
        let missing = lobby.stray("other", A, "home", true, now);
        assert_eq!(missing.reason, "home-address-missing");
        lobby.set_join_address("home", "192.168.1.20:27016".into(), true);
        let home = lobby.stray("other", A, "home", true, now);
        assert_eq!(
            (home.action, home.address.as_deref()),
            (StrayAction::Home, Some("192.168.1.20:27016"))
        );
        let status = lobby.to_json(now);
        assert_eq!(status["joinAddresses"]["home"]["source"], "lan");
        assert_eq!(status["warnings"].as_array().map(Vec::len), Some(1));
        // The operator's settings override (and silence the warning).
        let mut named = settings();
        named
            .addresses
            .insert("home".into(), "play.example.com:27016".into());
        lobby.set_settings(named);
        let home = lobby.stray("other", A, "home", true, now);
        assert_eq!(home.address.as_deref(), Some("play.example.com:27016"));
        let status = lobby.to_json(now);
        assert_eq!(status["joinAddresses"]["home"]["source"], "settings");
        assert_eq!(status["warnings"].as_array().map(Vec::len), Some(0));

        lobby.kept_characters("other", A, "home", 2, now);
        lobby.kept_characters("other", A, "home", 2, now + 1000);
        lobby.kept_characters("other", B, "home", 1, now + 1000);
        let kept: Vec<&Alert> = lobby
            .alerts()
            .filter(|alert| alert.code == "stray-characters-kept")
            .collect();
        assert_eq!(kept.len(), 2);
        assert!(kept[0].text.contains(&A.to_string()) && kept[0].text.contains("2 older"));
    }

    #[test]
    fn settings_are_checked() {
        assert!(settings().validate().is_ok());
        let mut bad = settings();
        bad.timeout_seconds = 30;
        assert_eq!(bad.validate(), Err("timeout-out-of-range"));
        let mut bad = settings();
        bad.lobby_node = String::new();
        assert_eq!(bad.validate(), Err("lobby-node-unknown-address"));
        // L1-17: a lobby node with no address in the settings is accepted
        // once it has enrolled with one, and refused before.
        let mut auto = settings();
        auto.lobby_node = "elsewhere".into();
        let mut lobby = Lobby::new(settings());
        assert_eq!(
            lobby.check_settings(&auto),
            Err("lobby-node-unknown-address")
        );
        lobby.set_join_address("elsewhere", "192.168.1.30:27020".into(), true);
        assert_eq!(lobby.check_settings(&auto), Ok(()));
        lobby.set_settings(auto);
        assert!(lobby.active());
        assert_eq!(
            lobby.lobby_address().map(String::as_str),
            Some("192.168.1.30:27020")
        );
        let mut bad = settings();
        bad.addresses
            .insert("home".into(), "127.0.0.1:27116;rm".into());
        assert_eq!(bad.validate(), Err("invalid-address"));
        let mut off = settings();
        off.enabled = false;
        off.lobby_node.clear();
        assert!(off.validate().is_ok());
        for good in ["127.0.0.1:27016", "play.example.org:27016", "[::1]:27016"] {
            assert!(valid_address(good), "{good}");
        }
        for bad in [
            "",
            ":1",
            "host:",
            "host:0",
            "host:65536",
            "a:b:1",
            "host:123456",
            "h o:1",
        ] {
            assert!(!valid_address(bad), "{bad}");
        }
    }

    #[test]
    fn a_planned_restart_holds_players_and_sends_them_home_when_ready() {
        let mut lobby = Lobby::new(settings());
        let mut now = 1_000_000;
        let before = roster(&[("home", &[A, B]), ("lobby", &[])]);
        let reply = lobby.lifecycle("home", Event::Draining, &before, now);
        assert_eq!(reply["players"], 2);
        assert_eq!(reply["waitSeconds"], DRAIN_WAIT_SECONDS);
        assert_eq!(lobby.drain_status("home")["done"], false);
        // Home's plugin sends both moves to the lobby address.
        let sent = send_all(&mut lobby, "home", now);
        assert_eq!(sent.len(), 2);
        assert!(sent.iter().all(|(_, address)| address == "127.0.0.1:27118"));
        assert_eq!(lobby.drain_status("home")["done"], true);
        assert_eq!(lobby.drain_status("home")["sent"], 2);
        assert_eq!(lobby.hold(A).unwrap().state, HoldState::Held);
        // Home stops; the players arrive on the lobby.
        now += 5_000;
        lobby.lifecycle("home", Event::Restarting, &roster(&[("lobby", &[])]), now);
        now += 40_000;
        let waiting = roster(&[("lobby", &[A, B])]);
        lobby.tick(&waiting, now);
        assert!(lobby.hold(A).unwrap().arrived);
        let notices = lobby.notices(&waiting, now);
        assert_eq!(notices.len(), 2);
        assert!(notices[0]["text"].as_str().unwrap().contains("restarting"));
        // Nothing goes home before the readiness signal, however long it takes.
        now += 120_000;
        lobby.tick(&waiting, now);
        assert!(lobby.orders_for("lobby").is_empty());
        // Ready: the lobby's plugin sends each one home.
        now += 1_000;
        lobby.lifecycle("home", Event::Ready, &waiting, now);
        assert_eq!(lobby.hold(A).unwrap().state, HoldState::Returning);
        let home = send_all(&mut lobby, "lobby", now);
        assert_eq!(home.len(), 2);
        assert!(home.iter().all(|(_, address)| address == "127.0.0.1:27116"));
        // They show up at home: the holds close as returned.
        now += 30_000;
        lobby.tick(&roster(&[("home", &[A, B]), ("lobby", &[])]), now);
        assert!(lobby.holds().next().is_none());
        assert!(lobby.recent().all(|closed| closed.outcome == "returned"));
        assert!(lobby.orders_for("home").is_empty() && lobby.orders_for("lobby").is_empty());
    }

    #[test]
    fn a_timeout_keeps_players_in_the_lobby_and_alerts_the_operator() {
        let mut lobby = Lobby::new(settings());
        let mut now = 1_000_000;
        lobby.lifecycle(
            "home",
            Event::Draining,
            &roster(&[("home", &[A]), ("lobby", &[])]),
            now,
        );
        send_all(&mut lobby, "home", now);
        let waiting = roster(&[("lobby", &[A])]);
        now += 899_000;
        lobby.tick(&waiting, now);
        assert_eq!(lobby.hold(A).unwrap().state, HoldState::Held);
        assert!(lobby.alerts().next().is_none());
        now += 2_000;
        lobby.tick(&waiting, now);
        assert_eq!(lobby.hold(A).unwrap().state, HoldState::TimedOut);
        let alerts: Vec<_> = lobby.alerts().collect();
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].code, "lobby-timeout");
        assert!(
            lobby.notices(&waiting, now)[0]["text"]
                .as_str()
                .unwrap()
                .contains("longer than expected")
        );
        // One alert per outage, not one per tick.
        now += 60_000;
        lobby.tick(&waiting, now);
        assert_eq!(lobby.alerts().count(), 1);
        // Home comes back late: they still go home.
        lobby.lifecycle("home", Event::Ready, &waiting, now);
        assert_eq!(lobby.hold(A).unwrap().state, HoldState::Returning);
    }

    #[test]
    fn home_down_or_without_an_address_leaves_players_waiting_with_an_alert() {
        let mut lobby = Lobby::new(settings());
        let now = 1_000_000;
        lobby.lifecycle(
            "home",
            Event::Draining,
            &roster(&[("home", &[A]), ("lobby", &[])]),
            now,
        );
        send_all(&mut lobby, "home", now);
        let waiting = roster(&[("lobby", &[A])]);
        lobby.tick(&waiting, now + 30_000);
        lobby.lifecycle("home", Event::Down, &waiting, now + 40_000);
        assert_eq!(lobby.hold(A).unwrap().state, HoldState::HomeUnavailable);
        assert!(lobby.alerts().any(|alert| alert.code == "home-unavailable"));
        assert!(lobby.orders_for("lobby").is_empty());
        // The operator removes home's address, then starts it.
        let mut changed = settings();
        changed.addresses.remove("home");
        lobby.set_settings(changed);
        lobby.lifecycle("home", Event::Ready, &waiting, now + 50_000);
        assert_eq!(lobby.hold(A).unwrap().state, HoldState::HomeUnavailable);
        assert!(
            lobby
                .alerts()
                .any(|alert| alert.code == "home-address-missing")
        );
        assert!(lobby.orders_for("lobby").is_empty());
    }

    #[test]
    fn a_move_home_that_fails_is_retried_then_reported() {
        let mut lobby = Lobby::new(settings());
        let mut now = 1_000_000;
        lobby.lifecycle(
            "home",
            Event::Draining,
            &roster(&[("home", &[A]), ("lobby", &[])]),
            now,
        );
        send_all(&mut lobby, "home", now);
        let waiting = roster(&[("lobby", &[A])]);
        lobby.tick(&waiting, now);
        lobby.lifecycle("home", Event::Ready, &waiting, now);
        for attempt in 1..=MAX_RETURN_ATTEMPTS {
            let id = lobby.orders_for("lobby")[0].id;
            assert!(lobby.ack("lobby", id, false, now));
            if attempt < MAX_RETURN_ATTEMPTS {
                assert_eq!(lobby.hold(A).unwrap().state, HoldState::Held);
                lobby.tick(&waiting, now + 1_000);
                assert!(lobby.orders_for("lobby").is_empty(), "retried too soon");
                now += RETRY_MS + 1;
                lobby.tick(&waiting, now);
            }
        }
        assert_eq!(lobby.hold(A).unwrap().state, HoldState::HomeUnavailable);
        assert!(lobby.alerts().any(|alert| alert.code == "move-failed"));
        // No more tries until home reports ready again.
        lobby.tick(&waiting, now + 10 * RETRY_MS);
        assert!(lobby.orders_for("lobby").is_empty(), "kept retrying");
        lobby.lifecycle("home", Event::Ready, &waiting, now + 11 * RETRY_MS);
        assert_eq!(
            lobby.orders_for("lobby").len(),
            1,
            "a new ready tries again"
        );
    }

    #[test]
    fn a_player_who_leaves_the_lobby_is_let_go() {
        let mut lobby = Lobby::new(settings());
        let now = 1_000_000;
        lobby.lifecycle(
            "home",
            Event::Draining,
            &roster(&[("home", &[A, B]), ("lobby", &[])]),
            now,
        );
        send_all(&mut lobby, "home", now);
        lobby.tick(&roster(&[("lobby", &[A, B])]), now + 30_000);
        // B quits the game while held.
        lobby.tick(&roster(&[("lobby", &[A])]), now + 60_000);
        assert!(lobby.hold(B).is_none());
        assert!(
            lobby
                .recent()
                .any(|closed| closed.steam == B && closed.outcome == "left-lobby")
        );
        // Home ready: only A is sent back; nothing is sent for B.
        lobby.lifecycle(
            "home",
            Event::Ready,
            &roster(&[("lobby", &[A])]),
            now + 90_000,
        );
        let orders = lobby.orders_for("lobby");
        assert_eq!(orders.len(), 1);
        assert_eq!(orders[0].steam, A);
    }

    #[test]
    fn a_failed_move_to_the_lobby_lets_the_player_take_the_normal_restart() {
        let mut lobby = Lobby::new(settings());
        let now = 1_000_000;
        lobby.lifecycle(
            "home",
            Event::Draining,
            &roster(&[("home", &[A]), ("lobby", &[])]),
            now,
        );
        let id = lobby.orders_for("home")[0].id;
        assert!(lobby.ack("home", id, false, now));
        assert!(lobby.hold(A).is_none());
        assert_eq!(lobby.drain_status("home")["failed"], 1);
        assert_eq!(lobby.drain_status("home")["done"], true);
        // Another node cannot acknowledge home's orders.
        lobby.lifecycle(
            "home",
            Event::Draining,
            &roster(&[("home", &[B]), ("lobby", &[])]),
            now,
        );
        let id = lobby.orders_for("home")[0].id;
        assert!(!lobby.ack("lobby", id, true, now));
        assert!(!lobby.ack("home", 999_999, true, now));
        assert_eq!(lobby.hold(B).unwrap().state, HoldState::Leaving);
    }

    #[test]
    fn a_second_restart_calls_off_unsent_moves_home_and_holds_again() {
        let mut lobby = Lobby::new(settings());
        let mut now = 1_000_000;
        lobby.lifecycle(
            "home",
            Event::Draining,
            &roster(&[("home", &[A, B]), ("lobby", &[])]),
            now,
        );
        send_all(&mut lobby, "home", now);
        let waiting = roster(&[("lobby", &[A, B])]);
        now += 30_000;
        lobby.tick(&waiting, now);
        lobby.lifecycle("home", Event::Ready, &waiting, now);
        // A goes home at once; B's move is not sent yet.
        let a_order = lobby
            .orders_for("lobby")
            .into_iter()
            .find(|order| order.steam == A)
            .unwrap()
            .id;
        assert!(lobby.ack("lobby", a_order, true, now));
        now += 20_000;
        let back = roster(&[("home", &[A]), ("lobby", &[B])]);
        lobby.tick(&back, now);
        assert!(lobby.hold(A).is_none());
        // Home restarts again before B's move goes out.
        let reply = lobby.lifecycle("home", Event::Draining, &back, now);
        assert_eq!(reply["players"], 1, "only A is on home");
        assert!(
            lobby.orders_for("lobby").is_empty(),
            "B's unsent move home was called off"
        );
        assert_eq!(lobby.hold(B).unwrap().state, HoldState::Held);
        assert_eq!(lobby.hold(A).unwrap().state, HoldState::Leaving);
        send_all(&mut lobby, "home", now);
        now += 30_000;
        let waiting = roster(&[("lobby", &[A, B])]);
        lobby.tick(&waiting, now);
        lobby.lifecycle("home", Event::Ready, &waiting, now + 1_000);
        assert_eq!(lobby.orders_for("lobby").len(), 2);
    }

    #[test]
    fn a_crash_holds_dropped_players_who_come_to_the_lobby() {
        let mut lobby = Lobby::new(settings());
        let mut now = 1_000_000;
        // A and B were on home when it crashed; C is elsewhere.
        let reply = lobby.lifecycle(
            "home",
            Event::Crashed,
            &roster(&[("home", &[A, B]), ("lobby", &[C])]),
            now,
        );
        assert_eq!(reply["players"], 2);
        assert_eq!(reply["waitSeconds"], 0);
        assert!(
            lobby.orders_for("home").is_empty(),
            "a crashed node is never asked to send"
        );
        assert!(lobby.alerts().any(|alert| alert.code == "home-crashed"));
        assert!(lobby.hold(C).is_none());
        // A joins the lobby by hand; B waits at the menu and rejoins home.
        now += 60_000;
        let waiting = roster(&[("lobby", &[A, C])]);
        lobby.tick(&waiting, now);
        assert!(lobby.hold(A).unwrap().arrived);
        now += 60_000;
        lobby.lifecycle("home", Event::Ready, &waiting, now);
        let orders = lobby.orders_for("lobby");
        assert_eq!(orders.len(), 1);
        assert_eq!(orders[0].steam, A);
        lobby.tick(&roster(&[("home", &[B]), ("lobby", &[A, C])]), now + 10_000);
        assert!(
            lobby
                .recent()
                .any(|closed| closed.steam == B && closed.outcome == "returned")
        );
    }

    #[test]
    fn nothing_moves_when_the_lobby_is_off_or_offline() {
        let mut off = settings();
        off.enabled = false;
        let mut lobby = Lobby::new(off);
        let online = roster(&[("home", &[A]), ("lobby", &[])]);
        let reply = lobby.lifecycle("home", Event::Draining, &online, 1);
        assert_eq!(reply["players"], 0);
        assert_eq!(reply["lobby"], "disabled");
        assert!(lobby.orders_for("home").is_empty());
        // On, but the lobby node has not reported presence: no moves, an alert.
        let mut lobby = Lobby::new(settings());
        let reply = lobby.lifecycle("home", Event::Draining, &roster(&[("home", &[A])]), 1);
        assert_eq!(reply["players"], 0);
        assert_eq!(reply["lobby"], "lobby-unavailable");
        assert!(
            lobby
                .alerts()
                .any(|alert| alert.code == "lobby-unavailable")
        );
        // The lobby restarting itself moves nobody.
        let reply = lobby.lifecycle("lobby", Event::Draining, &roster(&[("lobby", &[A])]), 2);
        assert_eq!(reply["lobby"], "is-lobby");
        assert!(lobby.orders_for("lobby").is_empty());
    }

    #[test]
    fn an_unacknowledged_move_counts_as_unconfirmed_and_the_drain_finishes() {
        let mut lobby = Lobby::new(settings());
        let now = 1_000_000;
        lobby.lifecycle(
            "home",
            Event::Draining,
            &roster(&[("home", &[A]), ("lobby", &[])]),
            now,
        );
        lobby.tick(&roster(&[("lobby", &[])]), now + ACK_GRACE_MS + 1);
        let drain = lobby.drain_status("home");
        assert_eq!(drain["done"], true);
        assert_eq!(drain["unconfirmed"], 1);
        assert_eq!(lobby.hold(A).unwrap().state, HoldState::Held);
    }

    #[test]
    fn roster_is_read_from_the_presence_body() {
        let body = json!({
            "nodes": [{"node": "home"}, {"node": "lobby"}],
            "players": [
                {"steamId": A.to_string(), "node": "home"},
                {"steamId": "not-a-number", "node": "home"},
            ],
        });
        let roster = roster_from_json(&body);
        assert_eq!(roster["home"].len(), 1);
        assert!(roster["lobby"].is_empty());
    }
}
