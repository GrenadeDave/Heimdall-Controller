//! Settings → Server rules → View and sync distance (L3-19): binds the
//! `distance-*` part of `SettingsData` to L4-27's `/v1/world/distance`.
//!
//! Same pattern as the other Settings tabs: one worker thread does the
//! Controller calls (operator token), the model is `app::distance`, and
//! refusals are said in words (a 400 under its box). A 409 is never retried:
//! the section reads the values again and says so, and the owner saves again
//! if they still want the change. An answer for a server that is no longer
//! the one shown is dropped.

use crate::app::client::Client;
use crate::app::distance::{self as dist, Distance};
use crate::app::maintenance::encode;
use crate::app::settings::ALL_SERVERS;
use crate::slint_servers::toast;
use crate::slint_settings::local_label;
use crate::{AppWindow, MInfo, MState, SettingsData};
use serde_json::Value;
use slint::{ComponentHandle, ModelRc, VecModel};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::{self, Sender};

type Answer = Result<(u16, Option<Value>), String>;

#[derive(Clone)]
enum Tag {
    Load(String),
    Save(String, bool),
}

struct Req {
    tag: Tag,
    method: &'static str,
    path: String,
    body: Option<Value>,
}

struct State {
    tx: Sender<Req>,
    has_token: bool,
    loaded: Option<Distance>,
    busy: bool,
    /// Shown in the problem box once the next read lands (after a 409).
    after_load: Option<String>,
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

pub fn install(window: &AppWindow, controller_port: u16, token_file: Option<PathBuf>) {
    let (tx, rx) = mpsc::channel::<Req>();
    let weak = window.as_weak();
    let has_token = token_file.is_some();
    std::thread::Builder::new()
        .name("heimdall-distance".into())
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
        .expect("spawn distance thread");

    STATE.with(|cell| {
        *cell.borrow_mut() = Some(State {
            tx,
            has_token,
            loaded: None,
            busy: false,
            after_load: None,
        })
    });

    let d = window.global::<SettingsData>();
    let w = window.as_weak();
    d.on_load_distance(move || {
        if let Some(window) = w.upgrade() {
            load(&window);
        }
    });
    let w = window.as_weak();
    d.on_distance_edited(move || {
        if let Some(window) = w.upgrade() {
            render(&window);
        }
    });
    let w = window.as_weak();
    d.on_save_distance(move || {
        if let Some(window) = w.upgrade() {
            save(&window, false);
        }
    });
    let w = window.as_weak();
    d.on_clear_distance(move || {
        if let Some(window) = w.upgrade() {
            save(&window, true);
        }
    });
}

/// The server picked: `None` for All servers.
fn node(window: &AppWindow) -> Option<String> {
    let n = window
        .global::<SettingsData>()
        .get_distance_node()
        .to_string();
    (!n.is_empty() && n != ALL_SERVERS).then_some(n)
}

fn path(node: Option<&str>) -> String {
    match node {
        Some(n) => format!("{}?node={}", dist::PATH, encode(n)),
        None => dist::PATH.to_string(),
    }
}

/// The servers list changed: a server that left falls back to All servers.
pub fn set_nodes(window: &AppWindow, nodes: &[String]) {
    let d = window.global::<SettingsData>();
    let current = d.get_distance_node().to_string();
    if current != ALL_SERVERS && !nodes.contains(&current) {
        d.set_distance_node(ALL_SERVERS.into());
        let shown = with(|st| st.loaded.is_some()).unwrap_or(false);
        if shown || d.get_distance_state().phase == 1 {
            load(window);
        }
    }
}

fn send(window: &AppWindow, tag: Tag, method: &'static str, path: String, body: Option<Value>) {
    let sent = with(|st| {
        if matches!(tag, Tag::Save(..)) {
            st.busy = true;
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
        toast(window, "The distance worker stopped. Restart the app.");
    }
    render_busy(window);
}

fn render_busy(window: &AppWindow) {
    let busy = with(|st| st.busy).unwrap_or(false);
    window.global::<SettingsData>().set_distance_busy(busy);
}

pub fn load(window: &AppWindow) {
    let d = window.global::<SettingsData>();
    with(|st| st.loaded = None);
    d.set_distance_problems("".into());
    d.set_distance_chip("".into());
    if !with(|st| st.has_token).unwrap_or(false) {
        d.set_distance_state(st(
            4,
            "Needs the operator token",
            "Start the app with --operator-token-file to change distances",
        ));
        return;
    }
    d.set_distance_state(st(1, "", ""));
    let n = node(window);
    send(
        window,
        Tag::Load(n.clone().unwrap_or_default()),
        "GET",
        path(n.as_deref()),
        None,
    );
}

fn done(window: &AppWindow, tag: Tag, answer: Answer) {
    let d = window.global::<SettingsData>();
    let shown = node(window).unwrap_or_default();
    match tag {
        Tag::Load(n) if n != shown => {}
        Tag::Load(_) => loaded(window, answer),
        Tag::Save(n, cleared) => {
            with(|st| st.busy = false);
            render_busy(window);
            let place = if n.is_empty() {
                "all servers".to_string()
            } else {
                n.clone()
            };
            match answer {
                Ok((200, body)) => {
                    let same = body.as_ref().is_some_and(|b| b["unchanged"] == true);
                    toast(
                        window,
                        &if same {
                            "Nothing changed: the distances were already like this.".to_string()
                        } else if cleared {
                            format!("Cleared for {place}. It applies at the next restart.")
                        } else {
                            format!("Saved for {place}. It applies at the next restart.")
                        },
                    );
                    if n == shown {
                        load(window);
                    }
                }
                Ok((409, body)) => {
                    let (text, _) = dist::refusal(409, body.as_ref());
                    with(|st| st.after_load = Some(text.clone()));
                    toast(window, &format!("Not saved. {text}"));
                    if n == shown {
                        load(window);
                    }
                }
                Ok((status, body)) => {
                    let (text, field) = dist::refusal(status, body.as_ref());
                    if n == shown {
                        match field.as_str() {
                            dist::VIEW => d.set_distance_view_error(text.clone().into()),
                            dist::SYNC => d.set_distance_sync_error(text.clone().into()),
                            _ => d.set_distance_problems(text.clone().into()),
                        }
                    }
                    toast(window, &format!("Not saved. {text}"));
                }
                Err(error) => toast(window, &format!("Not saved: {error}")),
            }
        }
    }
}

fn loaded(window: &AppWindow, answer: Answer) {
    let d = window.global::<SettingsData>();
    let value = match answer {
        Ok((200, Some(value))) => value,
        Ok((404, body)) if body.as_ref().is_some_and(|b| b["error"] == "unknown-node") => {
            let (text, _) = dist::refusal(404, body.as_ref());
            return d.set_distance_state(st(4, "Not known yet", &text));
        }
        Ok((404, _)) => {
            return d.set_distance_state(st(
                4,
                "Not available yet",
                "This Controller has no distance settings yet; they arrive with L4-27",
            ));
        }
        Ok((status, body)) => {
            let (text, _) = dist::refusal(status, body.as_ref());
            return d.set_distance_state(st(3, "Couldn't load", &text));
        }
        Err(error) => return d.set_distance_state(st(3, "Can't reach the Controller", &error)),
    };
    let Some(loaded) = dist::parse(&value) else {
        return d.set_distance_state(st(
            3,
            "Unexpected answer",
            "The Controller sent a shape this app doesn't know",
        ));
    };
    let form = dist::form_of(&loaded);
    d.set_distance_view(form.view.into());
    d.set_distance_sync(form.sync.into());
    d.set_distance_view_label(dist::label("View distance", &loaded.view).into());
    d.set_distance_sync_label(dist::label("Sync distance", &loaded.sync).into());
    d.set_distance_source(dist::source_text(&loaded).into());
    d.set_distance_own(dist::has_own_row(&loaded));
    let rows: Vec<MInfo> = dist::info(&loaded, &local_label)
        .into_iter()
        .map(|(label, value)| MInfo {
            label: label.into(),
            value: value.into(),
        })
        .collect();
    d.set_distance_info(ModelRc::from(Rc::new(VecModel::from(rows))));
    d.set_distance_problems(
        with(|st| st.after_load.take())
            .flatten()
            .unwrap_or_default()
            .into(),
    );
    with(|st| st.loaded = Some(loaded));
    d.set_distance_state(st(2, "", ""));
    render(window);
}

fn form(window: &AppWindow) -> dist::Form {
    let d = window.global::<SettingsData>();
    dist::Form {
        view: d.get_distance_view().trim().to_string(),
        sync: d.get_distance_sync().trim().to_string(),
    }
}

/// The problems and warnings under each box, and the chip.
fn render(window: &AppWindow) {
    let d = window.global::<SettingsData>();
    let Some(loaded) = with(|st| st.loaded.clone()).flatten() else {
        return;
    };
    let f = form(window);
    let empty = f.view.is_empty() && f.sync.is_empty();
    let checked = dist::check(&f, &loaded);
    let (view_warn, sync_warn) = checked
        .values
        .map(|v| dist::warnings(&v, &loaded))
        .unwrap_or_default();
    // Empty boxes on a screen with nothing saved aren't a problem yet.
    let quiet = empty && !dist::has_own_row(&loaded);
    d.set_distance_view_error(if quiet {
        "".into()
    } else {
        checked.view_error.into()
    });
    d.set_distance_sync_error(if quiet {
        "".into()
    } else {
        checked.sync_error.into()
    });
    d.set_distance_view_warn(view_warn.into());
    d.set_distance_sync_warn(sync_warn.into());
    let (chip, tone) = match checked.values {
        Some(v) if dist::unchanged(&v, &loaded) => ("Saved".to_string(), 1),
        _ if quiet => (String::new(), 0),
        _ => ("Not saved yet".to_string(), 2),
    };
    d.set_distance_chip(chip.into());
    d.set_distance_chip_tone(tone);
}

fn save(window: &AppWindow, clear: bool) {
    let d = window.global::<SettingsData>();
    let Some(loaded) = with(|st| st.loaded.clone()).flatten() else {
        return toast(window, "Load the distances first.");
    };
    if with(|st| st.busy).unwrap_or(false) {
        return;
    }
    let n = node(window);
    let body = if clear {
        dist::put_body(None, loaded.revision)
    } else {
        let checked = dist::check(&form(window), &loaded);
        let Some(values) = checked.values else {
            d.set_distance_view_error(checked.view_error.into());
            d.set_distance_sync_error(checked.sync_error.into());
            return toast(window, "Not saved: fix the distances marked in red first.");
        };
        if dist::unchanged(&values, &loaded) {
            return toast(
                window,
                "Nothing changed: the distances are already like this.",
            );
        }
        dist::put_body(Some(&values), loaded.revision)
    };
    d.set_distance_problems("".into());
    send(
        window,
        Tag::Save(n.clone().unwrap_or_default(), clear),
        "PUT",
        path(n.as_deref()),
        Some(body),
    );
}
