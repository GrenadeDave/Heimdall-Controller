//! Server settings page (L3-13): binds the `SettingsData` global.
//!
//! One worker thread does every Controller call (operator token). Each
//! section loads when it opens and on Refresh. A form is checked in Rust
//! first (`app::settings`); problems show in the page in plain words and
//! nothing is sent. A Controller refusal is shown the same way.

use crate::app::client::Client;
use crate::app::settings::{self as s, Catalog, KitForm, Refresh, RefreshForm};
use crate::slint_servers::toast;
use crate::{AppWindow, MInfo, MRow, MState, SettingsData, SwitchItem};
use serde_json::{Value, json};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::{self, Sender};

pub const KITS: i32 = 0;
pub const REFRESH: i32 = 1;
pub const LOBBY: i32 = 2;
pub const RULES: i32 = 3;
pub const PANEL: i32 = 4;
/// Settings → Backups (L3-14), run by `slint_backups`.
pub const BACKUPS: i32 = 6;
/// Settings → Arcade prizes (L3-16), run by `slint_prizes`.
pub const PRIZES: i32 = 5;

type Answer = Result<(u16, Option<Value>), String>;

#[derive(Clone)]
enum Tag {
    Load(i32),
    SaveKit(String),
    ToggleKit(String),
    DeleteKit(String),
    SaveRefresh,
    CheckSwaps,
    SaveLobby,
    /// `GET /v1/lobby`: each server's join address (L1-17).
    LobbyStatus,
    /// The rules text; the join setting follows on success.
    SaveMotd(Value),
    SaveJoin,
    SavePanel(String),
}

struct Req {
    tag: Tag,
    method: &'static str,
    path: String,
    body: Option<Value>,
}

struct State {
    tx: Sender<Req>,
    catalog: Option<Catalog>,
    /// The kit being edited (`None` while a new one is drafted).
    editing: Option<String>,
    /// The ID last filled in from the title, so typing a title keeps it in step
    /// until the operator types their own.
    suggested: String,
    refresh: Option<Refresh>,
    sources: Vec<(String, bool)>,
    delete: Option<(String, u64, String)>,
    nodes: Vec<String>,
    /// Servers whose join address the Controller has from enrolment (L1-17).
    join_automatic: Vec<String>,
    /// The keep limit as loaded, so a value over 168 set by command gets its
    /// own message instead of being sent (the Controller refuses it).
    panel_keep: Option<u64>,
    busy: usize,
    has_token: bool,
    kits: Rc<VecModel<MRow>>,
    refresh_info: Rc<VecModel<MInfo>>,
    source_rows: Rc<VecModel<SwitchItem>>,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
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

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// `YYYY-MM-DD HH:MM` in the operator's own time zone (with daylight saving
/// as it is on that date), or "" if Windows can't convert it.
pub(crate) fn local(ms: i64) -> String {
    use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows_sys::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    let Some(ticks) = ms
        .checked_add(11_644_473_600_000)
        .and_then(|m| m.checked_mul(10_000))
        .filter(|t| *t >= 0)
    else {
        return String::new();
    };
    let file = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    // SAFETY: plain out-parameters on the stack; a null zone means the
    // current one.
    unsafe {
        let mut utc: SYSTEMTIME = std::mem::zeroed();
        let mut here: SYSTEMTIME = std::mem::zeroed();
        if FileTimeToSystemTime(&file, &mut utc) == 0
            || SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut here) == 0
        {
            return String::new();
        }
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}",
            here.wYear, here.wMonth, here.wDay, here.wHour, here.wMinute
        )
    }
}

pub(crate) fn local_label(ms: i64) -> String {
    match local(ms) {
        t if t.is_empty() => format!("{} UTC", s::format_utc(ms)),
        t => format!("{t} your time"),
    }
}

fn row(
    key: &str,
    title: String,
    subtitle: String,
    detail: String,
    status: (&str, i32),
    actions: &[&str],
) -> MRow {
    MRow {
        key: key.into(),
        title: title.into(),
        subtitle: subtitle.into(),
        detail: detail.into(),
        status: status.0.into(),
        tone: status.1,
        actions: ModelRc::from(Rc::new(VecModel::from(
            actions
                .iter()
                .map(|a| SharedString::from(*a))
                .collect::<Vec<_>>(),
        ))),
        selected: false,
    }
}

pub fn install(window: &AppWindow, controller_port: u16, token_file: Option<PathBuf>) {
    let d = window.global::<SettingsData>();
    let kits = Rc::new(VecModel::default());
    let refresh_info = Rc::new(VecModel::default());
    let source_rows = Rc::new(VecModel::default());
    d.set_kits(ModelRc::from(kits.clone()));
    d.set_refresh_info(ModelRc::from(refresh_info.clone()));
    d.set_refresh_sources(ModelRc::from(source_rows.clone()));
    d.set_kits_note("What players can claim, and when".into());
    let (tx, rx) = mpsc::channel::<Req>();
    let weak = window.as_weak();
    let has_token = token_file.is_some();
    std::thread::Builder::new()
        .name("heimdall-settings".into())
        .spawn(move || {
            let mut controller = Client::new(controller_port, token_file);
            while let Ok(req) = rx.recv() {
                let bytes = req.body.as_ref().map(|b| b.to_string().into_bytes());
                let answer = controller.exchange(req.method, &req.path, bytes.as_deref());
                let weak = weak.clone();
                let tag = req.tag;
                if slint::invoke_from_event_loop(move || {
                    if let Some(window) = weak.upgrade() {
                        done(&window, tag, answer);
                    }
                })
                .is_err()
                {
                    break;
                }
            }
        })
        .expect("spawn settings thread");

    STATE.with(|cell| {
        *cell.borrow_mut() = Some(State {
            tx,
            catalog: None,
            editing: None,
            suggested: String::new(),
            refresh: None,
            sources: Vec::new(),
            delete: None,
            nodes: Vec::new(),
            join_automatic: Vec::new(),
            panel_keep: None,
            busy: 0,
            has_token,
            kits,
            refresh_info,
            source_rows,
        })
    });

    let w = window.as_weak();
    d.on_load(move |code| {
        if let Some(window) = w.upgrade() {
            load(&window, code);
        }
    });
    let w = window.as_weak();
    d.on_new_kit(move || {
        if let Some(window) = w.upgrade() {
            open_kit(&window, None);
        }
    });
    let w = window.as_weak();
    d.on_kit_edited(move || {
        if let Some(window) = w.upgrade() {
            kit_edited(&window);
        }
    });
    let w = window.as_weak();
    d.on_close_kit(move || {
        if let Some(window) = w.upgrade() {
            let d = window.global::<SettingsData>();
            d.set_kit_open(false);
            d.set_kit_problems("".into());
            with(|st| st.editing = None);
        }
    });
    let w = window.as_weak();
    d.on_save_kit(move || {
        if let Some(window) = w.upgrade() {
            save_kit(&window);
        }
    });
    let w = window.as_weak();
    d.on_row_action(move |list, key, action| {
        if let Some(window) = w.upgrade()
            && list == "kits"
        {
            kit_action(&window, &key, &action);
        }
    });
    d.on_source_toggled(move |index, on| {
        with(|st| {
            if let Some(source) = st.sources.get_mut(index as usize) {
                source.1 = on;
            }
            if let Some(mut item) = st.source_rows.row_data(index as usize) {
                item.on = on;
                st.source_rows.set_row_data(index as usize, item);
            }
        });
    });
    let w = window.as_weak();
    d.on_check_swaps(move || {
        if let Some(window) = w.upgrade() {
            check_swaps(&window);
        }
    });
    let w = window.as_weak();
    d.on_save_refresh(move || {
        if let Some(window) = w.upgrade() {
            save_refresh(&window);
        }
    });
    let w = window.as_weak();
    d.on_save_lobby(move || {
        if let Some(window) = w.upgrade() {
            save_lobby(&window);
        }
    });
    let w = window.as_weak();
    d.on_rules_edited(move || {
        if let Some(window) = w.upgrade() {
            rules_count(&window);
        }
    });
    let w = window.as_weak();
    d.on_save_rules(move || {
        if let Some(window) = w.upgrade() {
            save_rules(&window);
        }
    });
    let w = window.as_weak();
    d.on_save_panel(move || {
        if let Some(window) = w.upgrade() {
            save_panel(&window);
        }
    });
    let w = window.as_weak();
    d.on_confirm(move || {
        let Some(window) = w.upgrade() else { return };
        let d = window.global::<SettingsData>();
        d.set_confirm_text("".into());
        if let Some((id, revision, title)) = with(|st| st.delete.take()).flatten() {
            send(
                &window,
                Tag::DeleteKit(title),
                "DELETE",
                format!("/v1/kits/catalog/{id}?revision={revision}"),
                None,
            );
        }
    });
    let w = window.as_weak();
    d.on_cancel(move || {
        if let Some(window) = w.upgrade() {
            window.global::<SettingsData>().set_confirm_text("".into());
            with(|st| st.delete = None);
        }
    });
}

/// Server names the supervisor or the Atlas knows, for the lobby hint.
pub fn set_nodes(window: &AppWindow, nodes: Vec<String>) {
    let changed = with(|st| {
        let changed = st.nodes != nodes;
        st.nodes = nodes.clone();
        changed
    })
    .unwrap_or(false);
    if changed {
        let text = if nodes.is_empty() {
            String::new()
        } else {
            format!("Servers: {}", nodes.join(", "))
        };
        let d = window.global::<SettingsData>();
        d.set_lobby_known(text.into());
        let current = d.get_panel_node().to_string();
        if current != s::ALL_SERVERS && !nodes.contains(&current) {
            d.set_panel_node(s::ALL_SERVERS.into());
        }
        let mut choices = vec![SharedString::from(s::ALL_SERVERS)];
        choices.extend(nodes.iter().map(|n| SharedString::from(n.as_str())));
        d.set_panel_nodes(ModelRc::from(Rc::new(VecModel::from(choices))));
        if d.get_section() == PANEL && current.is_empty() {
            load(window, PANEL);
        }
        crate::slint_backups::set_nodes(window, &nodes);
        crate::slint_distance::set_nodes(window, &nodes);
    }
}

fn send(window: &AppWindow, tag: Tag, method: &'static str, path: String, body: Option<Value>) {
    let sent = with(|st| {
        if !matches!(tag, Tag::Load(_)) {
            st.busy += 1;
        }
        st.tx
            .send(Req {
                tag,
                method,
                path,
                body,
            })
            .is_ok()
    })
    .unwrap_or(false);
    if !sent {
        toast(window, "The settings worker stopped. Restart the app.");
    }
    render_busy(window);
}

fn render_busy(window: &AppWindow) {
    let busy = with(|st| st.busy > 0).unwrap_or(false);
    window.global::<SettingsData>().set_busy(busy);
}

fn set_state(window: &AppWindow, code: i32, state: MState) {
    let d = window.global::<SettingsData>();
    match code {
        KITS => d.set_kits_state(state),
        REFRESH => d.set_refresh_state(state),
        LOBBY => d.set_lobby_state(state),
        RULES => d.set_rules_state(state),
        PANEL => d.set_panel_state(state),
        _ => {}
    }
}

pub fn load(window: &AppWindow, code: i32) {
    if code == BACKUPS {
        return crate::slint_backups::load(window);
    }
    if code == PRIZES {
        return crate::slint_prizes::load(window);
    }
    if code == RULES {
        // L3-19: the distances sit beside the rules.
        crate::slint_distance::load(window);
    }
    let path = match code {
        KITS => "/v1/kits/catalog".to_string(),
        REFRESH => "/v1/refresh/settings".to_string(),
        LOBBY => "/v1/lobby/settings".to_string(),
        RULES => "/v1/commands/settings".to_string(),
        PANEL => {
            let node = window.global::<SettingsData>().get_panel_node().to_string();
            match s::panel_path(&node) {
                Some(path) => path,
                None => {
                    return set_state(
                        window,
                        PANEL,
                        st(
                            4,
                            "No server yet",
                            "The switches are per server; none is known yet",
                        ),
                    );
                }
            }
        }
        _ => return,
    };
    if !with(|st| st.has_token).unwrap_or(false) {
        set_state(
            window,
            code,
            st(
                4,
                "Needs the operator token",
                "Start the app with --operator-token-file to change server settings",
            ),
        );
        return;
    }
    set_state(window, code, st(1, "", ""));
    send(window, Tag::Load(code), "GET", path, None);
}

fn not_available(code: i32) -> &'static str {
    match code {
        KITS => "This Controller has no kits catalog yet (it arrives with L5-09)",
        REFRESH => "This Controller has no block refresh settings yet (L2-12)",
        LOBBY => "The restart lobby needs the Controller started with --player-transfer",
        PANEL => {
            "This Controller can't store the player panel switches yet; it needs a newer Controller"
        }
        _ => "This Controller doesn't have these settings yet",
    }
}

fn done(window: &AppWindow, tag: Tag, answer: Answer) {
    if !matches!(tag, Tag::Load(_)) {
        with(|st| st.busy = st.busy.saturating_sub(1));
        render_busy(window);
    }
    match tag {
        Tag::Load(code) => loaded(window, code, answer),
        Tag::SaveKit(title) => written(window, answer, KITS, |window, _| {
            toast(window, &format!("Saved {title}."));
            let d = window.global::<SettingsData>();
            d.set_kit_open(false);
            with(|st| st.editing = None);
        }),
        Tag::ToggleKit(text) | Tag::DeleteKit(text) => {
            written(window, answer, KITS, |window, _| {
                toast(window, &text);
            })
        }
        Tag::SaveRefresh => written(window, answer, REFRESH, |window, body| {
            // L2: a PUT equal to the stored settings is a no-op (same
            // revision, no jobs). Older Controllers never send `unchanged`.
            if body["unchanged"] == true {
                toast(
                    window,
                    "Nothing changed: block refresh is already set like this, so nothing was sent to the servers.",
                );
                return;
            }
            let jobs = match &body["configureJobs"] {
                Value::Array(a) => a.len(),
                Value::Object(o) => o.len(),
                v => v.as_u64().unwrap_or_default() as usize,
            };
            let servers = if jobs == 1 {
                "1 server".to_string()
            } else {
                format!("{jobs} servers")
            };
            toast(
                window,
                &format!(
                    "Block refresh saved (revision {}). Sent to {servers}.",
                    body["revision"]
                ),
            );
        }),
        Tag::CheckSwaps => swap_report(window, answer),
        Tag::LobbyStatus => {
            // An older Controller has no join addresses: show nothing extra.
            let join = match answer {
                Ok((200, Some(value))) => s::parse_join(&value),
                _ => s::JoinAddresses::default(),
            };
            let d = window.global::<SettingsData>();
            d.set_lobby_auto(join.lines.join("\n").into());
            d.set_lobby_warnings(join.warnings.join("\n").into());
            with(|state| state.join_automatic = join.automatic);
        }
        Tag::SaveLobby => written(window, answer, LOBBY, |window, _| {
            toast(window, "Restart lobby settings saved.");
        }),
        Tag::SaveMotd(join) => {
            if refusal(window, &answer, RULES) {
                return;
            }
            send(
                window,
                Tag::SaveJoin,
                "PUT",
                "/v1/commands/settings/join".into(),
                Some(join),
            );
        }
        Tag::SaveJoin => written(window, answer, RULES, |window, _| {
            toast(
                window,
                "Server rules saved. Servers pick them up within 30 seconds.",
            );
        }),
        Tag::SavePanel(node) => written(window, answer, PANEL, |window, _| {
            toast(
                window,
                &if node == s::ALL_SERVERS {
                    "Player panel default saved. Each server uses it from its next start, unless it has its own choice.".to_string()
                } else {
                    format!(
                        "Player panel saved for {node}. It takes effect the next time {node} starts."
                    )
                },
            );
        }),
    }
}

/// Shows a refusal in the section's problem box. True when it was one.
fn refusal(window: &AppWindow, answer: &Answer, code: i32) -> bool {
    let (status, body) = match answer {
        Ok((status, _)) if (200..300).contains(status) => return false,
        Ok((status, body)) => (*status, body.clone()),
        Err(error) => {
            toast(window, &format!("Not saved: {error}"));
            return true;
        }
    };
    let mut lines = vec![s::sentence(status, body.as_ref())];
    if let Some(body) = &body {
        lines.extend(s::refused_swaps(body));
    }
    let text = lines.join("\n");
    let d = window.global::<SettingsData>();
    match code {
        KITS => d.set_kit_problems(text.clone().into()),
        REFRESH => d.set_refresh_problems(text.clone().into()),
        LOBBY => d.set_lobby_problems(text.clone().into()),
        RULES => d.set_rules_problems(text.clone().into()),
        PANEL => d.set_panel_problems(text.clone().into()),
        _ => {}
    }
    toast(window, &format!("Not saved. {}", lines[0]));
    true
}

fn written(window: &AppWindow, answer: Answer, code: i32, ok: impl FnOnce(&AppWindow, &Value)) {
    if refusal(window, &answer, code) {
        return;
    }
    let body = answer.ok().and_then(|(_, b)| b).unwrap_or(Value::Null);
    ok(window, &body);
    load(window, code);
}

fn loaded(window: &AppWindow, code: i32, answer: Answer) {
    let value = match answer {
        Ok((200, Some(value))) => value,
        Ok((404, _)) => {
            return set_state(
                window,
                code,
                st(4, "Not available yet", not_available(code)),
            );
        }
        Ok((status, body)) => {
            return set_state(
                window,
                code,
                st(3, "Couldn't load", &s::sentence(status, body.as_ref())),
            );
        }
        Err(error) => return set_state(window, code, st(3, "Can't reach the Controller", &error)),
    };
    let d = window.global::<SettingsData>();
    let ok = match code {
        KITS => s::parse_catalog(&value)
            .map(|catalog| show_catalog(window, catalog))
            .is_some(),
        REFRESH => s::parse_refresh(&value)
            .map(|refresh| show_refresh(window, refresh))
            .is_some(),
        LOBBY => s::lobby_form(&value)
            .map(|form| {
                send(window, Tag::LobbyStatus, "GET", "/v1/lobby".into(), None);
                d.set_lobby_enabled(form.enabled);
                d.set_lobby_node(form.lobby_node.into());
                d.set_lobby_minutes(form.minutes.into());
                d.set_lobby_addresses(form.addresses.into());
                d.set_lobby_problems("".into());
            })
            .is_some(),
        RULES => s::rules_form(&value)
            .map(|form| {
                d.set_rules_text(form.text.into());
                d.set_rules_on_join(form.on_join);
                d.set_rules_wait(form.wait_seconds.into());
                d.set_rules_welcome(form.welcome.into());
                d.set_rules_problems("".into());
                rules_count(window);
            })
            .is_some(),
        PANEL => {
            let panel = s::parse_panel(&value);
            d.set_panel_fix(panel.fix);
            d.set_panel_games(panel.games);
            d.set_panel_source(panel.source.as_str().into());
            d.set_panel_keep(
                panel
                    .keep_hours
                    .map(|h| h.to_string())
                    .unwrap_or_default()
                    .into(),
            );
            d.set_panel_keep_note(s::panel_note(&panel).into());
            with(|state| state.panel_keep = panel.keep_hours);
            let [x, y, z] = panel
                .spawn
                .map_or([String::new(), String::new(), String::new()], |p| {
                    p.map(s::spawn_text)
                });
            d.set_panel_x(x.into());
            d.set_panel_y(y.into());
            d.set_panel_z(z.into());
            d.set_panel_problems("".into());
            true
        }
        _ => false,
    };
    set_state(
        window,
        code,
        if ok {
            st(2, "", "")
        } else {
            st(
                3,
                "Unexpected answer",
                "The Controller sent a shape this app doesn't know",
            )
        },
    );
}

// ---------------- Kits ----------------

fn show_catalog(window: &AppWindow, catalog: Catalog) {
    let now = now_ms();
    let rows: Vec<MRow> = catalog
        .kits
        .iter()
        .map(|kit| {
            let phase = s::phase_text(kit.season.as_ref(), kit.enabled, now, &local_label);
            let status = if !kit.enabled {
                ("Off", 0)
            } else {
                match kit.season.as_ref().map(|season| s::phase(season, now)) {
                    None | Some(s::Phase::Open { .. }) => ("Open", 1),
                    Some(s::Phase::Grace { .. }) => ("Grace", 2),
                    Some(s::Phase::ComingSoon { .. }) => ("Soon", 2),
                    Some(s::Phase::Hidden) => ("Out of season", 0),
                }
            };
            let toggle = if kit.enabled { "Turn off" } else { "Turn on" };
            row(
                &kit.id,
                kit.title.clone(),
                s::kit_line(kit),
                format!("{} · {}", kit.id, phase),
                status,
                &["Edit", toggle, "Delete…"],
            )
        })
        .collect();
    let d = window.global::<SettingsData>();
    let count = catalog.kits.len();
    d.set_kits_note(
        match count {
            0 => "What players can claim, and when".to_string(),
            1 => "1 kit of 64".to_string(),
            n => format!("{n} kits of 64"),
        }
        .into(),
    );
    with(|st| {
        st.kits.set_vec(rows);
        st.catalog = Some(catalog);
    });
}

fn find_kit(id: &str) -> Option<s::Kit> {
    with(|st| {
        st.catalog
            .as_ref()
            .and_then(|c| c.kits.iter().find(|k| k.id == id).cloned())
    })
    .flatten()
}

fn open_kit(window: &AppWindow, kit: Option<&s::Kit>) {
    let form = kit.map(s::form_from_kit).unwrap_or_default();
    let d = window.global::<SettingsData>();
    d.set_kit_heading(match kit {
        Some(kit) => format!("Edit {}", kit.title).into(),
        None => "New kit".into(),
    });
    d.set_kit_icon(match kit {
        Some(kit) if kit.has_icon => "Has an icon; it is kept when you save.".into(),
        _ => "".into(),
    });
    write_form(window, &form);
    with(|st| {
        st.editing = kit.map(|k| k.id.clone());
        st.suggested = String::new();
    });
    d.set_kit_problems("".into());
    d.set_kit_open(true);
    kit_edited(window);
}

fn write_form(window: &AppWindow, form: &KitForm) {
    let d = window.global::<SettingsData>();
    d.set_kit_new(form.is_new);
    d.set_kit_id(form.id.clone().into());
    d.set_kit_title(form.title.clone().into());
    d.set_kit_summary(form.summary.clone().into());
    d.set_kit_items(form.items.clone().into());
    d.set_kit_price(form.price.clone().into());
    d.set_kit_cooldown(form.cooldown.clone().into());
    d.set_kit_hours(form.cooldown_hours.clone().into());
    d.set_kit_rank(form.rank.clone().into());
    d.set_kit_seasonal(form.seasonal);
    d.set_kit_start(form.start.clone().into());
    d.set_kit_end(form.end.clone().into());
    d.set_kit_lead(form.lead_days.clone().into());
    d.set_kit_grace(form.grace_days.clone().into());
    d.set_kit_yearly(form.yearly);
    d.set_kit_enabled(form.enabled);
}

fn read_form(window: &AppWindow) -> KitForm {
    let d = window.global::<SettingsData>();
    KitForm {
        id: d.get_kit_id().to_string(),
        is_new: d.get_kit_new(),
        title: d.get_kit_title().to_string(),
        summary: d.get_kit_summary().to_string(),
        items: d.get_kit_items().to_string(),
        price: d.get_kit_price().to_string(),
        cooldown: d.get_kit_cooldown().to_string(),
        cooldown_hours: d.get_kit_hours().to_string(),
        rank: d.get_kit_rank().to_string(),
        seasonal: d.get_kit_seasonal(),
        start: d.get_kit_start().to_string(),
        end: d.get_kit_end().to_string(),
        lead_days: d.get_kit_lead().to_string(),
        grace_days: d.get_kit_grace().to_string(),
        yearly: d.get_kit_yearly(),
        enabled: d.get_kit_enabled(),
    }
}

/// After any edit: keep a new kit's ID in step with its title, show the
/// dates in local time, and the phase "now".
fn kit_edited(window: &AppWindow) {
    let d = window.global::<SettingsData>();
    let form = read_form(window);
    if form.is_new {
        let suggestion = s::suggest_id(&form.title);
        let follow = with(|st| {
            let follow = form.id.is_empty() || form.id == st.suggested;
            if follow {
                st.suggested = suggestion.clone();
            }
            follow
        })
        .unwrap_or(false);
        if follow && form.id != suggestion {
            d.set_kit_id(suggestion.into());
        }
    }
    let start = s::parse_utc(&form.start);
    let end = s::parse_utc(&form.end);
    d.set_kit_start_local(start.map(local_label).unwrap_or_default().into());
    d.set_kit_end_local(end.map(local_label).unwrap_or_default().into());
    let lead = form.lead_days.trim().parse::<f64>().unwrap_or(3.0);
    let grace = form.grace_days.trim().parse::<f64>().unwrap_or(1.0);
    let season = match (form.seasonal, start, end) {
        (false, _, _) => None,
        (true, Some(start), Some(end)) if end > start => Some(s::Season {
            start,
            end,
            lead_seconds: (lead * 86_400.0) as i64,
            grace_seconds: (grace * 86_400.0) as i64,
            yearly: form.yearly,
        }),
        (true, _, _) => {
            d.set_kit_phase("set both dates to see when it shows".into());
            return;
        }
    };
    d.set_kit_phase(s::phase_text(season.as_ref(), form.enabled, now_ms(), &local_label).into());
}

fn save_kit(window: &AppWindow) {
    let d = window.global::<SettingsData>();
    let form = read_form(window);
    let editing = with(|st| st.editing.clone()).flatten();
    let existing = editing.as_deref().and_then(find_kit);
    let count = with(|st| st.catalog.as_ref().map_or(0, |c| c.kits.len())).unwrap_or(0);
    match s::check_kit(&form, existing.as_ref(), count) {
        Err(problems) => {
            d.set_kit_problems(problems.join("\n").into());
            toast(window, "Not saved yet: see the problems in the form.");
        }
        Ok((id, body)) => {
            if form.is_new && find_kit(&id).is_some() {
                d.set_kit_problems(
                    format!("A kit with the ID {id} already exists. Choose another ID.").into(),
                );
                return;
            }
            d.set_kit_problems("".into());
            send(
                window,
                Tag::SaveKit(form.title.clone()),
                "PUT",
                format!("/v1/kits/catalog/{id}"),
                Some(body),
            );
        }
    }
}

fn kit_action(window: &AppWindow, id: &str, action: &str) {
    let Some(kit) = find_kit(id) else { return };
    match action {
        "Edit" => open_kit(window, Some(&kit)),
        "Turn off" | "Turn on" => {
            let text = if kit.enabled {
                format!("{} is off: players no longer see it.", kit.title)
            } else {
                format!("{} is on.", kit.title)
            };
            send(
                window,
                Tag::ToggleKit(text),
                "PUT",
                format!("/v1/kits/catalog/{}", kit.id),
                Some(s::toggle_body(&kit)),
            );
        }
        "Delete…" => {
            let d = window.global::<SettingsData>();
            d.set_confirm_text(
                format!(
                    "Delete the kit {}? Players can no longer claim it. Its past claims stay in the log.",
                    kit.title
                )
                .into(),
            );
            d.set_confirm_label("Delete kit".into());
            with(|st| {
                st.delete = Some((
                    kit.id.clone(),
                    kit.revision,
                    format!("Deleted {}.", kit.title),
                ))
            });
        }
        _ => {}
    }
}

// ---------------- Block refresh ----------------

fn show_refresh(window: &AppWindow, refresh: Refresh) {
    let form = s::refresh_form(&refresh);
    let d = window.global::<SettingsData>();
    d.set_refresh_enabled(form.enabled);
    d.set_refresh_mode(form.mode.clone().into());
    d.set_refresh_inventories(form.inventories);
    d.set_refresh_swaps(form.swaps.clone().into());
    d.set_refresh_problems("".into());
    d.set_refresh_report("".into());
    let overrides = refresh.settings["nodes"]
        .as_object()
        .map(|nodes| {
            nodes
                .iter()
                .map(|(node, o)| {
                    let on = match o["enabled"].as_bool() {
                        Some(true) => "on",
                        Some(false) => "off",
                        None => "as above",
                    };
                    let mode = o["mode"].as_str().unwrap_or("same mode");
                    format!("{node}: {on}, {mode}")
                })
                .collect::<Vec<_>>()
                .join("; ")
        })
        .unwrap_or_default();
    let mut info = vec![
        MInfo {
            label: "Saved".into(),
            value: if refresh.revision == 0 || refresh.updated_ms == 0 {
                "Never; these are the defaults".into()
            } else {
                format!(
                    "Revision {}, {}",
                    refresh.revision,
                    local_label(refresh.updated_ms)
                )
                .into()
            },
        },
        MInfo {
            label: "Preview saved".into(),
            value: if refresh.ever_previewed {
                "Yes, so Apply is allowed"
            } else {
                "Not yet"
            }
            .into(),
        },
    ];
    if !overrides.is_empty() {
        info.push(MInfo {
            label: "Per server".into(),
            value: format!("{overrides} (kept as they are)").into(),
        });
    }
    let rows: Vec<SwitchItem> = form
        .sources
        .iter()
        .map(|(source, on)| SwitchItem {
            key: source.into(),
            label: s::source_label(source).into(),
            on: *on,
        })
        .collect();
    with(|st| {
        st.refresh_info.set_vec(info);
        st.source_rows.set_vec(rows);
        st.sources = form.sources.clone();
        st.refresh = Some(refresh);
    });
}

fn read_refresh(window: &AppWindow) -> Option<(RefreshForm, Refresh)> {
    let d = window.global::<SettingsData>();
    let (sources, loaded) = with(|st| (st.sources.clone(), st.refresh.clone()))?;
    Some((
        RefreshForm {
            enabled: d.get_refresh_enabled(),
            mode: d.get_refresh_mode().to_string(),
            inventories: d.get_refresh_inventories(),
            sources,
            swaps: d.get_refresh_swaps().to_string(),
            node_overrides: 0,
        },
        loaded?,
    ))
}

fn save_refresh(window: &AppWindow) {
    let Some((form, loaded)) = read_refresh(window) else {
        return;
    };
    let d = window.global::<SettingsData>();
    match s::check_refresh(&form, &loaded) {
        Err(problems) => {
            d.set_refresh_problems(problems.join("\n").into());
            toast(window, "Not saved yet: see the problems above Save.");
        }
        Ok(body) => {
            d.set_refresh_problems("".into());
            send(
                window,
                Tag::SaveRefresh,
                "PUT",
                "/v1/refresh/settings".into(),
                Some(body),
            );
        }
    }
}

fn check_swaps(window: &AppWindow) {
    let Some((form, loaded)) = read_refresh(window) else {
        return;
    };
    let d = window.global::<SettingsData>();
    match s::parse_swaps(&form.swaps, &loaded.sources) {
        Err(problems) => d.set_refresh_report(problems.join("\n").into()),
        Ok(swaps) if swaps.is_empty() => d.set_refresh_report("No rules to check.".into()),
        Ok(swaps) => {
            d.set_refresh_report("Checking…".into());
            send(
                window,
                Tag::CheckSwaps,
                "POST",
                "/v1/refresh/swaps/validate".into(),
                Some(json!({ "swaps": swaps })),
            );
        }
    }
}

fn swap_report(window: &AppWindow, answer: Answer) {
    let d = window.global::<SettingsData>();
    let text = match answer {
        Ok((200, Some(body))) => {
            let refused = s::refused_swaps(&body);
            let servers = body["report"]["nodes"].as_object().map_or(0, |n| n.len());
            if !refused.is_empty() {
                format!("These rules don't fit:\n{}", refused.join("\n"))
            } else if servers == 0 {
                "No server has sent its block list yet, so the rules can't be checked. Each server sends one when it runs a catalog job.".into()
            } else if body["accepted"].as_bool() == Some(true) {
                format!("Every rule fits on all {servers} servers with a block list.")
            } else {
                "The Controller didn't accept the rules.".into()
            }
        }
        Ok((status, body)) => {
            let mut lines = vec![s::sentence(status, body.as_ref())];
            if let Some(body) = &body {
                lines.extend(s::refused_swaps(body));
            }
            lines.join("\n")
        }
        Err(error) => format!("Can't reach the Controller: {error}"),
    };
    d.set_refresh_report(text.into());
}

// ---------------- Lobby and rules ----------------

fn save_lobby(window: &AppWindow) {
    let d = window.global::<SettingsData>();
    let form = s::LobbyForm {
        enabled: d.get_lobby_enabled(),
        lobby_node: d.get_lobby_node().to_string(),
        minutes: d.get_lobby_minutes().to_string(),
        addresses: d.get_lobby_addresses().to_string(),
    };
    let automatic = with(|state| state.join_automatic.clone()).unwrap_or_default();
    match s::check_lobby(&form, &automatic) {
        Err(problems) => {
            d.set_lobby_problems(problems.join("\n").into());
            toast(window, "Not saved yet: see the problems above Save.");
        }
        Ok(body) => {
            d.set_lobby_problems("".into());
            send(
                window,
                Tag::SaveLobby,
                "PUT",
                "/v1/lobby/settings".into(),
                Some(body),
            );
        }
    }
}

fn rules_count(window: &AppWindow) {
    let d = window.global::<SettingsData>();
    let count = d.get_rules_text().replace("\r\n", "\n").chars().count();
    d.set_rules_count(
        format!(
            "{} / {} characters",
            s::group(count as u64),
            s::group(s::MAX_RULES_CHARS as u64)
        )
        .into(),
    );
}

fn save_rules(window: &AppWindow) {
    let d = window.global::<SettingsData>();
    let form = s::RulesForm {
        text: d.get_rules_text().to_string(),
        on_join: d.get_rules_on_join(),
        wait_seconds: d.get_rules_wait().to_string(),
        welcome: d.get_rules_welcome().to_string(),
    };
    match s::check_rules(&form) {
        Err(problems) => {
            d.set_rules_problems(problems.join("\n").into());
            toast(window, "Not saved yet: see the problems above Save.");
        }
        Ok((motd, join)) => {
            d.set_rules_problems("".into());
            send(
                window,
                Tag::SaveMotd(join),
                "PUT",
                "/v1/commands/motd".into(),
                Some(motd),
            );
        }
    }
}

fn save_panel(window: &AppWindow) {
    let d = window.global::<SettingsData>();
    let node = d.get_panel_node().to_string();
    let Some(path) = s::panel_path(&node) else {
        return toast(window, "Choose a server first.");
    };
    let (x, y, z) = (d.get_panel_x(), d.get_panel_y(), d.get_panel_z());
    match s::check_panel(
        d.get_panel_fix(),
        d.get_panel_games(),
        [x.as_str(), y.as_str(), z.as_str()],
        d.get_panel_keep().as_str(),
        with(|state| state.panel_keep).flatten(),
    ) {
        Err(problems) => d.set_panel_problems(problems.join("\n").into()),
        Ok(body) => {
            d.set_panel_problems("".into());
            send(window, Tag::SavePanel(node), "PUT", path, Some(body));
        }
    }
}
