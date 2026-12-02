//! Players page (L3-08, L3-09): binds the `CommunityData` global.
//!
//! One worker thread makes every Controller call. Online now polls
//! `GET /v1/presence` every 4 s and Chat polls `GET /v1/chat` every 2 s, each
//! only while its section is on screen. Factions and players load when their
//! section opens and on Refresh; member names are resolved from the identity
//! registry after each factions load. Mute and unmute confirm in the page and
//! use L5's operator routes (`/v1/commands/mutes`).

use crate::app::client::Client;
use crate::app::community::{self as c, ChatMessage, Identity, Known, Mute, Online, Registry};
use crate::app::maintenance::{self as m, valid_steam_id};
use crate::slint_maint::failure;
use crate::slint_servers::toast;
use crate::{AppWindow, ChatItem, CommunityData, MInfo, MRow, MState};
use serde_json::Value;
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::{self, Sender};
use std::time::Duration;
use std::time::Instant;

/// Messages kept on screen, and how far back the view starts.
const CHAT_CAP: usize = 200;
const CHAT_BACKLOG: u64 = 50;
/// How often Online now re-reads presence while it is on screen.
const PRESENCE_EVERY: Duration = Duration::from_secs(4);

enum Tag {
    Factions,
    Lookup(String),
    Name(String),
    Chat {
        first: bool,
    },
    Presence,
    Mutes,
    /// A page of the identities list; `true` appends to what is shown.
    Known(bool),
    /// A mute or unmute: toast on success, then reload the mutes.
    Write(String),
}

struct Req {
    tag: Tag,
    method: &'static str,
    path: String,
    body: Option<Value>,
}

/// A mute or unmute waiting for the operator's confirmation.
struct Pending {
    steam: String,
    name: String,
    mute: bool,
}

struct State {
    tx: Sender<Req>,
    has_token: bool,
    registry: Registry,
    names: HashMap<String, String>,
    selected: Option<String>,
    chat: Vec<ChatMessage>,
    cursor: Option<u64>,
    chat_busy: bool,
    online: Vec<Online>,
    known: Vec<Known>,
    known_next: Option<String>,
    known_model: Rc<VecModel<MRow>>,
    presence_busy: bool,
    presence_at: Option<Instant>,
    mutes: Vec<Mute>,
    pending: Option<Pending>,
    online_model: Rc<VecModel<MRow>>,
    mutes_model: Rc<VecModel<MRow>>,
    factions: Rc<VecModel<MRow>>,
    faction_info: Rc<VecModel<MInfo>>,
    members: Rc<VecModel<MRow>>,
    identity_info: Rc<VecModel<MInfo>>,
    players: Rc<VecModel<MRow>>,
    chat_model: Rc<VecModel<ChatItem>>,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    static TIMER: slint::Timer = slint::Timer::default();
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|s| s.try_borrow_mut().ok()?.as_mut().map(f))
}

fn st(phase: i32, title: &str, note: &str) -> MState {
    MState {
        phase,
        title: title.into(),
        note: note.into(),
    }
}

fn strings(items: &[&str]) -> ModelRc<SharedString> {
    ModelRc::from(Rc::new(VecModel::from(
        items
            .iter()
            .map(|a| SharedString::from(*a))
            .collect::<Vec<_>>(),
    )))
}

fn row(
    key: &str,
    title: String,
    subtitle: String,
    detail: String,
    status: (String, i32),
    actions: &[&str],
) -> MRow {
    MRow {
        key: key.into(),
        title: title.into(),
        subtitle: subtitle.into(),
        detail: detail.into(),
        status: status.0.into(),
        tone: status.1,
        actions: strings(actions),
        selected: false,
    }
}

fn info(pairs: Vec<(&str, String)>) -> Vec<MInfo> {
    pairs
        .into_iter()
        .filter(|(_, v)| !v.is_empty())
        .map(|(l, v)| MInfo {
            label: l.into(),
            value: v.into(),
        })
        .collect()
}

pub fn install(window: &AppWindow, controller_port: u16, token_file: Option<PathBuf>) {
    let d = window.global::<CommunityData>();
    let (tx, rx) = mpsc::channel::<Req>();
    let weak = window.as_weak();
    let has_token = token_file.is_some();
    std::thread::Builder::new()
        .name("heimdall-community".into())
        .spawn(move || {
            let mut client = Client::new(controller_port, token_file);
            while let Ok(req) = rx.recv() {
                let body = req.body.as_ref().map(|b| b.to_string().into_bytes());
                let result = client.send(req.method, &req.path, body.as_deref());
                let weak = weak.clone();
                let tag = req.tag;
                if slint::invoke_from_event_loop(move || {
                    if let Some(window) = weak.upgrade() {
                        done(&window, tag, result);
                    }
                })
                .is_err()
                {
                    break;
                }
            }
        })
        .expect("spawn community thread");

    let state = State {
        tx,
        has_token,
        registry: Registry::default(),
        names: HashMap::new(),
        selected: None,
        chat: Vec::new(),
        cursor: None,
        chat_busy: false,
        online: Vec::new(),
        known: Vec::new(),
        known_next: None,
        known_model: Rc::new(VecModel::default()),
        presence_busy: false,
        presence_at: None,
        mutes: Vec::new(),
        pending: None,
        online_model: Rc::new(VecModel::default()),
        mutes_model: Rc::new(VecModel::default()),
        factions: Rc::new(VecModel::default()),
        faction_info: Rc::new(VecModel::default()),
        members: Rc::new(VecModel::default()),
        identity_info: Rc::new(VecModel::default()),
        players: Rc::new(VecModel::default()),
        chat_model: Rc::new(VecModel::default()),
    };
    d.set_factions(ModelRc::from(state.factions.clone()));
    d.set_faction_info(ModelRc::from(state.faction_info.clone()));
    d.set_members(ModelRc::from(state.members.clone()));
    d.set_identity_info(ModelRc::from(state.identity_info.clone()));
    d.set_players(ModelRc::from(state.players.clone()));
    d.set_chat(ModelRc::from(state.chat_model.clone()));
    d.set_online(ModelRc::from(state.online_model.clone()));
    d.set_known(ModelRc::from(state.known_model.clone()));
    d.set_mutes(ModelRc::from(state.mutes_model.clone()));
    // Nothing looked up yet: no state line (not "Not loaded yet").
    d.set_identity_state(st(2, "", ""));
    STATE.with(|s| *s.borrow_mut() = Some(state));

    let w = window.as_weak();
    d.on_load(move |section| {
        if let Some(window) = w.upgrade() {
            load(&window, section);
        }
    });
    let w = window.as_weak();
    d.on_look_up(move || {
        if let Some(window) = w.upgrade() {
            let steam = window
                .global::<CommunityData>()
                .get_lookup()
                .trim()
                .to_string();
            look_up(&window, &steam);
        }
    });
    let w = window.as_weak();
    d.on_row_action(move |list, key, action| {
        let Some(window) = w.upgrade() else { return };
        match (list.as_str(), action.as_str()) {
            ("factions", "Show members") => {
                with(|s| s.selected = Some(key.to_string()));
                render_registry(&window);
            }
            (_, "Look up") => {
                let d = window.global::<CommunityData>();
                d.set_section(2);
                d.set_lookup(key.clone());
                look_up(&window, &key);
            }
            (_, action @ ("Mute" | "Unmute")) => ask(&window, &key, action == "Mute"),
            _ => {}
        }
    });
    let w = window.as_weak();
    d.on_cancel(move || {
        let Some(window) = w.upgrade() else { return };
        with(|s| s.pending = None);
        window.global::<CommunityData>().set_confirm_text("".into());
        toast(&window, "Cancelled. Nothing was sent.");
    });
    let w = window.as_weak();
    d.on_confirm(move || {
        let Some(window) = w.upgrade() else { return };
        confirm(&window);
    });

    // Chat (every 2 s) and Online now (every 4 s): one read at a time, only
    // while that section is on screen.
    let w = window.as_weak();
    TIMER.with(|t| {
        t.start(
            slint::TimerMode::Repeated,
            Duration::from_secs(2),
            move || {
                let Some(window) = w.upgrade() else { return };
                if window.get_nav() != 7 || window.window().is_minimized() {
                    return;
                }
                match window.global::<CommunityData>().get_section() {
                    0 => {
                        let due = with(|s| {
                            s.presence_at
                                .is_none_or(|at| at.elapsed() >= PRESENCE_EVERY)
                        })
                        .unwrap_or(false);
                        if due {
                            poll_presence(&window);
                        }
                    }
                    3 => poll_chat(&window),
                    _ => {}
                }
            },
        )
    });
}

fn send(window: &AppWindow, tag: Tag, path: String) {
    request(window, tag, "GET", path, None);
}

fn request(window: &AppWindow, tag: Tag, method: &'static str, path: String, body: Option<Value>) {
    let ok = with(|s| {
        s.tx.send(Req {
            tag,
            method,
            path,
            body,
        })
        .is_ok()
    })
    .unwrap_or(false);
    if !ok {
        toast(window, "The players worker stopped. Restart the app.");
    }
}

pub fn load(window: &AppWindow, section: i32) {
    let d = window.global::<CommunityData>();
    match section {
        0 => {
            if with(|s| s.online.is_empty()).unwrap_or(true) {
                d.set_online_state(st(1, "", ""));
            }
            poll_presence(window);
        }
        1 | 2 => {
            d.set_factions_state(st(1, "", ""));
            send(window, Tag::Factions, "/v1/factions".into());
            if section == 2 {
                d.set_known_state(st(1, "", ""));
                send(window, Tag::Known(false), "/v1/identities?limit=100".into());
            }
        }
        // "Show more" on the identities list.
        5 => {
            if let Some(after) = with(|s| s.known_next.clone()).flatten() {
                send(
                    window,
                    Tag::Known(true),
                    format!("/v1/identities?after={}&limit=100", m::encode(&after)),
                );
            }
        }
        3 => {
            if with(|s| s.chat.is_empty()).unwrap_or(true) {
                d.set_chat_state(st(1, "", ""));
            }
            d.set_mutes_state(st(1, "", ""));
            send(window, Tag::Mutes, "/v1/commands/mutes".into());
            poll_chat(window);
        }
        _ => {}
    }
}

fn poll_presence(window: &AppWindow) {
    let go = with(|s| {
        if s.presence_busy {
            return false;
        }
        s.presence_busy = true;
        s.presence_at = Some(Instant::now());
        true
    })
    .unwrap_or(false);
    if go {
        send(window, Tag::Presence, "/v1/presence".into());
    }
}

/// The name to show for a Steam ID: from presence, chat or the registry.
fn display_name(s: &State, steam: &str) -> String {
    s.online
        .iter()
        .find(|o| o.steam == steam && !o.name.is_empty())
        .map(|o| o.name.clone())
        .or_else(|| {
            s.chat
                .iter()
                .rev()
                .find(|m| m.author == steam && !m.author_name.is_empty())
                .map(|m| m.author_name.clone())
        })
        .unwrap_or_else(|| name_of(s, steam))
}

fn ask(window: &AppWindow, steam: &str, mute: bool) {
    let d = window.global::<CommunityData>();
    let name = with(|s| display_name(s, steam)).unwrap_or_else(|| steam.to_string());
    let who = if name == steam {
        steam.to_string()
    } else {
        format!("{name} ({steam})")
    };
    with(|s| {
        s.pending = Some(Pending {
            steam: steam.to_string(),
            name: name.clone(),
            mute,
        })
    });
    d.set_confirm_mute(mute);
    if mute {
        d.set_mute_reason("".into());
        d.set_confirm_label("Mute".into());
        d.set_confirm_text(
            format!("Mute {who}? Their chat is refused on every server, and they are told privately, until the mute ends or you unmute them.")
                .into(),
        );
    } else {
        d.set_confirm_label("Unmute".into());
        d.set_confirm_text(format!("Unmute {who}? They can chat on every server again.").into());
    }
}

fn confirm(window: &AppWindow) {
    let d = window.global::<CommunityData>();
    let Some(p) = with(|s| s.pending.take()).flatten() else {
        return;
    };
    let path = format!("/v1/commands/mutes/{}", m::encode(&p.steam));
    if p.mute {
        match c::mute_request(&d.get_mute_reason(), &d.get_mute_duration(), m::now_ms()) {
            Err(why) => {
                // Keep the dialog open so the reason can be added.
                with(|s| s.pending = Some(p));
                toast(window, &why);
            }
            Ok(body) => {
                d.set_confirm_text("".into());
                toast(window, "Sending…");
                request(
                    window,
                    Tag::Write(format!("{} is muted", p.name)),
                    "PUT",
                    path,
                    Some(body),
                );
            }
        }
    } else {
        d.set_confirm_text("".into());
        toast(window, "Sending…");
        request(
            window,
            Tag::Write(format!("{} is unmuted", p.name)),
            "DELETE",
            path,
            None,
        );
    }
}

fn poll_chat(window: &AppWindow) {
    let next = with(|s| {
        if s.chat_busy {
            return None;
        }
        s.chat_busy = true;
        Some(s.cursor)
    })
    .flatten();
    let Some(cursor) = next else { return };
    match cursor {
        None => send(
            window,
            Tag::Chat { first: true },
            "/v1/chat?after=latest".into(),
        ),
        Some(after) => send(
            window,
            Tag::Chat { first: false },
            format!("/v1/chat?after={after}&wait=0"),
        ),
    }
}

fn look_up(window: &AppWindow, steam: &str) {
    let d = window.global::<CommunityData>();
    if !valid_steam_id(steam) {
        return toast(window, "Type a Steam ID (digits only).");
    }
    d.set_identity_state(st(1, "", ""));
    d.set_identity_title("".into());
    with(|s| s.identity_info.set_vec(Vec::new()));
    send(
        window,
        Tag::Lookup(steam.to_string()),
        format!("/v1/identities/{}", m::encode(steam)),
    );
}

fn done(window: &AppWindow, tag: Tag, result: Result<(u16, Value), String>) {
    let d = window.global::<CommunityData>();
    let has_token = with(|s| s.has_token).unwrap_or(false);
    match tag {
        Tag::Presence => {
            with(|s| s.presence_busy = false);
            match result.as_ref().map(|(_, v)| c::parse_presence(v)) {
                Ok(Some(p)) => {
                    d.set_online_summary(p.summary().into());
                    d.set_online_tone(match p.state.as_str() {
                        "available" => 1,
                        "warming" => 2,
                        _ => 3,
                    });
                    d.set_online_note(
                        if p.stale_nodes.is_empty() {
                            String::new()
                        } else {
                            format!(
                                "Not reporting for 45 s or more: {}. Their players are not listed.",
                                p.stale_nodes.join(", ")
                            )
                        }
                        .into(),
                    );
                    let available = p.state == "available";
                    with(|s| s.online = p.players);
                    render_online(window);
                    d.set_online_state(if available {
                        st(2, "", "")
                    } else {
                        // Never an empty list that reads as "nobody online".
                        st(
                            4,
                            "Not available yet",
                            "Who is online is not known right now",
                        )
                    });
                }
                Ok(None) => d.set_online_state(st(
                    3,
                    "Unexpected answer",
                    "The response did not have the documented shape",
                )),
                Err(error) => {
                    d.set_online_summary("".into());
                    d.set_online_state(failure(error, has_token));
                }
            }
        }
        Tag::Known(append) => match result.as_ref().map(|(_, v)| c::parse_identity_page(v)) {
            Ok(Some((page, next))) => {
                with(|s| {
                    if !append {
                        s.known.clear();
                    }
                    s.known.extend(page);
                    s.known_next = next;
                });
                d.set_known_state(st(2, "", ""));
                render_known(window);
            }
            Ok(None) => d.set_known_state(st(
                3,
                "Unexpected answer",
                "The response did not have the documented shape",
            )),
            Err(error) => {
                // Before L1's F3 merge the route is missing: "Not available yet".
                d.set_known_state(if error.starts_with("HTTP 404") || error.starts_with("HTTP 405") {
                    st(
                        4,
                        "Not available yet",
                        "This Controller cannot list every player yet. Look up a Steam ID above, or see the players in factions below",
                    )
                } else {
                    failure(error, has_token)
                });
                d.set_known_more(false);
            }
        },
        Tag::Mutes => match result.as_ref().map(|(_, v)| c::parse_mutes(v)) {
            Ok(Some(mutes)) => {
                with(|s| s.mutes = mutes);
                d.set_mutes_state(st(2, "", ""));
                render_mutes(window);
                render_chat(window);
                render_online(window);
            }
            Ok(None) => d.set_mutes_state(st(
                3,
                "Unexpected answer",
                "The response did not have the documented shape",
            )),
            Err(error) => d.set_mutes_state(failure(error, has_token)),
        },
        Tag::Write(message) => match result {
            Ok(_) => {
                toast(window, &format!("{message}."));
                send(window, Tag::Mutes, "/v1/commands/mutes".into());
            }
            Err(error) => toast(window, &crate::slint_maint::write_failure(&error)),
        },
        Tag::Factions => match result.as_ref().map(|(_, v)| c::parse_factions(v)) {
            Ok(Some(registry)) => {
                let unknown: Vec<String> = with(|s| {
                    s.registry = registry;
                    s.registry
                        .players()
                        .into_iter()
                        .map(|(steam, _, _)| steam)
                        .filter(|steam| !s.names.contains_key(steam))
                        .take(100)
                        .collect()
                })
                .unwrap_or_default();
                for steam in unknown {
                    let path = format!("/v1/identities/{}", m::encode(&steam));
                    send(window, Tag::Name(steam), path);
                }
                d.set_factions_state(st(2, "", ""));
                render_registry(window);
            }
            Ok(None) => d.set_factions_state(st(
                3,
                "Unexpected answer",
                "The response did not have the documented shape",
            )),
            Err(error) => {
                d.set_factions_state(failure(error, has_token));
                with(|s| {
                    s.factions.set_vec(Vec::new());
                    s.players.set_vec(Vec::new());
                });
            }
        },
        Tag::Name(steam) => {
            let name = match &result {
                Ok((_, v)) => c::parse_identity(v)
                    .map(|i| i.display_name)
                    .unwrap_or_default(),
                Err(_) => String::new(),
            };
            with(|s| s.names.insert(steam, name));
            render_registry(window);
        }
        Tag::Lookup(steam) => match result {
            Ok((_, v)) => match c::parse_identity(&v) {
                Some(identity) => {
                    with(|s| {
                        s.names
                            .insert(identity.steam.clone(), identity.display_name.clone())
                    });
                    render_identity(window, &identity);
                    d.set_identity_state(st(2, "", ""));
                }
                None => d.set_identity_state(st(
                    3,
                    "Unexpected answer",
                    "The response did not have the documented shape",
                )),
            },
            Err(error) if error.contains("unknown-identity") => d.set_identity_state(st(
                3,
                &format!("No player {steam} in the cluster"),
                "A server records a player the first time they join",
            )),
            Err(error) => d.set_identity_state(failure(&error, has_token)),
        },
        Tag::Chat { first } => {
            with(|s| s.chat_busy = false);
            match result.as_ref().map(|(_, v)| c::parse_chat(v)) {
                Ok(Some((messages, next))) => {
                    // (read the backlog next, new messages arrived)
                    let (again, added) = with(|s| {
                        if first {
                            // No backlog for `latest`: step back for recent history.
                            s.cursor = Some(c::backlog_cursor(next, CHAT_BACKLOG));
                            (next > 0, false)
                        } else {
                            s.cursor = Some(next);
                            let before = s.chat.last().map(|m| m.seq);
                            c::merge_chat(&mut s.chat, messages, CHAT_CAP);
                            (false, s.chat.last().map(|m| m.seq) != before)
                        }
                    })
                    .unwrap_or((false, false));
                    d.set_chat_status("Live".into());
                    d.set_chat_live(true);
                    if again {
                        poll_chat(window);
                    } else {
                        if d.get_chat_state().phase != 2 || added {
                            render_chat(window);
                        }
                        d.set_chat_state(st(2, "", ""));
                    }
                }
                Ok(None) => d.set_chat_state(st(
                    3,
                    "Unexpected answer",
                    "The response did not have the documented shape",
                )),
                Err(error) => {
                    if error.starts_with("HTTP 410") {
                        // The cursor fell out of the retained log: start again.
                        with(|s| s.cursor = None);
                        return;
                    }
                    let stale = with(|s| s.chat.is_empty()).unwrap_or(true);
                    d.set_chat_live(false);
                    d.set_chat_status("Not answering · retrying".into());
                    if stale {
                        d.set_chat_state(failure(error, has_token));
                    }
                }
            }
        }
    }
}

fn name_of(s: &State, steam: &str) -> String {
    match s.names.get(steam) {
        Some(name) if !name.is_empty() => name.clone(),
        _ => steam.to_string(),
    }
}

fn rank_tone(rank: &str) -> i32 {
    match rank {
        "founder" | "leader" => 1,
        "applicant" => 2,
        _ => 0,
    }
}

fn render_registry(window: &AppWindow) {
    let d = window.global::<CommunityData>();
    let now = m::now_ms();
    with(|s| {
        let reg = &s.registry;
        let factions: Vec<MRow> = reg
            .factions
            .iter()
            .map(|f| {
                let count = f.members.len();
                let mut r = row(
                    &f.id,
                    format!("[{}] {}", f.tag, f.name),
                    format!(
                        "{count} member{} · {}",
                        if count == 1 { "" } else { "s" },
                        if f.open_join {
                            "open to join"
                        } else {
                            "invite only"
                        }
                    ),
                    [reg.relations_text(&f.id), f.description.clone()]
                        .into_iter()
                        .filter(|t| !t.is_empty())
                        .collect::<Vec<_>>()
                        .join(" · "),
                    (String::new(), 0),
                    &["Show members"],
                );
                r.selected = s.selected.as_deref() == Some(f.id.as_str());
                r
            })
            .collect();
        s.factions.set_vec(factions);

        let players: Vec<MRow> = reg
            .players()
            .iter()
            .map(|(steam, tag, rank)| {
                let name = name_of(s, steam);
                row(
                    steam,
                    name.clone(),
                    if name == *steam {
                        format!("[{tag}]")
                    } else {
                        format!("{steam} · [{tag}]")
                    },
                    String::new(),
                    (rank.clone(), rank_tone(rank)),
                    &["Look up"],
                )
            })
            .collect();
        d.set_players_note(
            format!(
                "{} players across {} factions",
                players.len(),
                reg.factions.len()
            )
            .into(),
        );
        s.players.set_vec(players);

        match s
            .selected
            .as_ref()
            .and_then(|id| reg.factions.iter().find(|f| &f.id == id))
        {
            Some(f) => {
                d.set_faction_title(format!("[{}] {}", f.tag, f.name).into());
                let relations = reg.relations_text(&f.id);
                s.faction_info.set_vec(info(vec![
                    ("Tag", f.tag.clone()),
                    (
                        "Joining",
                        if f.open_join {
                            "Anyone may join".into()
                        } else {
                            "By invitation".into()
                        },
                    ),
                    (
                        "Relations",
                        if relations.is_empty() {
                            "At peace with everyone".into()
                        } else {
                            relations
                        },
                    ),
                    ("About", f.description.clone()),
                ]));
                let members: Vec<MRow> = f
                    .members
                    .iter()
                    .map(|mem| {
                        let name = name_of(s, &mem.steam);
                        row(
                            &mem.steam,
                            name.clone(),
                            format!(
                                "{}joined {}",
                                if name == mem.steam {
                                    String::new()
                                } else {
                                    format!("{} · ", mem.steam)
                                },
                                m::ago_ms(mem.joined_ms, now)
                            ),
                            String::new(),
                            (mem.rank.clone(), rank_tone(&mem.rank)),
                            &["Look up"],
                        )
                    })
                    .collect();
                s.members.set_vec(members);
            }
            None => {
                d.set_faction_title("".into());
                s.faction_info.set_vec(Vec::new());
                s.members.set_vec(Vec::new());
            }
        }
    });
}

fn render_identity(window: &AppWindow, i: &Identity) {
    let d = window.global::<CommunityData>();
    let now = m::now_ms();
    d.set_identity_title(
        if i.display_name.is_empty() {
            i.steam.clone()
        } else {
            i.display_name.clone()
        }
        .into(),
    );
    let rows = info(vec![
        ("Steam ID", i.steam.clone()),
        ("Faction", i.faction_text()),
        ("Reputation", i.reputation_text()),
        ("Limits", i.limits_text()),
        (
            "Last update",
            format!("{} by {}", m::ago_ms(i.updated_ms, now), i.updated_by),
        ),
    ]);
    with(|s| s.identity_info.set_vec(rows));
}

fn render_chat(_window: &AppWindow) {
    let now = m::now_ms();
    with(|s| {
        let items: Vec<ChatItem> = s
            .chat
            .iter()
            .rev()
            .map(|msg| ChatItem {
                seq: msg.seq.to_string().into(),
                author: if msg.author_name.is_empty() {
                    msg.author.clone()
                } else {
                    msg.author_name.clone()
                }
                .into(),
                steam: msg.author.clone().into(),
                node: msg.origin_node.clone().into(),
                time: m::ago_ms(msg.at_ms, now).into(),
                text: msg.text.clone().into(),
                muted: s.mutes.iter().any(|m| m.subject == msg.author),
            })
            .collect();
        s.chat_model.set_vec(items);
    });
}

fn render_online(_window: &AppWindow) {
    let now = m::now_ms();
    with(|s| {
        let rows: Vec<MRow> = s
            .online
            .iter()
            .map(|o| {
                let muted = s.mutes.iter().any(|m| m.subject == o.steam);
                let name = if o.name.is_empty() {
                    o.steam.clone()
                } else {
                    o.name.clone()
                };
                let tag = if o.tag.is_empty() {
                    String::new()
                } else {
                    format!(" · [{}]", o.tag)
                };
                let joined = match o.joined_ms {
                    Some(at) if now >= at => {
                        format!(" · online {}", crate::app::atlas::age(now - at))
                    }
                    _ => String::new(),
                };
                row(
                    &o.steam,
                    name,
                    format!("{}{tag}{joined}", o.node),
                    o.steam.clone(),
                    if muted {
                        ("muted".into(), 3)
                    } else {
                        (String::new(), 0)
                    },
                    if muted {
                        &["Look up", "Unmute"]
                    } else {
                        &["Look up", "Mute"]
                    },
                )
            })
            .collect();
        s.online_model.set_vec(rows);
    });
}

fn render_mutes(_window: &AppWindow) {
    let now = m::now_ms();
    with(|s| {
        let rows: Vec<MRow> = s
            .mutes
            .iter()
            .map(|mu| {
                let name = display_name(s, &mu.subject);
                row(
                    &mu.subject,
                    name.clone(),
                    format!(
                        "{}muted by {} {}",
                        if name == mu.subject {
                            String::new()
                        } else {
                            format!("{} · ", mu.subject)
                        },
                        mu.by,
                        m::ago_ms(mu.created_ms, now)
                    ),
                    mu.reason.clone(),
                    match mu.expires_ms {
                        Some(at) if at > now => (
                            format!("Until {} from now", crate::app::atlas::age(at - now)),
                            2,
                        ),
                        Some(_) => ("Ending".into(), 0),
                        None => ("Until unmuted".into(), 3),
                    },
                    &["Unmute"],
                )
            })
            .collect();
        s.mutes_model.set_vec(rows);
    });
}

fn render_known(window: &AppWindow) {
    let d = window.global::<CommunityData>();
    let now = m::now_ms();
    let (rows, more, count): (Vec<MRow>, bool, usize) = with(|s| {
        let rows = s
            .known
            .iter()
            .map(|k| {
                let name = if k.name.is_empty() {
                    k.steam.clone()
                } else {
                    k.name.clone()
                };
                let faction = match (&k.tag, &k.rank) {
                    (Some(t), Some(r)) => format!(" · [{t}] {r}"),
                    (Some(t), None) => format!(" · [{t}]"),
                    _ => String::new(),
                };
                let seen = match &k.last_seen_node {
                    Some(n) => format!("last seen on {n} {}", m::ago_ms(k.updated_ms, now)),
                    None => format!("updated by the operator {}", m::ago_ms(k.updated_ms, now)),
                };
                let online = s.online.iter().find(|o| o.steam == k.steam);
                row(
                    &k.steam,
                    name,
                    format!("{}{faction}", k.steam),
                    seen,
                    match online {
                        Some(o) => (format!("Online on {}", o.node), 1),
                        None => (String::new(), 0),
                    },
                    &["Look up"],
                )
            })
            .collect();
        (rows, s.known_next.is_some(), s.known.len())
    })
    .unwrap_or_default();
    d.set_known_more(more);
    d.set_known_note(
        if more {
            format!("Showing the first {count}, by Steam ID")
        } else {
            format!("{count} players, by Steam ID")
        }
        .into(),
    );
    with(|s| s.known_model.set_vec(rows));
}
