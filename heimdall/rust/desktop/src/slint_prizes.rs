//! Settings → Arcade prizes (L3-16): binds the `prizes-*` part of `SettingsData`.
//!
//! Same pattern as the other Settings tabs: one worker thread does the
//! Controller calls (operator token), the model is `app::prizes`, and
//! refusals are shown in plain words. A 409 is never retried: the tab reads
//! the switch again and says so, and the owner saves again if they still
//! want the change.

use crate::app::client::Client;
use crate::app::prizes::{self as p, PrizeForm, Prizes};
use crate::slint_servers::toast;
use crate::slint_settings::local_label;
use crate::{AppWindow, MInfo, MState, SettingsData, SwitchItem};
use serde_json::Value;
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::{self, Sender};

type Answer = Result<(u16, Option<Value>), String>;

#[derive(Clone, Copy)]
enum Tag {
    Load,
    Save,
}

struct Req {
    tag: Tag,
    method: &'static str,
    body: Option<Value>,
}

struct State {
    tx: Sender<Req>,
    has_token: bool,
    loaded: Option<Prizes>,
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
        .name("heimdall-prizes".into())
        .spawn(move || {
            let mut controller = Client::new(controller_port, token_file);
            while let Ok(req) = rx.recv() {
                let bytes = req.body.as_ref().map(|b| b.to_string().into_bytes());
                let answer = controller.exchange(req.method, p::PATH, bytes.as_deref());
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
        .expect("spawn prizes thread");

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
    d.on_save_prizes(move || {
        if let Some(window) = w.upgrade() {
            save(&window);
        }
    });
    let w = window.as_weak();
    d.on_prizes_edited(move || {
        if let Some(window) = w.upgrade() {
            render(&window);
        }
    });
    let w = window.as_weak();
    d.on_prize_board_toggled(move |i, on| {
        if let Some(window) = w.upgrade() {
            let boards = window.global::<SettingsData>().get_prize_boards();
            let i = i as usize;
            if let Some(mut row) = boards.row_data(i) {
                row.on = on;
                boards.set_row_data(i, row);
            }
            render(&window);
        }
    });
}

fn send(window: &AppWindow, tag: Tag, method: &'static str, body: Option<Value>) {
    let sent = with(|st| {
        if matches!(tag, Tag::Save) {
            st.busy = true;
        }
        st.tx.send(Req { tag, method, body }).is_ok()
    })
    .unwrap_or(false);
    if !sent {
        toast(window, "The prizes worker stopped. Restart the app.");
    }
    render_busy(window);
}

fn render_busy(window: &AppWindow) {
    let busy = with(|st| st.busy).unwrap_or(false);
    window.global::<SettingsData>().set_prizes_busy(busy);
}

pub fn load(window: &AppWindow) {
    let d = window.global::<SettingsData>();
    with(|st| st.loaded = None);
    d.set_prizes_problems("".into());
    d.set_prizes_chip("".into());
    if !with(|st| st.has_token).unwrap_or(false) {
        d.set_prizes_state(st(
            4,
            "Needs the operator token",
            "Start the app with --operator-token-file to change the prize switch",
        ));
        return;
    }
    d.set_prizes_state(st(1, "", ""));
    send(window, Tag::Load, "GET", None);
}

fn done(window: &AppWindow, tag: Tag, answer: Answer) {
    let d = window.global::<SettingsData>();
    match tag {
        Tag::Load => loaded(window, answer),
        Tag::Save => {
            with(|st| st.busy = false);
            render_busy(window);
            match answer {
                Ok((200, Some(value))) => match p::parse_prizes(&value) {
                    Some(prizes) => {
                        let on = prizes.enabled;
                        show(window, prizes);
                        toast(
                            window,
                            if on {
                                "Weekly prizes are on. This week pays when it closes, if they're still on then."
                            } else {
                                "Weekly prizes are off. This week won't pay unless they're on again before it closes."
                            },
                        );
                    }
                    None => load(window),
                },
                // Someone else changed the switch: never send again by
                // ourselves. Read it again and say so.
                Ok((409, body)) => {
                    let text = p::sentence(409, body.as_ref());
                    with(|st| st.after_load = Some(text.clone()));
                    toast(window, &format!("Not saved. {text}"));
                    load(window);
                }
                Ok((status, body)) => {
                    let text = p::sentence(status, body.as_ref());
                    d.set_prizes_problems(text.clone().into());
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
        Ok((404, _)) => {
            return d.set_prizes_state(st(
                4,
                "Not available yet",
                "This Controller has no arcade prize switch yet; it arrives with the arcade update (L8)",
            ));
        }
        Ok((status, body)) => {
            return d.set_prizes_state(st(3, "Couldn't load", &p::sentence(status, body.as_ref())));
        }
        Err(error) => return d.set_prizes_state(st(3, "Can't reach the Controller", &error)),
    };
    let Some(prizes) = p::parse_prizes(&value) else {
        return d.set_prizes_state(st(
            3,
            "Unexpected answer",
            "The Controller sent a shape this app doesn't know",
        ));
    };
    show(window, prizes);
    if let Some(text) = with(|st| st.after_load.take()).flatten() {
        d.set_prizes_problems(text.into());
    }
}

/// Puts a switch the Controller answered into the form and the info rows.
fn show(window: &AppWindow, prizes: Prizes) {
    let d = window.global::<SettingsData>();
    let form = p::form_of(&prizes);
    d.set_prizes_enabled(form.enabled);
    let rows: Vec<SwitchItem> = p::BOARDS
        .iter()
        .zip(&form.boards_on)
        .map(|((key, label), on)| SwitchItem {
            key: (*key).into(),
            label: (*label).into(),
            on: *on,
        })
        .collect();
    d.set_prize_boards(ModelRc::from(Rc::new(VecModel::from(rows))));
    d.set_prizes_problems("".into());
    with(|st| st.loaded = Some(prizes));
    d.set_prizes_state(st(2, "", ""));
    render(window);
}

fn read_form(window: &AppWindow) -> PrizeForm {
    let d = window.global::<SettingsData>();
    PrizeForm {
        enabled: d.get_prizes_enabled(),
        boards_on: d.get_prize_boards().iter().map(|row| row.on).collect(),
    }
}

/// The chip and the info rows: what is saved, and whether the form differs.
fn render(window: &AppWindow) {
    let d = window.global::<SettingsData>();
    let Some(loaded) = with(|st| st.loaded.clone()).flatten() else {
        return;
    };
    let form = read_form(window);
    let saved = p::form_of(&loaded);
    if p::unchanged(&form, &loaded) {
        let (label, tone) = p::chip(&saved);
        d.set_prizes_chip(label.into());
        d.set_prizes_chip_tone(tone);
    } else {
        d.set_prizes_chip("Not saved yet".into());
        d.set_prizes_chip_tone(2);
    }
    let week = p::week_text(&loaded.week_of);
    let mut rows = vec![MInfo {
        label: "Saved".into(),
        value: p::status_text(&saved).0.into(),
    }];
    if !week.is_empty() {
        rows.push(MInfo {
            label: "This week".into(),
            value: week.into(),
        });
    }
    rows.push(MInfo {
        label: "Closes".into(),
        value: p::closes_text(loaded.closes_unix_ms, now_ms(), &local_label).into(),
    });
    rows.push(MInfo {
        label: "Last changed".into(),
        value: p::changed_text(&loaded, &local_label).into(),
    });
    d.set_prizes_info(ModelRc::from(Rc::new(VecModel::from(rows))));
}

fn save(window: &AppWindow) {
    let d = window.global::<SettingsData>();
    let Some(loaded) = with(|st| st.loaded.clone()).flatten() else {
        return toast(window, "Load the prize settings first.");
    };
    if with(|st| st.busy).unwrap_or(false) {
        return;
    }
    let form = read_form(window);
    if p::unchanged(&form, &loaded) {
        d.set_prizes_problems("".into());
        return toast(
            window,
            "Nothing changed: the prize settings are already like this.",
        );
    }
    d.set_prizes_problems("".into());
    send(window, Tag::Save, "PUT", Some(p::put_body(&form, &loaded)));
}
