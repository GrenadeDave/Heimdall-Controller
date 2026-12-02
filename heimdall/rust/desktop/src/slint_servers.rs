//! Servers page (L3-05): binds the `ServersData` global.
//!
//! Status comes from the poll worker (`app::supervisor::Link::status`).
//! Actions run on their own worker thread so a slow save never blocks the
//! UI. Stop and Kill ask in the page first. Every action ends in a toast and
//! a pending line on the card until the state moves on.

use crate::app::atlas::{Atlas, age};
use crate::app::nodes::{self, Source, Supervisor};
use crate::app::servers::{self, Server};
use crate::app::supervisor::{Controls, Link, Op};
use crate::{AppWindow, IncidentLine, ServerItem, ServersData};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::{self, Sender};
use std::time::{Duration, Instant};

struct Pending {
    op: Op,
    at: Instant,
    from_state: Option<String>,
    accepted: Option<String>,
}

struct State {
    model: Rc<VecModel<ServerItem>>,
    rows: Vec<Server>,
    presence: crate::app::atlas::Presence,
    controls: Controls,
    live: bool,
    stale: bool,
    api_port: Option<u16>,
    state_dir: Option<PathBuf>,
    pending: HashMap<String, Pending>,
    confirm: Option<(Op, String)>,
    actions: Sender<(Op, String)>,
    refresh: Sender<()>,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    static TOAST: RefCell<Option<slint::Timer>> = const { RefCell::new(None) };
}

/// Shows a toast for five seconds (shared by every page).
pub fn toast(window: &AppWindow, message: &str) {
    window.set_toast(message.into());
    let weak = window.as_weak();
    TOAST.with(|t| {
        let mut t = t.borrow_mut();
        let timer = t.get_or_insert_with(slint::Timer::default);
        timer.start(
            slint::TimerMode::SingleShot,
            Duration::from_secs(5),
            move || {
                if let Some(window) = weak.upgrade() {
                    window.set_toast("".into());
                }
            },
        );
    });
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|s| s.try_borrow_mut().ok()?.as_mut().map(f))
}

pub fn install(
    window: &AppWindow,
    state_dir: Option<PathBuf>,
    api_port: Option<u16>,
    token_file: Option<PathBuf>,
    refresh: Sender<()>,
) {
    let data = window.global::<ServersData>();
    let model = Rc::new(VecModel::<ServerItem>::default());
    data.set_servers(ModelRc::from(model.clone()));

    let (tx, rx) = mpsc::channel::<(Op, String)>();
    let weak = window.as_weak();
    let mut link = Link::new(state_dir.clone(), api_port, token_file);
    let controls = link.controls();
    let poke = refresh.clone();
    std::thread::Builder::new()
        .name("heimdall-actions".into())
        .spawn(move || {
            while let Ok((op, node)) = rx.recv() {
                let result = link.act(op, &node);
                let _ = poke.send(());
                let weak = weak.clone();
                if slint::invoke_from_event_loop(move || {
                    if let Some(window) = weak.upgrade() {
                        finished(&window, op, &node, result);
                    }
                })
                .is_err()
                {
                    break;
                }
            }
        })
        .expect("spawn action thread");

    STATE.with(|s| {
        *s.borrow_mut() = Some(State {
            model,
            rows: Vec::new(),
            presence: Default::default(),
            controls,
            live: false,
            stale: false,
            api_port,
            state_dir,
            pending: HashMap::new(),
            confirm: None,
            actions: tx,
            refresh,
        })
    });

    let weak = window.as_weak();
    data.on_act(move |key, action| {
        let Some(window) = weak.upgrade() else { return };
        if action == "incident" {
            return show_incident(&window, &key);
        }
        let Some(op) = Op::parse(&action) else { return };
        let Some(node) = key.strip_prefix("n:").map(str::to_owned) else {
            return;
        };
        match servers::confirmation(op, &node) {
            Some((text, label)) => {
                with(|s| s.confirm = Some((op, node)));
                let data = window.global::<ServersData>();
                data.set_confirm_label(label.into());
                data.set_confirm_text(text.into());
            }
            None => send(&window, op, node),
        }
    });
    let weak = window.as_weak();
    data.on_close_incident(move || {
        let Some(window) = weak.upgrade() else { return };
        let data = window.global::<ServersData>();
        data.set_incident_title("".into());
        data.set_incident_lines(ModelRc::default());
    });
    let weak = window.as_weak();
    data.on_show_incident_file(move || {
        let Some(window) = weak.upgrade() else { return };
        // The path was vetted when the report opened (incident::vet).
        let path = window
            .global::<ServersData>()
            .get_incident_path()
            .to_string();
        if path.is_empty() {
            return;
        }
        // Explorer by its full path, with the file selected: nothing is
        // opened or run. "/select,<path>" is one argument.
        let windows = std::env::var_os("SystemRoot")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Windows"));
        if std::process::Command::new(windows.join("explorer.exe"))
            .arg(format!("/select,{path}"))
            .spawn()
            .is_err()
        {
            toast(&window, "Could not open Explorer.");
        }
    });
    let weak = window.as_weak();
    data.on_confirm(move || {
        let Some(window) = weak.upgrade() else { return };
        let pick = with(|s| s.confirm.take()).flatten();
        clear_confirm(&window);
        if let Some((op, node)) = pick {
            send(&window, op, node);
        }
    });
    let weak = window.as_weak();
    data.on_cancel(move || {
        let Some(window) = weak.upgrade() else { return };
        with(|s| s.confirm = None);
        clear_confirm(&window);
        toast(&window, "Cancelled. Nothing was sent.");
    });
    let weak = window.as_weak();
    data.on_refresh(move || {
        let Some(window) = weak.upgrade() else { return };
        with(|s| {
            let _ = s.refresh.send(());
        });
        toast(&window, "Refreshing server status…");
    });
}

fn clear_confirm(window: &AppWindow) {
    let data = window.global::<ServersData>();
    data.set_confirm_text("".into());
    data.set_confirm_label("".into());
}

fn send(window: &AppWindow, op: Op, node: String) {
    let sent = with(|s| {
        let from_state = s
            .rows
            .iter()
            .filter_map(|r| r.instance.as_ref())
            .find(|i| i.node == node)
            .map(|i| i.state.clone());
        s.pending.insert(
            node.clone(),
            Pending {
                op,
                at: Instant::now(),
                from_state,
                accepted: None,
            },
        );
        s.actions.send((op, node.clone())).is_ok()
    })
    .unwrap_or(false);
    if sent {
        toast(
            window,
            &format!("{} {node}: sending to the supervisor…", op.verb()),
        );
    } else {
        toast(window, "The action worker stopped. Restart the app.");
    }
    rerender(window);
}

fn finished(window: &AppWindow, op: Op, node: &str, result: Result<String, String>) {
    match &result {
        Ok(text) => toast(window, &format!("{text}.")),
        Err(error) => toast(
            window,
            &format!("{} {node} was refused: {error}", op.verb()),
        ),
    }
    with(|s| match result {
        Ok(text) => {
            if let Some(p) = s.pending.get_mut(node) {
                p.accepted = Some(text);
            }
        }
        Err(_) => {
            s.pending.remove(node);
        }
    });
    rerender(window);
}

/// Called by the poll loop with every new snapshot.
pub fn render(window: &AppWindow, supervisor: &Supervisor, atlas: Option<&Atlas>) {
    let data = window.global::<ServersData>();
    let (instances, live, note): (&[nodes::Instance], bool, String) = match supervisor {
        Supervisor::NotConfigured => (&[], false, "No supervisor is configured.".into()),
        Supervisor::Unavailable { path, reason } => (
            &[],
            false,
            format!("Supervisor unavailable: {reason} in {}", path.display()),
        ),
        Supervisor::Ready {
            source, instances, ..
        } => match source {
            Source::Live(how) => (instances, true, format!("Live from the supervisor ({how})")),
            Source::File { age_ms } => (
                instances,
                false,
                match age_ms {
                    Some(ms) => format!(
                        "The supervisor is not answering. Last snapshot (status.json) from {} ago",
                        age(*ms)
                    ),
                    None => "The supervisor is not answering. Showing status.json".into(),
                },
            ),
        },
    };
    let rows = servers::join(instances, atlas);
    let (title, tone) = match supervisor {
        Supervisor::Ready {
            source: Source::File { .. },
            ..
        } => ("Supervisor not answering".into(), 3),
        Supervisor::Ready { .. } => servers::summary(&rows),
        _ if rows.is_empty() => ("Unavailable".into(), 0),
        _ => {
            let (text, _) = servers::summary(&rows);
            (text, 0)
        }
    };
    data.set_title(title.into());
    data.set_tone(match supervisor {
        Supervisor::Unavailable { .. } => 3,
        _ => tone,
    });
    data.set_note(note.into());
    data.set_cpu_banner(
        match supervisor {
            Supervisor::Ready {
                source: Source::Live(_),
                cpu_warnings,
                ..
            } => cpu_warnings.join(" · "),
            _ => String::new(),
        }
        .into(),
    );
    data.set_cpu_tip(
        match supervisor {
            Supervisor::Ready {
                source: Source::Live(_),
                instances,
                cpu_plan_reported,
                ..
            } if crate::app::nodes::suggest_priority_only(instances, *cpu_plan_reported) => {
                crate::app::nodes::PRIORITY_TIP
            }
            _ => "",
        }
        .into(),
    );
    data.set_empty_text(
        match supervisor {
            Supervisor::NotConfigured => "No supervisor is connected, so there are no servers to show. Heimdall's Start-Heimdall.ps1 opens this page with its supervisor connected.".to_string(),
            Supervisor::Unavailable { .. } => "The supervisor is not running and has left no snapshot. Start it with Start-Heimdall.ps1; this page fills in by itself.".to_string(),
            Supervisor::Ready { .. } if atlas.is_some() => "The supervisor runs no servers and the Atlas lists no hosts. Add [[instance]] entries to supervisor.toml.".to_string(),
            Supervisor::Ready { .. } => "The supervisor runs no servers. Add [[instance]] entries to supervisor.toml.".to_string(),
        }
        .into(),
    );
    with(|s| {
        s.rows = rows;
        s.presence = atlas.map(|a| a.presence.clone()).unwrap_or_default();
        s.live = live;
        s.stale = matches!(
            supervisor,
            Supervisor::Ready {
                source: Source::File { .. },
                ..
            }
        );
        // A pending action ends when the state moves on, or after two minutes.
        let states: HashMap<String, String> = s
            .rows
            .iter()
            .filter_map(|r| r.instance.as_ref())
            .map(|i| (i.node.clone(), i.state.clone()))
            .collect();
        s.pending.retain(|node, p| {
            p.at.elapsed() < Duration::from_secs(120)
                && (p.accepted.is_none()
                    || states.get(node) == p.from_state.as_ref()
                    || p.at.elapsed() < Duration::from_secs(2))
        });
    });
    rerender(window);
}

fn rerender(window: &AppWindow) {
    let data = window.global::<ServersData>();
    let now = nodes::now_unix();
    let Some((items, controls, note)) = with(|s| {
        let enabled = s.controls != Controls::None && s.live;
        let note = match (s.controls, s.live) {
            (Controls::None, _) => {
                "Read-only. Start the app with --supervisor-state <folder> to control servers."
                    .to_string()
            }
            (_, false) => "Controls are off until the supervisor answers.".to_string(),
            (Controls::Api, true) => format!(
                "Controls use the supervisor's operator API on 127.0.0.1:{}. Stop and Restart save first; Kill does not.",
                s.api_port.unwrap_or_default()
            ),
            (Controls::Ctl, true) => format!(
                "Controls use the supervisor's local control port ({}). Stop and Restart save first; Kill does not.",
                s.state_dir
                    .as_ref()
                    .map(|d| d.join("control.json").display().to_string())
                    .unwrap_or_default()
            ),
        };
        let items: Vec<ServerItem> = s
            .rows
            .iter()
            .map(|row| item(row, s.pending.get(&row.name()), now, s.stale, &s.presence))
            .collect();
        (items, enabled, note)
    }) else {
        return;
    };
    data.set_controls(controls);
    data.set_controls_note(note.into());
    let model = with(|s| s.model.clone());
    if let Some(model) = model {
        let same = model.row_count() == items.len()
            && items
                .iter()
                .enumerate()
                .all(|(i, item)| model.row_data(i).as_ref() == Some(item));
        if !same {
            if model.row_count() == items.len() {
                for (i, item) in items.into_iter().enumerate() {
                    model.set_row_data(i, item);
                }
            } else {
                model.set_vec(items);
            }
        }
    }
}

/// `stale`: the rows come from an old snapshot because the supervisor is not
/// answering, so states are "last known" and nothing counts as running.
fn item(
    row: &Server,
    pending: Option<&Pending>,
    now: u64,
    stale: bool,
    presence: &crate::app::atlas::Presence,
) -> ServerItem {
    let (state, tone) = row.state();
    let (state, tone) = if stale && row.instance.is_some() {
        (format!("{state} · last known"), 0)
    } else {
        (state, tone)
    };
    let s = |t: String| SharedString::from(t);
    let i = row.instance.as_ref();
    let pending_text = pending
        .map(|p| {
            let ago = age(p.at.elapsed().as_millis() as u64);
            match &p.accepted {
                None => format!(
                    "{} sent {ago} ago. Waiting for the supervisor…",
                    p.op.verb()
                ),
                Some(text) => format!("{text} ({ago} ago). Waiting for the state to change…"),
            }
        })
        .unwrap_or_default();
    let busy = pending.is_some();
    let allowed = |op| i.is_some_and(|i| !busy && servers::allowed(i, op));
    ServerItem {
        key: s(row.key()),
        name: s(row.name()),
        placement: s(row.placement()),
        state: s(state),
        tone,
        detail: s(row.detail()),
        pending: s(pending_text),
        supervised: i.is_some(),
        uptime: s(if stale {
            "—".into()
        } else {
            i.map(|i| i.uptime(now)).unwrap_or_default()
        }),
        pid: s(i.map(|i| i.pid_text()).unwrap_or_default()),
        crashes: s(i.map(|i| i.crashes_text()).unwrap_or_default()),
        sim: s(row.sim_text()),
        // L4-10 CPU planner: hidden when the supervisor reports none of it.
        cpu: s(if stale {
            String::new()
        } else {
            i.map(|i| i.cpu_text()).unwrap_or_default()
        }),
        cpu_warning: s(i.map(|i| i.cpu_warning()).unwrap_or_default()),
        players: s(if stale {
            "—".into()
        } else {
            row.players_text(presence)
        }),
        sectors: s(row.sectors_text()),
        build: s(i.map(|i| i.build_text()).unwrap_or_default()),
        bridge: s(i.map(|i| i.bridge_text()).unwrap_or_default()),
        plugins: s(i
            .map(|i| {
                if i.plugins.is_empty() {
                    "None".to_string()
                } else {
                    i.plugins.join(", ")
                }
            })
            .unwrap_or_default()),
        schedule: s(i.map(|i| i.schedule_text(now)).unwrap_or_default()),
        can_start: allowed(Op::Start),
        can_stop: allowed(Op::Stop),
        can_restart: allowed(Op::Restart),
        can_kill: allowed(Op::Kill),
        incident: row.incident().is_some(),
    }
}

/// Opens a server's incident report in the page (L4 slice F).
fn show_incident(window: &AppWindow, key: &str) {
    let found = with(|s| {
        s.rows
            .iter()
            .find(|r| r.key() == key)
            .and_then(|r| Some((r.name(), r.incident()?.to_string(), s.state_dir.clone())))
    })
    .flatten();
    let Some((name, raw, state_dir)) = found else {
        return toast(window, "This server has no incident report any more.");
    };
    // Vetted before any file-system access (L5-07): a local path inside the
    // supervisor's incident folders, canonical, without `\\?\`.
    let path = match crate::app::incident::vet(&raw, state_dir.as_deref()) {
        Ok(path) => path,
        Err(why) => return toast(window, &why),
    };
    match crate::app::incident::read(&path) {
        Err(why) => toast(window, &why),
        Ok(lines) => {
            use crate::app::incident::Kind;
            let items: Vec<IncidentLine> = lines
                .into_iter()
                .map(|l| IncidentLine {
                    kind: match l.kind {
                        Kind::Title => 0,
                        Kind::Heading => 1,
                        Kind::Text => 2,
                        Kind::Bullet => 3,
                        Kind::Log => 4,
                    },
                    text: l.text.into(),
                })
                .collect();
            let data = window.global::<ServersData>();
            data.set_incident_path(path.into());
            data.set_incident_lines(ModelRc::from(Rc::new(VecModel::from(items))));
            data.set_incident_title(format!("What happened to {name}").into());
        }
    }
}
