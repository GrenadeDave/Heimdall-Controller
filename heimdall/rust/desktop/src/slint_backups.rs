//! Settings → Backups (L3-14): binds the `backup-*` part of `SettingsData`.
//!
//! Same pattern as the other Settings tabs: one worker thread does every
//! Controller call (operator token), the form is checked in Rust first
//! (`app::backups`), and refusals are shown in plain words. Back up now
//! carries an `Idempotency-Key`. While a run is going, the status is read
//! again every few seconds as long as the tab is open.

use crate::app::backups::{self as b, Backup, BackupForm, Status};
use crate::app::client::Client;
use crate::app::idempotency::{self, Keys};
use crate::app::settings::ALL_SERVERS;
use crate::slint_servers::toast;
use crate::slint_settings::{BACKUPS, local, local_label};
use crate::{AppWindow, MInfo, MState, SettingsData};
use serde_json::Value;
use slint::{ComponentHandle, ModelRc, VecModel};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::{self, Sender};
use std::time::Duration;

type Answer = Result<(u16, Option<Value>), String>;

/// How often a running backup's status is read again.
const POLL: Duration = Duration::from_secs(3);

#[derive(Clone)]
enum Tag {
    Load(String),
    Status(String),
    Save(String),
    Clear(String),
    Now(String),
}

struct Req {
    tag: Tag,
    method: &'static str,
    path: String,
    body: Option<Value>,
    /// `(action, key)` for a write that must not happen twice.
    key: Option<(String, String)>,
}

struct State {
    tx: Sender<Req>,
    keys: Keys,
    has_token: bool,
    nodes: Vec<String>,
    /// The settings the form shows, with the node they were loaded for
    /// (`ALL_SERVERS` for the cluster row). Save and clear refuse when the
    /// picker no longer matches it (L9-12 #7).
    loaded: Option<(String, Backup)>,
    /// Each server's last status answer, for the picker's choice.
    statuses: BTreeMap<String, Status>,
    busy: usize,
    polling: bool,
    /// Servers whose run-status read answered a bare 404: the Controller has
    /// the settings routes but not capture-all yet (L1-18 before L2's job
    /// kind). Per node, and cleared by every load or refresh (L9-12 #8).
    capture_absent: BTreeSet<String>,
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

pub fn install(window: &AppWindow, controller_port: u16, token_file: Option<PathBuf>) {
    let (tx, rx) = mpsc::channel::<Req>();
    let weak = window.as_weak();
    let has_token = token_file.is_some();
    std::thread::Builder::new()
        .name("heimdall-backups".into())
        .spawn(move || {
            let mut controller = Client::new(controller_port, token_file);
            while let Ok(req) = rx.recv() {
                let bytes = req.body.as_ref().map(|b| b.to_string().into_bytes());
                let (answer, settled) = match &req.key {
                    Some((_, key)) => {
                        controller.exchange_keyed(req.method, &req.path, bytes.as_deref(), key)
                    }
                    None => (
                        controller.exchange(req.method, &req.path, bytes.as_deref()),
                        true,
                    ),
                };
                let action = req.key.map(|(action, _)| action);
                let weak = weak.clone();
                let tag = req.tag;
                if slint::invoke_from_event_loop(move || {
                    if let Some(action) = &action {
                        with(|st| st.keys.settle(action, settled));
                    }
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
        .expect("spawn backups thread");

    STATE.with(|cell| {
        *cell.borrow_mut() = Some(State {
            tx,
            keys: Keys::new(),
            has_token,
            nodes: Vec::new(),
            loaded: None,
            statuses: BTreeMap::new(),
            busy: 0,
            polling: false,
            capture_absent: BTreeSet::new(),
        })
    });

    let d = window.global::<SettingsData>();
    let w = window.as_weak();
    d.on_save_backup(move || {
        if let Some(window) = w.upgrade() {
            save(&window);
        }
    });
    let w = window.as_weak();
    d.on_backup_now(move || {
        if let Some(window) = w.upgrade() {
            back_up_now(&window);
        }
    });
    let w = window.as_weak();
    d.on_clear_backup(move || {
        if let Some(window) = w.upgrade() {
            clear(&window);
        }
    });
    let w = window.as_weak();
    d.on_backup_daily_edited(move || {
        if let Some(window) = w.upgrade() {
            daily_local(&window);
        }
    });
}

pub fn set_nodes(window: &AppWindow, nodes: &[String]) {
    with(|st| st.nodes = nodes.to_vec());
    let d = window.global::<SettingsData>();
    let current = d.get_backup_node().to_string();
    if current != ALL_SERVERS && !nodes.contains(&current) {
        // The picked server left the list: the form still holds its values
        // and revision, so read All servers again rather than let them be
        // saved as the cluster settings (L9-12 #7).
        d.set_backup_node(ALL_SERVERS.into());
        // Also while a read is pending: its answer is now for another server
        // and would be dropped, leaving the tab loading.
        let shown = with(|st| st.loaded.is_some()).unwrap_or(false);
        if shown || d.get_backup_state().phase == 1 {
            load(window);
        }
    }
}

fn node(window: &AppWindow) -> String {
    window
        .global::<SettingsData>()
        .get_backup_node()
        .to_string()
}

fn send(window: &AppWindow, tag: Tag, method: &'static str, path: String, body: Option<Value>) {
    let keyed = matches!(tag, Tag::Now(_));
    let counts = !matches!(tag, Tag::Load(_) | Tag::Status(_));
    let sent = with(|st| {
        if counts {
            st.busy += 1;
        }
        let key = keyed.then(|| {
            let action = idempotency::action(method, &path, body.as_ref());
            let key = st.keys.key_for(&action);
            (action, key)
        });
        st.tx
            .send(Req {
                tag,
                method,
                path,
                body,
                key,
            })
            .is_ok()
    })
    .unwrap_or(false);
    if !sent {
        toast(window, "The backups worker stopped. Restart the app.");
    }
    render_busy(window);
}

fn render_busy(window: &AppWindow) {
    let busy = with(|st| st.busy > 0).unwrap_or(false);
    window.global::<SettingsData>().set_backup_busy(busy);
}

pub fn load(window: &AppWindow) {
    let d = window.global::<SettingsData>();
    let node = node(window);
    with(|st| {
        st.loaded = None;
        st.statuses.clear();
        st.capture_absent.clear();
    });
    d.set_backup_capture_absent(false);
    d.set_backup_status(ModelRc::from(Rc::new(VecModel::<MInfo>::default())));
    d.set_backup_chip("".into());
    d.set_backup_cap_blocked("".into());
    d.set_backup_running(false);
    d.set_backup_problems("".into());
    let Some(path) = b::settings_path(&node) else {
        d.set_backup_state(st(
            4,
            "No server yet",
            "Backups are per server; none is known yet",
        ));
        return;
    };
    if !with(|st| st.has_token).unwrap_or(false) {
        d.set_backup_state(st(
            4,
            "Needs the operator token",
            "Start the app with --operator-token-file to change server settings",
        ));
        return;
    }
    d.set_backup_state(st(1, "", ""));
    send(window, Tag::Load(node), "GET", path, None);
}

/// Reads each shown server's run status: the picked server, or every known
/// server for All servers.
fn load_status(window: &AppWindow) {
    let node = node(window);
    let targets = if node == ALL_SERVERS {
        with(|st| st.nodes.clone()).unwrap_or_default()
    } else {
        vec![node]
    };
    for target in targets {
        if let Some(path) = b::capture_path(&target) {
            send(window, Tag::Status(target), "GET", path, None);
        }
    }
}

fn done(window: &AppWindow, tag: Tag, answer: Answer) {
    if !matches!(tag, Tag::Load(_) | Tag::Status(_)) {
        with(|st| st.busy = st.busy.saturating_sub(1));
        render_busy(window);
    }
    let current = node(window);
    match tag {
        // The owner picked another server meanwhile: this answer is stale.
        Tag::Load(ref n) if *n != current => {}
        Tag::Load(n) => loaded(window, n, answer),
        Tag::Status(n) => {
            let shown = current == ALL_SERVERS || n == current;
            match (shown, &answer) {
                (true, Ok((200, Some(value)))) => {
                    let mut status = b::parse_status(value);
                    status.node = n.clone();
                    with(|st| {
                        st.capture_absent.remove(&n);
                        st.statuses.insert(n, status);
                    });
                    render_status(window);
                }
                // A bare 404 (no error code): this Controller has no
                // capture-all route yet. Only for this server.
                (true, Ok((status, body))) if b::route_absent(*status, body.as_ref()) => {
                    with(|st| st.capture_absent.insert(n));
                    render_status(window);
                }
                _ => {}
            }
        }
        Tag::Save(n) => {
            if refused(window, &answer) {
                return;
            }
            let body = answer.ok().and_then(|(_, b)| b).unwrap_or(Value::Null);
            toast(
                window,
                &if body["unchanged"] == true {
                    "Nothing changed: the backup settings are already like this.".to_string()
                } else if n == ALL_SERVERS {
                    "Backup settings saved for all servers. Servers with their own settings keep them. They apply within 30 seconds; no restart needed.".to_string()
                } else {
                    format!(
                        "Backup settings saved for {n}. They apply within 30 seconds; no restart needed."
                    )
                },
            );
            if n == current {
                load(window);
            }
        }
        Tag::Clear(n) => {
            if refused(window, &answer) {
                return;
            }
            toast(
                window,
                &format!("{n} now uses the All servers backup settings."),
            );
            if n == current {
                load(window);
            }
        }
        Tag::Now(n) => {
            let text = match &answer {
                Ok((status, body)) => b::now_text(&n, *status, body.as_ref()),
                Err(error) => Err(format!("Not started: {error}")),
            };
            match text {
                Ok(text) => toast(window, &text),
                Err(text) => toast(window, &text),
            }
            if n == current {
                load_status(window);
            }
        }
    }
}

/// A refused save shows in the form's problem box. True when it was one.
fn refused(window: &AppWindow, answer: &Answer) -> bool {
    let text = match answer {
        Ok((status, _)) if (200..300).contains(status) => return false,
        Ok((status, body)) => b::sentence(*status, body.as_ref()),
        Err(error) => {
            toast(window, &format!("Not saved: {error}"));
            return true;
        }
    };
    window
        .global::<SettingsData>()
        .set_backup_problems(text.clone().into());
    toast(window, &format!("Not saved. {text}"));
    true
}

fn loaded(window: &AppWindow, node: String, answer: Answer) {
    let d = window.global::<SettingsData>();
    let value = match answer {
        Ok((200, Some(value))) => value,
        Ok((404, _)) => {
            return d.set_backup_state(st(
                4,
                "Not available yet",
                "This Controller has no backup schedules yet; they arrive with 0.2",
            ));
        }
        Ok((status, body)) => {
            return d.set_backup_state(st(3, "Couldn't load", &b::sentence(status, body.as_ref())));
        }
        Err(error) => return d.set_backup_state(st(3, "Can't reach the Controller", &error)),
    };
    let Some(backup) = b::parse_backup(&value) else {
        return d.set_backup_state(st(
            3,
            "Unexpected answer",
            "The Controller sent a shape this app doesn't know",
        ));
    };
    write_form(window, &b::backup_form(&backup));
    d.set_backup_source(b::source_text(&backup.source, &node).into());
    d.set_backup_own(node != ALL_SERVERS && backup.source == "node");
    with(|st| st.loaded = Some((node, backup)));
    d.set_backup_state(st(2, "", ""));
    daily_local(window);
    load_status(window);
}

fn write_form(window: &AppWindow, form: &BackupForm) {
    let d = window.global::<SettingsData>();
    d.set_backup_mode(form.mode.clone().into());
    d.set_backup_every(form.every_hours.clone().into());
    d.set_backup_daily(form.daily.clone().into());
    d.set_backup_before_restart(form.before_restart);
    d.set_backup_with_cleanup(form.with_cleanup);
    d.set_backup_cleanup_note(b::cleanup_note(form).into());
    d.set_backup_keep_count(form.keep_count.clone().into());
    d.set_backup_keep_days(form.keep_days.clone().into());
    d.set_backup_cap(form.cap_gib.clone().into());
}

fn read_form(window: &AppWindow) -> BackupForm {
    let d = window.global::<SettingsData>();
    BackupForm {
        mode: d.get_backup_mode().to_string(),
        every_hours: d.get_backup_every().to_string(),
        daily: d.get_backup_daily().to_string(),
        before_restart: d.get_backup_before_restart(),
        with_cleanup: d.get_backup_with_cleanup(),
        keep_count: d.get_backup_keep_count().to_string(),
        keep_days: d.get_backup_keep_days().to_string(),
        cap_gib: d.get_backup_cap().to_string(),
    }
}

/// "In your time: 05:00, 17:30" under the daily times (today's date, so
/// daylight saving is as it is today).
fn daily_local(window: &AppWindow) {
    let d = window.global::<SettingsData>();
    let text = match b::parse_daily(&d.get_backup_daily()) {
        Ok(times) => {
            let midnight = now_ms().div_euclid(86_400_000) * 86_400_000;
            let here: Vec<String> = times
                .iter()
                .filter_map(|t| {
                    let (h, m) = t.split_once(':')?;
                    let ms = midnight
                        + h.parse::<i64>().ok()? * 3_600_000
                        + m.parse::<i64>().ok()? * 60_000;
                    local(ms).get(11..).map(String::from)
                })
                .collect();
            if here.len() == times.len() && here != times {
                format!("In your time: {}", here.join(", "))
            } else {
                String::new()
            }
        }
        Err(_) => String::new(),
    };
    d.set_backup_daily_local(text.into());
}

fn render_status(window: &AppWindow) {
    let d = window.global::<SettingsData>();
    let node = node(window);
    let mode_off = d.get_backup_mode() == b::MODES[0];
    let statuses = with(|st| st.statuses.clone()).unwrap_or_default();
    let absent = capture_absent(&node);
    // L1-21 `backupPlugin: false`: Back up now can't run there either.
    let no_plugin = no_plugin(&node);
    d.set_backup_capture_absent(absent || no_plugin);
    if absent {
        let row = MInfo {
            label: "Back up now".into(),
            value: b::CAPTURE_ABSENT.into(),
        };
        d.set_backup_status(ModelRc::from(Rc::new(VecModel::from(vec![row]))));
        d.set_backup_chip("".into());
        d.set_backup_running(false);
        d.set_backup_cap_blocked("".into());
        return;
    }
    let mut rows = Vec::new();
    let mut running = false;
    let mut blocked = false;
    if no_plugin {
        rows.push(MInfo {
            label: "Back up now".into(),
            value: b::NO_PLUGIN.into(),
        });
    }
    if node == ALL_SERVERS {
        for (n, status) in &statuses {
            let (label, _) = b::chip(status);
            let lines = b::status_lines(status, false, &local_label);
            let last = lines
                .iter()
                .find(|(l, _)| l == "Running" || l == "Last backup")
                .map(|(_, v)| v.clone())
                .unwrap_or_default();
            let value = if status.running.is_none() && status.last.is_none() {
                label.to_string()
            } else {
                format!("{label}. {last}")
            };
            rows.push(MInfo {
                label: n.into(),
                value: value.into(),
            });
            running |= status.running.is_some();
            blocked |= status.cap_blocked;
        }
        let total = statuses.values().filter(|s| s.running.is_some()).count();
        d.set_backup_chip(
            match total {
                0 => String::new(),
                1 => "1 server backing up".into(),
                n => format!("{n} servers backing up"),
            }
            .into(),
        );
        d.set_backup_chip_tone(2);
    } else if let Some(status) = statuses.get(&node) {
        for (label, value) in b::status_lines(status, mode_off, &local_label) {
            rows.push(MInfo {
                label: label.into(),
                value: value.into(),
            });
        }
        let (label, tone) = b::chip(status);
        d.set_backup_chip(label.into());
        d.set_backup_chip_tone(tone);
        running = status.running.is_some();
        blocked = status.cap_blocked;
    }
    d.set_backup_status(ModelRc::from(Rc::new(VecModel::from(rows))));
    d.set_backup_running(running);
    d.set_backup_cap_blocked(
        if blocked {
            b::cap_blocked_text(&d.get_backup_cap())
        } else {
            String::new()
        }
        .into(),
    );
    if running {
        poll(window);
    }
}

/// One status read in `POLL`, if the tab is still open then.
fn poll(window: &AppWindow) {
    if with(|st| std::mem::replace(&mut st.polling, true)).unwrap_or(true) {
        return;
    }
    let weak = window.as_weak();
    slint::Timer::single_shot(POLL, move || {
        with(|st| st.polling = false);
        let Some(window) = weak.upgrade() else { return };
        if window.get_nav() == 8 && window.global::<SettingsData>().get_section() == BACKUPS {
            load_status(&window);
        }
    });
}

/// True when Back up now can't run for `node` on this Controller: its
/// capture-all read answered a bare 404 (for All servers: every known
/// server's did).
fn capture_absent(node: &str) -> bool {
    with(|st| b::capture_absent_for(node, &st.nodes, &st.capture_absent)).unwrap_or(false)
}

/// The picked server has no backup plugin (for All servers: none of them
/// has), as its last status read said.
fn no_plugin(node: &str) -> bool {
    with(|st| b::no_plugin_for(node, &st.nodes, &st.statuses)).unwrap_or(false)
}

/// The loaded settings when they belong to the picked server; otherwise
/// reloads and says why (L9-12 #7: never save one server's form as another's).
fn loaded_for(window: &AppWindow, node: &str) -> Option<Backup> {
    let loaded = with(|st| st.loaded.clone()).flatten();
    match loaded {
        Some((n, backup)) if n == node => Some(backup),
        Some(_) => {
            toast(
                window,
                "Not saved: the form was for another server. It has been read again for this one; check it, then save.",
            );
            load(window);
            None
        }
        None => {
            toast(window, "Load the backup settings first.");
            None
        }
    }
}

fn save(window: &AppWindow) {
    let d = window.global::<SettingsData>();
    let node = node(window);
    let Some(path) = b::settings_path(&node) else {
        return toast(window, "Choose a server first.");
    };
    let Some(loaded) = loaded_for(window, &node) else {
        return;
    };
    match b::check_backup(&read_form(window), &loaded) {
        Err(problems) => {
            d.set_backup_problems(problems.join("\n").into());
            toast(window, "Not saved yet: see the problems above.");
        }
        Ok(body) => {
            d.set_backup_problems("".into());
            send(window, Tag::Save(node), "PUT", path, Some(body));
        }
    }
}

fn clear(window: &AppWindow) {
    let node = node(window);
    if node == ALL_SERVERS {
        return;
    }
    let Some(path) = b::settings_path(&node) else {
        return;
    };
    let Some(loaded) = loaded_for(window, &node) else {
        return;
    };
    send(
        window,
        Tag::Clear(node),
        "PUT",
        path,
        Some(b::clear_body(&loaded)),
    );
}

fn back_up_now(window: &AppWindow) {
    let node = node(window);
    let Some(path) = b::capture_path(&node) else {
        return toast(window, "Choose a server first.");
    };
    // The button is off then too; this keeps a stray call from sending (L9-12 #9).
    if capture_absent(&node) {
        return toast(window, b::CAPTURE_ABSENT);
    }
    if no_plugin(&node) {
        return toast(window, b::NO_PLUGIN);
    }
    window.global::<SettingsData>().set_backup_running(true);
    send(window, Tag::Now(node), "POST", path, None);
}
