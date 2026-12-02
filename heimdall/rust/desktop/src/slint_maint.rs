//! Maintenance page (L3-06): binds the `MaintData` global.
//!
//! One worker thread does every HTTP call: Controller routes with the
//! operator token, and the supervisor's operator API for Server updates.
//! Each section loads when it opens and on Refresh. Writes that change the
//! world or the channel (restore, cleanup apply, abandon, ban, promote,
//! rollback, roll) confirm in the page first. Every action ends in a toast.

use crate::app::client::Client;
use crate::app::community::{self as c, Overrides};
use crate::app::dialogs::Kind;
use crate::app::exemptions as ex;
use crate::app::idempotency::{self, Keys};
use crate::app::maintenance::{self as m, FindBy};
use crate::app::ranks as rk;
use crate::slint_servers::toast;
use crate::{AppWindow, MInfo, MRow, MState, MaintData, RankCmd};
use serde_json::{Value, json};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::{self, Sender};

// Section load codes (MaintData.load): 0–4 are the tabs, 10+ single lists.
const L_ARCHIVES: i32 = 20;
const L_JOBS: i32 = 10;
const L_PREVIEW: i32 = 11;
const L_HOLDS: i32 = 12;
const L_RANKS: i32 = 13;
const L_BANS: i32 = 14;
const L_AUDIT: i32 = 15;
const L_UPDATES: i32 = 16;
const L_PLUGINS: i32 = 17;
const L_PLUGIN_SETTINGS: i32 = 18;

#[derive(Clone, Copy, PartialEq)]
enum Api {
    Controller,
    Supervisor,
}

#[derive(Clone)]
enum Tag {
    List(i32),
    Inspect(String),
    /// A write: toast on success, then reload these lists.
    Write(String, Vec<i32>),
    /// L3-18: a rank write; a refusal is said in words, and under the
    /// custom-rank editor when `true` (a rank save, not an assignment).
    RankWrite(String, bool),
}

struct Req {
    tag: Tag,
    api: Api,
    method: &'static str,
    path: String,
    body: Option<Value>,
    /// (action, Idempotency-Key) for a write that must not happen twice.
    key: Option<(String, String)>,
}

#[derive(Clone)]
enum Pending {
    Restore {
        archive: String,
        node: String,
        placement: String,
    },
    Cleanup(Value),
    Resolve {
        id: String,
        action: String,
        revision: String,
        note: String,
    },
    Ban {
        subject: String,
        reason: String,
    },
    /// L3-18: any rank, owner included.
    Assign {
        subject: String,
        rank: String,
    },
    /// L3-19: a custom rank (`DELETE /v1/commands/ranks/{name}`).
    DeleteRank(String),
    Promote(String),
    Roll(String),
    Rollback,
}

#[derive(Default)]
struct Data {
    archives: Vec<m::Archive>,
    selected: Option<String>,
    jobs: Vec<m::Job>,
    holds: Vec<m::Hold>,
    policy: Option<Value>,
    /// L3-17: the policy file as read (to keep a `{"policy": …}` wrapper on
    /// Save as) and where it came from.
    policy_doc: Option<Value>,
    policy_path: Option<PathBuf>,
    extensions: Vec<c::Extension>,
    overrides: Option<Overrides>,
    /// L3-18: the ranks as loaded, the catalogue, and the rank being edited.
    ranks: m::Ranks,
    catalog: Vec<rk::Command>,
    editor: rk::Editor,
}

struct State {
    tx: Sender<Req>,
    data: Data,
    pending: Option<Pending>,
    has_supervisor_api: bool,
    has_token: bool,
    models: Models,
    /// One key per job action until it has a definite answer (L3-13).
    keys: Keys,
}

struct Models {
    archives: Rc<VecModel<MRow>>,
    archive_info: Rc<VecModel<MInfo>>,
    jobs: Rc<VecModel<MRow>>,
    preview_info: Rc<VecModel<MInfo>>,
    preview: Rc<VecModel<MRow>>,
    holds: Rc<VecModel<MRow>>,
    ranks: Rc<VecModel<MRow>>,
    assignments: Rc<VecModel<MRow>>,
    bans: Rc<VecModel<MRow>>,
    audit: Rc<VecModel<MRow>>,
    plugins: Rc<VecModel<MRow>>,
    channel: Rc<VecModel<MInfo>>,
    installs: Rc<VecModel<MRow>>,
    roll: Rc<VecModel<MRow>>,
    rank_cmds: Rc<VecModel<RankCmd>>,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|s| s.try_borrow_mut().ok()?.as_mut().map(f))
}

fn model<T: Clone + 'static>() -> Rc<VecModel<T>> {
    Rc::new(VecModel::default())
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
        actions: ModelRc::from(Rc::new(VecModel::from(
            actions
                .iter()
                .map(|a| SharedString::from(*a))
                .collect::<Vec<_>>(),
        ))),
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

fn st(phase: i32, title: &str, note: &str) -> MState {
    MState {
        phase,
        title: title.into(),
        note: note.into(),
    }
}

pub fn install(
    window: &AppWindow,
    controller_port: u16,
    token_file: Option<PathBuf>,
    supervisor_api: Option<u16>,
    supervisor_state: Option<PathBuf>,
) {
    let d = window.global::<MaintData>();
    let models = Models {
        archives: model(),
        archive_info: model(),
        jobs: model(),
        preview_info: model(),
        preview: model(),
        holds: model(),
        ranks: model(),
        assignments: model(),
        bans: model(),
        audit: model(),
        plugins: model(),
        channel: model(),
        installs: model(),
        roll: model(),
        rank_cmds: model(),
    };
    d.set_archives(ModelRc::from(models.archives.clone()));
    d.set_archive_info(ModelRc::from(models.archive_info.clone()));
    d.set_jobs(ModelRc::from(models.jobs.clone()));
    d.set_preview_info(ModelRc::from(models.preview_info.clone()));
    d.set_preview_rows(ModelRc::from(models.preview.clone()));
    d.set_holds(ModelRc::from(models.holds.clone()));
    d.set_ranks(ModelRc::from(models.ranks.clone()));
    d.set_assignments(ModelRc::from(models.assignments.clone()));
    d.set_bans(ModelRc::from(models.bans.clone()));
    d.set_audit(ModelRc::from(models.audit.clone()));
    d.set_plugins(ModelRc::from(models.plugins.clone()));
    d.set_channel_info(ModelRc::from(models.channel.clone()));
    d.set_installs(ModelRc::from(models.installs.clone()));
    d.set_roll_rows(ModelRc::from(models.roll.clone()));
    d.set_rank_cmds(ModelRc::from(models.rank_cmds.clone()));

    let (tx, rx) = mpsc::channel::<Req>();
    let weak = window.as_weak();
    let has_token = token_file.is_some();
    std::thread::Builder::new()
        .name("heimdall-maint".into())
        .spawn(move || {
            let mut controller = Client::new(controller_port, token_file.clone());
            let mut supervisor =
                supervisor_api.map(|p| Client::new(p, token_file).for_supervisor(supervisor_state));
            while let Ok(req) = rx.recv() {
                let bytes = req.body.as_ref().map(|b| b.to_string().into_bytes());
                let mut settle = None;
                let result = match (req.api, &req.key) {
                    (Api::Controller, Some((action, key))) => {
                        let (result, definite) =
                            controller.send_keyed(req.method, &req.path, bytes.as_deref(), key);
                        settle = Some((action.clone(), definite));
                        result
                    }
                    (Api::Controller, None) => {
                        controller.send(req.method, &req.path, bytes.as_deref())
                    }
                    (Api::Supervisor, _) => match &mut supervisor {
                        Some(c) => c.send(req.method, &req.path, bytes.as_deref()),
                        None => Err("no-supervisor-api".into()),
                    },
                };
                let weak = weak.clone();
                let tag = req.tag;
                if slint::invoke_from_event_loop(move || {
                    if let Some((action, definite)) = settle {
                        with(|s| s.keys.settle(&action, definite));
                        if !definite {
                            if let Some(window) = weak.upgrade() {
                                toast(
                                    &window,
                                    "No clear answer from the Controller. Check Jobs; clicking again won't queue it twice.",
                                );
                                load(&window, L_JOBS);
                            }
                            return;
                        }
                    }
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
        .expect("spawn maintenance thread");

    STATE.with(|s| {
        *s.borrow_mut() = Some(State {
            tx,
            data: Data {
                editor: rk::Editor::new(),
                ..Data::default()
            },
            pending: None,
            has_supervisor_api: supervisor_api.is_some(),
            has_token,
            models,
            keys: Keys::new(),
        })
    });

    let w = window.as_weak();
    d.on_load(move |code| {
        if let Some(window) = w.upgrade() {
            load(&window, code);
        }
    });
    let w = window.as_weak();
    d.on_search(move || {
        if let Some(window) = w.upgrade() {
            load(&window, L_ARCHIVES);
        }
    });
    let w = window.as_weak();
    d.on_row_action(move |list, key, action| {
        if let Some(window) = w.upgrade() {
            row_action(&window, &list, &key, &action);
        }
    });
    let w = window.as_weak();
    d.on_choose_policy(move || {
        let Some(window) = w.upgrade() else { return };
        choose_policy(&window);
    });
    let w = window.as_weak();
    d.on_exemptions_edited(move || {
        let Some(window) = w.upgrade() else { return };
        check_exemptions(&window);
    });
    let w = window.as_weak();
    d.on_save_policy(move || {
        let Some(window) = w.upgrade() else { return };
        save_policy(&window);
    });
    let w = window.as_weak();
    d.on_cleanup(move |apply| {
        let Some(window) = w.upgrade() else { return };
        let d = window.global::<MaintData>();
        // The boxes' own words again (a value set without typing sends no
        // edit); the Controller still judges what is sent.
        check_exemptions(&window);
        let policy = edited_policy(&window).unwrap_or(Value::Null);
        match m::cleanup_request(&d.get_cleanup_node(), &policy, apply, &d.get_max_removals()) {
            Err(why) => toast(&window, &why),
            Ok(body) if apply => ask(
                &window,
                Pending::Cleanup(body.clone()),
                format!(
                    "Apply this cleanup on {}? Up to {} grids are archived, the archive is verified, and only then each grid is removed. Players' grids in range or online owners are skipped.",
                    body["node"].as_str().unwrap_or_default(),
                    body["maxRemovals"]
                ),
                "Archive and remove",
            ),
            Ok(body) => post_job(&window, body, "Cleanup dry run queued"),
        }
    });
    let w = window.as_weak();
    d.on_assign(move || {
        let Some(window) = w.upgrade() else { return };
        let d = window.global::<MaintData>();
        let subject = d.get_assign_subject().trim().to_string();
        let rank = d.get_assign_rank().to_string();
        if !m::valid_rank_subject(&subject) {
            return toast(&window, "Type a Steam ID (digits) or console.");
        }
        if rank.is_empty() {
            return toast(&window, "Choose a rank first.");
        }
        let current = with(|s| {
            s.data
                .ranks
                .assignments
                .iter()
                .find(|(who, _)| *who == subject)
                .map(|(_, r)| r.clone())
        })
        .flatten();
        let text = rk::assign_question(&subject, &rank, current.as_deref());
        let label = if rank == "owner" {
            "Make owner"
        } else {
            "Assign rank"
        };
        ask(&window, Pending::Assign { subject, rank }, text, label);
    });
    let w = window.as_weak();
    d.on_rank_base_changed(move || {
        let Some(window) = w.upgrade() else { return };
        let base = window
            .global::<MaintData>()
            .get_rank_edit_base()
            .to_string();
        with(|s| s.data.editor.base = base);
        render_editor(&window, true);
    });
    let w = window.as_weak();
    d.on_rank_cmd_set(move |name, choice| {
        let Some(window) = w.upgrade() else { return };
        with(|s| s.data.editor.set_choice(&name, &choice));
        render_editor(&window, true);
    });
    let w = window.as_weak();
    d.on_new_rank(move || {
        let Some(window) = w.upgrade() else { return };
        with(|s| s.data.editor = rk::Editor::new());
        render_editor(&window, false);
    });
    let w = window.as_weak();
    d.on_save_rank(move || {
        let Some(window) = w.upgrade() else { return };
        save_rank(&window);
    });
    let w = window.as_weak();
    d.on_ban(move || {
        let Some(window) = w.upgrade() else { return };
        let d = window.global::<MaintData>();
        let subject = d.get_ban_subject().trim().to_string();
        let reason = d.get_ban_reason().trim().to_string();
        if !m::valid_steam_id(&subject) {
            return toast(&window, "A ban needs a Steam ID (digits only).");
        }
        if reason.is_empty() {
            return toast(&window, "Give a reason; it is shown in the audit log.");
        }
        ask(
            &window,
            Pending::Ban {
                subject: subject.clone(),
                reason: reason.clone(),
            },
            format!("Ban {subject}? They are kicked now if online and on every join until unbanned. Reason: {reason}"),
            "Ban",
        );
    });
    let w = window.as_weak();
    d.on_apply_plugin_level(move || {
        let Some(window) = w.upgrade() else { return };
        let d = window.global::<MaintData>();
        let name = d.get_plugin_selected().to_string();
        let level = d.get_plugin_level().to_string();
        let plugin_level = with(|s| {
            s.data
                .extensions
                .iter()
                .find(|e| e.name == name)
                .map(|e| e.level.clone())
        })
        .flatten();
        let Some(plugin_level) = plugin_level else {
            return;
        };
        let message = format!("{} is now {level} and up", d.get_plugin_selected_label());
        write_overrides(
            &window,
            |o| o.set_level(&name, &level, &plugin_level),
            message,
        );
        d.set_plugin_selected("".into());
    });
    let w = window.as_weak();
    d.on_rollback(move || {
        let Some(window) = w.upgrade() else { return };
        ask(
            &window,
            Pending::Rollback,
            "Roll back the install channel to the previous build? The current build is marked rejected. Running servers keep their build until they restart.".into(),
            "Roll back",
        );
    });
    let w = window.as_weak();
    d.on_confirm(move || {
        let Some(window) = w.upgrade() else { return };
        let pending = with(|s| s.pending.take()).flatten();
        clear_confirm(&window);
        if let Some(p) = pending {
            run(&window, p);
        }
    });
    let w = window.as_weak();
    d.on_cancel(move || {
        let Some(window) = w.upgrade() else { return };
        with(|s| s.pending = None);
        clear_confirm(&window);
        toast(&window, "Cancelled. Nothing was sent.");
    });
}

/// The server choices for restore and cleanup (from the Servers page).
pub fn set_nodes(window: &AppWindow, nodes: Vec<String>) {
    let d = window.global::<MaintData>();
    let current: Vec<SharedString> = nodes.iter().map(SharedString::from).collect();
    let same = {
        use slint::Model;
        let model = d.get_nodes();
        model.row_count() == current.len()
            && current
                .iter()
                .enumerate()
                .all(|(i, n)| model.row_data(i).as_ref() == Some(n))
    };
    if !same {
        d.set_nodes(ModelRc::from(Rc::new(VecModel::from(current))));
    }
    if let Some(first) = nodes.first() {
        if d.get_restore_node().is_empty() {
            d.set_restore_node(first.into());
        }
        if d.get_cleanup_node().is_empty() {
            d.set_cleanup_node(first.into());
        }
    }
}

fn ask(window: &AppWindow, pending: Pending, text: String, label: &str) {
    with(|s| s.pending = Some(pending));
    let d = window.global::<MaintData>();
    d.set_confirm_label(label.into());
    d.set_confirm_text(text.into());
}

fn clear_confirm(window: &AppWindow) {
    let d = window.global::<MaintData>();
    d.set_confirm_text("".into());
    d.set_confirm_label("".into());
}

fn send(
    window: &AppWindow,
    tag: Tag,
    api: Api,
    method: &'static str,
    path: String,
    body: Option<Value>,
) {
    send_req(window, tag, api, method, path, body, false);
}

/// `keyed`: send an `Idempotency-Key`, the same one for every attempt of
/// this action until it has a definite answer.
fn send_req(
    window: &AppWindow,
    tag: Tag,
    api: Api,
    method: &'static str,
    path: String,
    body: Option<Value>,
    keyed: bool,
) {
    let ok = with(|s| {
        let key = keyed.then(|| {
            let action = idempotency::action(method, &path, body.as_ref());
            let key = s.keys.key_for(&action);
            (action, key)
        });
        s.tx.send(Req {
            tag: tag.clone(),
            api,
            method,
            path,
            body,
            key,
        })
        .is_ok()
    })
    .unwrap_or(false);
    if !ok {
        toast(window, "The maintenance worker stopped. Restart the app.");
    } else if let Tag::Write(..) | Tag::RankWrite(..) = tag {
        toast(window, "Sending…");
    }
}

fn post_job(window: &AppWindow, body: Value, done: &str) {
    send_req(
        window,
        Tag::Write(done.into(), vec![L_JOBS]),
        Api::Controller,
        "POST",
        "/v1/backup/jobs".into(),
        Some(body),
        true,
    );
}

fn run(window: &AppWindow, p: Pending) {
    match p {
        Pending::Restore {
            archive,
            node,
            placement,
        } => post_job(
            window,
            m::restore_request(&node, &archive, &placement),
            &format!("Restore of {archive} queued on {node}"),
        ),
        Pending::Cleanup(body) => post_job(window, body, "Cleanup apply queued"),
        Pending::Resolve {
            id,
            action,
            revision,
            note,
        } => send(
            window,
            Tag::Write(format!("Hold {action}d"), vec![L_HOLDS]),
            Api::Controller,
            "POST",
            format!("/v1/holds/{}/resolve", m::encode(&id)),
            Some(m::resolve_request(&action, &revision, &note)),
        ),
        Pending::Ban { subject, reason } => send(
            window,
            Tag::Write(format!("{subject} is banned"), vec![L_BANS, L_AUDIT]),
            Api::Controller,
            "PUT",
            format!("/v1/commands/bans/{}", m::encode(&subject)),
            Some(json!({ "reason": reason })),
        ),
        Pending::Assign { subject, rank } => send(
            window,
            Tag::RankWrite(format!("{subject} is now {rank}"), false),
            Api::Controller,
            "PUT",
            format!("/v1/commands/subjects/{}/rank", m::encode(&subject)),
            Some(json!({ "rank": rank })),
        ),
        Pending::DeleteRank(name) => send(
            window,
            Tag::RankWrite(format!("Rank {name} is deleted"), false),
            Api::Controller,
            "DELETE",
            format!("/v1/commands/ranks/{}", m::encode(&name)),
            None,
        ),
        Pending::Promote(path) => send(
            window,
            Tag::Write(
                "Promoted. Servers move to it at their next restart".into(),
                vec![L_UPDATES],
            ),
            Api::Supervisor,
            "POST",
            "/v1/updates/promote".into(),
            Some(json!({ "install": path })),
        ),
        Pending::Roll(path) => send(
            window,
            Tag::Write("Rolling update started".into(), vec![L_UPDATES]),
            Api::Supervisor,
            "POST",
            "/v1/updates/roll".into(),
            Some(json!({ "install": path })),
        ),
        Pending::Rollback => send(
            window,
            Tag::Write("Rolled back to the previous build".into(), vec![L_UPDATES]),
            Api::Supervisor,
            "POST",
            "/v1/updates/rollback".into(),
            Some(json!({})),
        ),
    }
}

fn set_state(window: &AppWindow, code: i32, state: MState) {
    let d = window.global::<MaintData>();
    match code {
        L_ARCHIVES => d.set_archives_state(state),
        L_JOBS => d.set_jobs_state(state),
        L_PREVIEW => d.set_preview_state(state),
        L_HOLDS => d.set_holds_state(state),
        L_RANKS => d.set_ranks_state(state),
        L_BANS => d.set_bans_state(state),
        L_AUDIT => d.set_audit_state(state),
        L_PLUGINS => d.set_plugins_state(state),
        L_UPDATES => d.set_updates_state(state),
        _ => {}
    }
}

pub fn load(window: &AppWindow, code: i32) {
    match code {
        0 => {
            load(window, L_ARCHIVES);
            load(window, L_JOBS);
        }
        1 => load(window, L_PREVIEW),
        2 => load(window, L_HOLDS),
        3 => {
            load(window, L_RANKS);
            load(window, L_BANS);
            load(window, L_PLUGINS);
            load(window, L_AUDIT);
        }
        4 => load(window, L_UPDATES),
        _ => {
            let d = window.global::<MaintData>();
            let (api, path) = match code {
                L_ARCHIVES => {
                    let by = match d.get_find_by().as_str() {
                        "Owner" => FindBy::Owner,
                        "Subject" => FindBy::Subject,
                        "Schedule" => FindBy::Schedule,
                        "Run" => FindBy::CleanupRun,
                        _ => FindBy::All,
                    };
                    match by.path(&d.get_find_key()) {
                        Ok(path) => (Api::Controller, path),
                        Err(why) => return toast(window, &why),
                    }
                }
                L_JOBS => (Api::Controller, "/v1/backup/jobs?limit=50".to_string()),
                L_PREVIEW => (Api::Controller, "/v1/cleanup/preview".to_string()),
                L_HOLDS => (
                    Api::Controller,
                    format!(
                        "/v1/holds?status={}",
                        d.get_hold_filter().to_ascii_lowercase()
                    ),
                ),
                L_RANKS => (Api::Controller, "/v1/commands/ranks".to_string()),
                L_BANS => (Api::Controller, "/v1/commands/bans".to_string()),
                L_AUDIT => (Api::Controller, "/v1/commands/audit?limit=100".to_string()),
                L_PLUGINS => {
                    // The current overrides first, so a change starts from them.
                    send(
                        window,
                        Tag::List(L_PLUGIN_SETTINGS),
                        Api::Controller,
                        "GET",
                        "/v1/commands/settings".into(),
                        None,
                    );
                    (Api::Controller, "/v1/commands/catalog".to_string())
                }
                L_UPDATES => {
                    if !with(|s| s.has_supervisor_api).unwrap_or(false) {
                        return set_state(
                            window,
                            L_UPDATES,
                            st(
                                4,
                                "Not available yet",
                                "Server updates need the supervisor's operator API. Start the app with --supervisor-api <port> (the [api] listen port in supervisor.toml)",
                            ),
                        );
                    }
                    (Api::Supervisor, "/v1/updates".to_string())
                }
                _ => return,
            };
            set_state(window, code, st(1, "", ""));
            send(window, Tag::List(code), api, "GET", path, None);
        }
    }
}

/// Error text → a section state: "not available yet" for routes or features
/// this Controller or supervisor does not have, otherwise an error.
pub(crate) fn failure(error: &str, has_token: bool) -> MState {
    let missing = error == "HTTP 404"
        || error.contains("not-found") && !error.contains("hold-not-found")
        || error.contains("unconfigured")
        || error.contains("not-configured")
        || error.starts_with("HTTP 503");
    if error == "no-supervisor-api" {
        st(
            4,
            "Not available yet",
            "Start the app with --supervisor-api <port>",
        )
    } else if !has_token && (error.contains("401") || error.contains("unauthenticated")) {
        st(
            3,
            "Needs the operator token",
            "Start the app with --operator-token-file <file> (the Controller's token)",
        )
    } else if missing {
        let note = if error.contains("backup-vault-unconfigured") {
            "The Controller has no backup vault configured".to_string()
        } else if error.contains("backup-jobs-unconfigured") {
            "The Controller has no backup vault configured, so it cannot queue backup, restore or cleanup jobs".to_string()
        } else if error.contains("updates-not-configured") {
            "The supervisor has no update_config, so there is no install channel".to_string()
        } else if error.contains("backup-index") {
            "The Controller has no backup index configured".to_string()
        } else {
            format!("This Controller or supervisor does not offer it ({error})")
        };
        st(4, "Not available yet", &note)
    } else if error == "not reachable" || error == "timed out" {
        st(
            3,
            &format!("The server is {error}"),
            "It is retried when you choose Refresh",
        )
    } else {
        st(3, "Could not load", error)
    }
}

fn done(window: &AppWindow, tag: Tag, result: Result<(u16, Value), String>) {
    let has_token = with(|s| s.has_token).unwrap_or(false);
    if let (Tag::List(L_PLUGINS), Ok((_, value))) = (&tag, &result) {
        // L3-18: the same catalogue lists what a custom rank may allow.
        let catalog = rk::parse_catalog(value).unwrap_or_default();
        with(|s| s.data.catalog = catalog);
        render_editor(window, true);
    }
    match tag {
        Tag::RankWrite(message, editor) => match result {
            Ok((status, _)) => {
                window.global::<MaintData>().set_rank_edit_error("".into());
                let message = if status == 201 {
                    message.replace(" is saved", " is created")
                } else {
                    message
                };
                toast(window, &format!("{message}."));
                load(window, L_RANKS);
                load(window, L_AUDIT);
            }
            Err(error) => {
                let text = rk::refused_words(&error).unwrap_or_else(|| write_failure(&error));
                if editor {
                    window
                        .global::<MaintData>()
                        .set_rank_edit_error(text.clone().into());
                }
                toast(window, &format!("Not changed: {text}"));
            }
        },
        Tag::Write(message, reload) => match result {
            Ok(_) => {
                toast(window, &format!("{message}."));
                for code in reload {
                    load(window, code);
                }
            }
            Err(error) => {
                // L3-17: a refused keep list is marked under its box.
                if let Some(field) = ex::refused_field(&error) {
                    let d = window.global::<MaintData>();
                    let text = ex::refused_text(field);
                    if field == ex::FACTIONS {
                        d.set_exempt_factions_error(text.into());
                    } else {
                        d.set_exempt_names_error(text.into());
                    }
                }
                toast(window, &write_failure(&error))
            }
        },
        Tag::Inspect(id) => match result {
            Ok((_, value)) => render_inspect(window, &id, &value),
            Err(error) => toast(window, &format!("Could not inspect {id}: {error}")),
        },
        Tag::List(L_PLUGIN_SETTINGS) => match result {
            Ok((_, value)) => {
                with(|s| s.data.overrides = Some(Overrides::from_settings(&value)));
            }
            Err(error) => {
                with(|s| s.data.overrides = None);
                set_state(window, L_PLUGINS, failure(&error, has_token));
            }
        },
        Tag::List(L_PLUGINS)
            if result
                .as_ref()
                .is_ok_and(|(_, v)| v["extensions"].is_null()) =>
        {
            set_state(
                window,
                L_PLUGINS,
                st(
                    4,
                    "Not available yet",
                    "This Controller does not report plugin commands (L5 slice C)",
                ),
            );
            clear_list(L_PLUGINS);
        }
        Tag::List(L_PREVIEW)
            if result
                .as_ref()
                .err()
                .and_then(|e| ex::refused_field(e))
                .is_some() =>
        {
            // L3-17: `422 cleanup-policy-invalid` names the list in the
            // Controller's own policy file.
            let field = result.err().and_then(|e| ex::refused_field(&e));
            set_state(
                window,
                L_PREVIEW,
                st(
                    3,
                    "The Controller's cleanup policy is refused",
                    &ex::preview_refused(field.unwrap_or(ex::NAMES)),
                ),
            );
            clear_list(L_PREVIEW);
        }
        Tag::List(code) => match result {
            Err(error) => {
                set_state(window, code, failure(&error, has_token));
                clear_list(code);
            }
            Ok((_, value)) => {
                let ok = render(window, code, &value);
                set_state(
                    window,
                    code,
                    if ok {
                        st(2, "", "")
                    } else {
                        st(
                            3,
                            "Unexpected answer",
                            "The response did not have the documented shape",
                        )
                    },
                );
            }
        },
    }
}

fn clear_list(code: i32) {
    with(|s| {
        let m = &s.models;
        match code {
            L_ARCHIVES => m.archives.set_vec(Vec::new()),
            L_JOBS => m.jobs.set_vec(Vec::new()),
            L_PREVIEW => {
                m.preview.set_vec(Vec::new());
                m.preview_info.set_vec(Vec::new());
            }
            L_HOLDS => m.holds.set_vec(Vec::new()),
            L_RANKS => {
                m.ranks.set_vec(Vec::new());
                m.assignments.set_vec(Vec::new());
            }
            L_BANS => m.bans.set_vec(Vec::new()),
            L_AUDIT => m.audit.set_vec(Vec::new()),
            L_PLUGINS => m.plugins.set_vec(Vec::new()),
            L_UPDATES => {
                m.channel.set_vec(Vec::new());
                m.installs.set_vec(Vec::new());
                m.roll.set_vec(Vec::new());
            }
            _ => {}
        }
    });
}

fn render(window: &AppWindow, code: i32, value: &Value) -> bool {
    let now = m::now_ms();
    match code {
        L_ARCHIVES => {
            let Some((list, truncated)) = m::parse_archives(value) else {
                return false;
            };
            if truncated {
                toast(window, "Showing the first results only. Narrow the search.");
            }
            let mut list = list;
            // Newest first, like Recent jobs and the audit log.
            list.sort_by_key(|a| std::cmp::Reverse(a.created_ms));
            with(|s| {
                s.data.archives = list;
                render_archives(s);
            });
        }
        L_JOBS => {
            let Some(jobs) = m::parse_jobs(value) else {
                return false;
            };
            let rows: Vec<MRow> = jobs
                .iter()
                .map(|j| {
                    let mut actions = Vec::new();
                    if j.cancellable() {
                        actions.push("Cancel");
                    }
                    if j.kind == "cleanup" && !j.removed.is_empty() {
                        actions.push("Show archives");
                    }
                    let removed = j
                        .removed
                        .iter()
                        .map(|(s, a)| format!("{s} → {a}"))
                        .collect::<Vec<_>>()
                        .join(" · ");
                    row(
                        &j.id,
                        j.title(),
                        j.detail(now),
                        removed,
                        (
                            crate::app::atlas::title_case(&j.state),
                            m::job_tone(&j.state),
                        ),
                        &actions,
                    )
                })
                .collect();
            with(|s| {
                s.data.jobs = jobs;
                s.models.jobs.set_vec(rows);
            });
        }
        L_PREVIEW => {
            let Some(p) = m::parse_preview(value) else {
                return false;
            };
            let counts = p
                .counts
                .iter()
                .map(|(k, v)| format!("{v} {k}"))
                .collect::<Vec<_>>()
                .join(" · ");
            let info_rows = info(vec![
                ("Policy", p.policy.clone()),
                (
                    "Snapshot",
                    if p.stale {
                        format!("{} · STALE: every candidate is held", p.age)
                    } else {
                        p.age.clone()
                    },
                ),
                ("Counts", counts),
            ]);
            let rows: Vec<MRow> = p
                .candidates
                .iter()
                .map(|(id, what)| {
                    let tone = if what.starts_with("held") {
                        2
                    } else if what.starts_with("excluded") {
                        0
                    } else {
                        1
                    };
                    let status = what.split(" · ").next().unwrap_or_default().to_string();
                    row(
                        id,
                        id.clone(),
                        String::new(),
                        what.clone(),
                        (status, tone),
                        &[],
                    )
                })
                .collect();
            with(|s| {
                s.models.preview_info.set_vec(info_rows);
                s.models.preview.set_vec(rows);
            });
        }
        L_HOLDS => {
            let Some(holds) = m::parse_holds(value) else {
                return false;
            };
            let rows: Vec<MRow> = holds
                .iter()
                .map(|h| {
                    let mut actions = Vec::new();
                    if h.open {
                        actions.push("Release");
                        actions.push("Retry");
                        if m::abandon_allowed(&h.phase) {
                            actions.push("Abandon");
                        }
                    }
                    row(
                        &h.id,
                        h.title(),
                        h.summary(now),
                        [h.detail.clone(), h.note.clone().unwrap_or_default()]
                            .into_iter()
                            .filter(|t| !t.is_empty())
                            .collect::<Vec<_>>()
                            .join(" · "),
                        if h.open {
                            ("Open".into(), 2)
                        } else {
                            ("Resolved".into(), 1)
                        },
                        &actions,
                    )
                })
                .collect();
            with(|s| {
                s.data.holds = holds;
                s.models.holds.set_vec(rows);
            });
        }
        L_RANKS => {
            let Some(r) = m::parse_ranks(value) else {
                return false;
            };
            let ranks: Vec<MRow> = r
                .ranks
                .iter()
                .map(|k| {
                    let mut parts = Vec::new();
                    if !k.grants.is_empty() {
                        parts.push(format!("also: {}", k.grants.join(", ")));
                    }
                    if !k.denies.is_empty() {
                        parts.push(format!("never: {}", k.denies.join(", ")));
                    }
                    row(
                        &k.name,
                        k.name.clone(),
                        if k.builtin {
                            "Built-in".into()
                        } else {
                            format!("Custom · based on {}", k.base)
                        },
                        parts.join(" · "),
                        (String::new(), 0),
                        if k.builtin { &[] } else { &["Edit", "Delete"] },
                    )
                })
                .collect();
            let assignments: Vec<MRow> = r
                .assignments
                .iter()
                .map(|(s, k)| {
                    row(
                        s,
                        s.clone(),
                        String::new(),
                        String::new(),
                        (k.clone(), 1),
                        &["Remove rank"],
                    )
                })
                .collect();
            // L3-18: every rank, owner included (the assignment confirms).
            let names: Vec<SharedString> = r
                .ranks
                .iter()
                .map(|k| SharedString::from(k.name.as_str()))
                .collect();
            let d = window.global::<MaintData>();
            if d.get_assign_rank().is_empty()
                && let Some(first) = names.first()
            {
                d.set_assign_rank(first.clone());
            }
            d.set_rank_names(ModelRc::from(Rc::new(VecModel::from(names))));
            with(|s| {
                s.models.ranks.set_vec(ranks);
                s.models.assignments.set_vec(assignments);
                s.data.ranks = r;
            });
        }
        L_BANS => {
            let Some(bans) = m::parse_bans(value) else {
                return false;
            };
            let rows: Vec<MRow> = bans
                .iter()
                .map(|b| {
                    row(
                        &b.subject,
                        b.subject.clone(),
                        format!("banned by {} {}", b.by, m::ago_ms(b.created_ms, now)),
                        b.reason.clone(),
                        match b.expires_ms {
                            Some(at) if at > now => {
                                (format!("Until {}", crate::app::atlas::age(at - now)), 2)
                            }
                            _ => ("Permanent".into(), 3),
                        },
                        &["Unban"],
                    )
                })
                .collect();
            with(|s| s.models.bans.set_vec(rows));
        }
        L_AUDIT => {
            let Some((entries, _)) = m::parse_audit(value) else {
                return false;
            };
            let mut rows: Vec<MRow> = entries
                .iter()
                .map(|e| {
                    let target = if e.target.is_empty() {
                        String::new()
                    } else {
                        format!(" → {}", e.target)
                    };
                    row(
                        &e.seq.to_string(),
                        format!("{} ran {}{target}", e.actor, e.command),
                        format!(
                            "#{} · {}{}",
                            e.seq,
                            m::ago_ms(e.at_ms, now),
                            if e.node.is_empty() {
                                String::new()
                            } else {
                                format!(" · on {}", e.node)
                            }
                        ),
                        [e.reason.clone(), e.outcome.clone()]
                            .into_iter()
                            .filter(|t| !t.is_empty())
                            .collect::<Vec<_>>()
                            .join(" · "),
                        (
                            crate::app::atlas::title_case(&e.decision),
                            if e.decision == "allowed" { 1 } else { 3 },
                        ),
                        &[],
                    )
                })
                .collect();
            rows.reverse();
            with(|s| s.models.audit.set_vec(rows));
        }
        L_PLUGINS => {
            let Some(list) = c::parse_extensions(value) else {
                return false;
            };
            let rows: Vec<MRow> = list
                .iter()
                .map(|e| {
                    let overridden = e.effective_level != e.level;
                    let level = crate::app::atlas::title_case(&e.effective_level);
                    let status = if e.disabled {
                        ("Disabled".to_string(), 3)
                    } else if overridden {
                        (format!("{level} and up · yours"), 2)
                    } else {
                        (format!("{level} and up"), 1)
                    };
                    let default = if overridden {
                        format!("Plugin default: {}", e.level)
                    } else {
                        String::new()
                    };
                    let actions: &[&str] = if e.disabled {
                        &["Set level", "Enable"]
                    } else {
                        &["Set level", "Disable"]
                    };
                    row(
                        &e.name,
                        e.chat_form(),
                        format!(
                            "{} · plugin {} · on {} · registered {}",
                            e.name,
                            e.plugin,
                            e.node,
                            m::ago_ms(e.registered_ms, now)
                        ),
                        [e.summary.clone(), e.usage.clone(), default]
                            .into_iter()
                            .filter(|t| !t.is_empty())
                            .collect::<Vec<_>>()
                            .join(" · "),
                        status,
                        actions,
                    )
                })
                .collect();
            with(|s| {
                s.data.extensions = list;
                s.models.plugins.set_vec(rows);
            });
        }
        L_UPDATES => {
            let Some(u) = m::parse_updates(value) else {
                return false;
            };
            let channel = info(vec![
                (
                    "Current",
                    format!(
                        "Build {} · {}",
                        u.current_build.as_deref().unwrap_or("unknown"),
                        u.current
                    ),
                ),
                (
                    "Previous",
                    match &u.previous {
                        Some(p) => format!(
                            "Build {} · {p}",
                            u.previous_build.as_deref().unwrap_or("unknown")
                        ),
                        None => "None (nothing to roll back to)".into(),
                    },
                ),
                (
                    "Rolling update",
                    if u.roll_detail.is_empty() {
                        crate::app::atlas::title_case(&u.roll_state)
                    } else {
                        format!(
                            "{} · {}",
                            crate::app::atlas::title_case(&u.roll_state),
                            u.roll_detail
                        )
                    },
                ),
            ]);
            let installs: Vec<MRow> = u
                .installs
                .iter()
                .map(|i| {
                    let blocker = i.promote_blocker();
                    let actions: &[&str] = if blocker.is_none() {
                        &["Promote", "Roll out"]
                    } else {
                        &[]
                    };
                    row(
                        &i.path,
                        format!("Build {}", i.build.as_deref().unwrap_or("unknown")),
                        format!(
                            "{} · {} · {}",
                            i.name,
                            if i.sealed { "Sealed" } else { "Not sealed" },
                            i.canary_text()
                        ),
                        blocker.unwrap_or_default().to_string(),
                        (crate::app::atlas::title_case(&i.role), i.role_tone()),
                        actions,
                    )
                })
                .collect();
            let roll: Vec<MRow> = u
                .roll_nodes
                .iter()
                .map(|(n, r, d)| {
                    let tone = match r.as_str() {
                        "restarted" => 1,
                        "failed" => 3,
                        "pending" => 2,
                        _ => 0,
                    };
                    row(
                        n,
                        n.clone(),
                        String::new(),
                        d.clone(),
                        (crate::app::atlas::title_case(r), tone),
                        &[],
                    )
                })
                .collect();
            window
                .global::<MaintData>()
                .set_can_rollback(u.previous.is_some());
            with(|s| {
                s.models.channel.set_vec(channel);
                s.models.installs.set_vec(installs);
                s.models.roll.set_vec(roll);
            });
        }
        _ => return false,
    }
    true
}

fn render_archives(s: &mut State) {
    let now = m::now_ms();
    let rows: Vec<MRow> = s
        .data
        .archives
        .iter()
        .map(|a| {
            let mut r = row(
                &a.id,
                a.title(),
                a.summary(now),
                [
                    Some(format!("archive {}", a.id)),
                    a.subject.as_ref().map(|x| format!("subject {x}")),
                    a.schedule.as_ref().map(|x| format!("schedule {x}")),
                    a.cleanup_run.as_ref().map(|x| format!("cleanup run {x}")),
                ]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(" · "),
                a.status(),
                &["Inspect"],
            );
            r.selected = s.data.selected.as_deref() == Some(a.id.as_str());
            r
        })
        .collect();
    s.models.archives.set_vec(rows);
}

fn render_inspect(window: &AppWindow, id: &str, value: &Value) {
    let manifest = &value["manifest"];
    let payload = &value["payload"];
    let text = |v: &Value| match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => {
            if *b {
                "yes".into()
            } else {
                "no".into()
            }
        }
        _ => String::new(),
    };
    let members = manifest["members"].as_array().map(|m| m.len()).unwrap_or(0);
    let rows = info(vec![
        ("Archive", id.to_string()),
        ("Owner", text(&manifest["owner"])),
        (
            "Grids",
            format!(
                "{} grids · {} blocks · {members} members",
                text(&manifest["gridCount"]),
                text(&manifest["blockCount"])
            ),
        ),
        ("Verified", text(&manifest["verified"])),
        (
            "Payload",
            if payload["intact"] == true {
                "Present and intact".into()
            } else if payload["present"] == true {
                "Present but its checksum does not match".into()
            } else {
                "Missing".into()
            },
        ),
        (
            "Restores",
            value["restores"]
                .as_array()
                .map(|r| r.len().to_string())
                .unwrap_or_default(),
        ),
        (
            "Readiness",
            match (text(&value["readiness"]).as_str(), text(&value["reason"])) {
                ("refused", reason) => format!("Refused: {reason}"),
                (_, _) => {
                    "Can be restored. The server re-checks placement on its game thread.".into()
                }
            },
        ),
    ]);
    let d = window.global::<MaintData>();
    d.set_archive_title(format!("Archive {id}").into());
    with(|s| s.models.archive_info.set_vec(rows));
}

fn row_action(window: &AppWindow, list: &str, key: &str, action: &str) {
    let d = window.global::<MaintData>();
    match (list, action) {
        ("archives", "Inspect") => {
            with(|s| {
                s.data.selected = Some(key.to_string());
                render_archives(s);
            });
            d.set_archive_title(format!("Archive {key}").into());
            send(
                window,
                Tag::Inspect(key.to_string()),
                Api::Controller,
                "GET",
                format!("/v1/backup/archives/{}", m::encode(key)),
                None,
            );
        }
        ("archive", "Restore") => {
            let Some(archive) = with(|s| s.data.selected.clone()).flatten() else {
                return toast(window, "Inspect an archive first.");
            };
            let node = d.get_restore_node().to_string();
            if node.is_empty() {
                return toast(window, "Choose the server to restore on.");
            }
            let placement = d.get_placement().to_string();
            ask(
                window,
                Pending::Restore {
                    archive: archive.clone(),
                    node: node.clone(),
                    placement: placement.clone(),
                },
                format!(
                    "Restore {archive} on {node} at its {placement} position? The server checks that the spot is free and the grid is not already there, then spawns it and saves."
                ),
                "Restore",
            );
        }
        ("jobs", "Cancel") => send(
            window,
            Tag::Write("Job cancelled".into(), vec![L_JOBS]),
            Api::Controller,
            "POST",
            format!("/v1/backup/jobs/{}/cancel", m::encode(key)),
            Some(json!({})),
        ),
        ("jobs", "Show archives") => {
            d.set_find_by("Run".into());
            d.set_find_key(key.into());
            load(window, L_ARCHIVES);
        }
        ("holds", action @ ("Release" | "Retry" | "Abandon")) => {
            let Some(hold) = with(|s| s.data.holds.iter().find(|h| h.id == key).cloned()).flatten()
            else {
                return;
            };
            let verb = action.to_ascii_lowercase();
            let pending = Pending::Resolve {
                id: hold.id.clone(),
                action: verb.clone(),
                revision: hold.revision.clone(),
                note: d.get_hold_note().to_string(),
            };
            if verb == "abandon" {
                ask(
                    window,
                    pending,
                    format!(
                        "Abandon the transfer of {}? The grid stays on {} and the staged copy is dropped. This cannot be undone.",
                        hold.grid, hold.owner_node
                    ),
                    "Abandon transfer",
                );
            } else {
                run(window, pending);
            }
        }
        ("ranks", "Edit") => {
            let found =
                with(|s| s.data.ranks.ranks.iter().find(|k| k.name == key).cloned()).flatten();
            if let Some(rank) = found {
                with(|s| s.data.editor = rk::Editor::from_rank(&rank));
                render_editor(window, false);
                toast(window, &format!("Editing {key} below."));
            }
        }
        ("ranks", "Delete") => ask(
            window,
            Pending::DeleteRank(key.to_string()),
            rk::delete_question(key),
            "Delete rank",
        ),
        ("assignments", "Remove rank") => send(
            window,
            Tag::Write(format!("{key} is a player again"), vec![L_RANKS]),
            Api::Controller,
            "DELETE",
            format!("/v1/commands/subjects/{}/rank", m::encode(key)),
            None,
        ),
        ("bans", "Unban") => send(
            window,
            Tag::Write(format!("{key} is unbanned"), vec![L_BANS, L_AUDIT]),
            Api::Controller,
            "DELETE",
            format!("/v1/commands/bans/{}", m::encode(key)),
            None,
        ),
        ("plugins", "Set level") => {
            let found =
                with(|s| s.data.extensions.iter().find(|e| e.name == key).cloned()).flatten();
            if let Some(e) = found {
                d.set_plugin_selected(e.name.clone().into());
                d.set_plugin_selected_label(e.chat_form().into());
                d.set_plugin_level(e.effective_level.clone().into());
            }
        }
        ("plugins", "Close") => d.set_plugin_selected("".into()),
        ("plugins", action @ ("Disable" | "Enable")) => {
            let off = action == "Disable";
            let label = with(|s| {
                s.data
                    .extensions
                    .iter()
                    .find(|e| e.name == key)
                    .map(|e| e.chat_form())
            })
            .flatten()
            .unwrap_or_else(|| key.to_string());
            let message = if off {
                format!("{label} is disabled on every server")
            } else {
                format!("{label} is enabled again")
            };
            write_overrides(window, |o| o.set_disabled(key, off), message);
        }
        ("installs", "Promote") => ask(
            window,
            Pending::Promote(key.to_string()),
            format!(
                "Promote {key}? It becomes the current build; the old one becomes previous. Each server moves to it at its next restart."
            ),
            "Promote",
        ),
        ("installs", "Roll out") => ask(
            window,
            Pending::Roll(key.to_string()),
            format!(
                "Roll out {key} now? It is promoted, then each server announces a countdown, saves, restarts on it and must come back ready before the next one starts. A failure stops the roll."
            ),
            "Start rolling update",
        ),
        _ => {}
    }
}

fn choose_policy(window: &AppWindow) {
    match crate::slint_setup::choose(window, Kind::OpenJson, "Choose a cleanup policy") {
        Ok(Some(path)) => open_policy(window, &path),
        Ok(None) => {}
        Err(why) => toast(window, &format!("The file dialog failed: {why}")),
    }
}

/// Reads a cleanup policy file into Run a cleanup (the Choose… button, or
/// `--cleanup-policy <file>` at start), and its keep lists into the boxes.
pub fn open_policy(window: &AppWindow, path: &Path) {
    let read = std::fs::read_to_string(path)
        .map_err(|e| format!("Could not read the file ({})", e.kind()))
        .and_then(|t| {
            let policy = m::policy_from_file(&t)?;
            let doc: Value = serde_json::from_str(t.trim_start_matches('\u{feff}'))
                .map_err(|e| format!("The policy file is not JSON ({e})."))?;
            Ok((policy, doc))
        });
    match read {
        Ok((policy, doc)) => {
            let (factions, names) = ex::boxes_of(&policy);
            with(|s| {
                s.data.policy = Some(policy);
                s.data.policy_doc = Some(doc);
                s.data.policy_path = Some(path.to_path_buf());
            });
            let d = window.global::<MaintData>();
            d.set_exempt_factions(factions.into());
            d.set_exempt_names(names.into());
            d.set_policy_loaded(true);
            show_policy(window, path);
            check_exemptions(window);
            toast(window, "Policy loaded.");
        }
        Err(why) => toast(window, &why),
    }
}

fn show_policy(window: &AppWindow, path: &Path) {
    let archive_first = with(|s| s.data.policy.clone())
        .flatten()
        .is_some_and(|p| p["archiveBeforeRemoval"] == true);
    window.global::<MaintData>().set_policy_file(
        format!(
            "{}{}",
            path.display(),
            if archive_first {
                " · archives before removal"
            } else {
                " · dry run only (no archive-first)"
            }
        )
        .into(),
    );
}

/// The loaded policy with the boxes' keep lists in it (and its revision one
/// up when they changed), as it goes with a dry run, an apply or Save as.
fn edited_policy(window: &AppWindow) -> Option<Value> {
    let loaded = with(|s| s.data.policy.clone()).flatten()?;
    let d = window.global::<MaintData>();
    Some(ex::with_lists(
        &loaded,
        &ex::parse_factions(&d.get_exempt_factions()),
        &ex::parse_names(&d.get_exempt_names()),
    ))
}

/// The same checks as the Controller, in words under each box. Advisory:
/// the Controller judges what is sent, and its refusal replaces these.
fn check_exemptions(window: &AppWindow) {
    let d = window.global::<MaintData>();
    let factions = ex::parse_factions(&d.get_exempt_factions());
    let names = ex::parse_names(&d.get_exempt_names());
    d.set_exempt_factions_error(ex::check_factions(&factions).unwrap_or_default().into());
    d.set_exempt_names_error(ex::check_names(&names).unwrap_or_default().into());
    let changed = with(|s| s.data.policy.clone())
        .flatten()
        .is_some_and(|p| ex::with_lists(&p, &factions, &names)["revision"] != p["revision"]);
    let mut summary = ex::summary(&factions, &names);
    if changed {
        summary.push_str(". Changed here: a run sends it as the next revision; Save as… keeps it");
    }
    d.set_exempt_summary(summary.into());
}

/// Save as…: writes the policy with the edited keep lists to a file the
/// owner picks (the name it came from is offered first).
fn save_policy(window: &AppWindow) {
    let Some(policy) = edited_policy(window) else {
        return toast(window, "Choose a cleanup policy file first.");
    };
    let doc = with(|s| s.data.policy_doc.clone())
        .flatten()
        .unwrap_or(Value::Null);
    let name = with(|s| s.data.policy_path.clone())
        .flatten()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "cleanup-policy.json".into());
    match crate::slint_setup::choose(window, Kind::SaveJson(&name), "Save the cleanup policy") {
        Ok(Some(path)) => {
            let text = ex::file_text(&doc, &policy);
            match std::fs::write(&path, &text) {
                Ok(()) => {
                    let doc: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
                    with(|s| {
                        s.data.policy = Some(policy.clone());
                        s.data.policy_doc = Some(doc);
                        s.data.policy_path = Some(path.clone());
                    });
                    show_policy(window, &path);
                    check_exemptions(window);
                    toast(
                        window,
                        &format!(
                            "Saved as revision {} to {}.",
                            policy["revision"],
                            path.display()
                        ),
                    );
                }
                Err(e) => toast(
                    window,
                    &format!("Not saved: could not write the file ({}).", e.kind()),
                ),
            }
        }
        Ok(None) => {}
        Err(why) => toast(window, &format!("The file dialog failed: {why}")),
    }
}

/// Changes the extension overrides from the last read and writes them back.
fn write_overrides(window: &AppWindow, change: impl FnOnce(&mut Overrides), message: String) {
    let Some(mut overrides) = with(|s| s.data.overrides.clone()).flatten() else {
        return toast(
            window,
            "The current plugin settings are not loaded yet. Choose Refresh.",
        );
    };
    change(&mut overrides);
    send(
        window,
        Tag::Write(message, vec![L_PLUGINS]),
        Api::Controller,
        "PUT",
        "/v1/commands/settings/extensions".into(),
        Some(overrides.body()),
    );
}

/// A refused or failed write, in plain words. `store-busy` was refused before
/// anything changed; a `store-timeout` write may still have been saved.
pub(crate) fn write_failure(error: &str) -> String {
    if error.contains("store-busy") {
        "The Controller is busy writing to disk, so nothing was changed. Try again in a moment."
            .into()
    } else if error.contains("store-timeout") {
        "The Controller took too long to save. The change may or may not have been saved: choose Refresh to check before trying again.".into()
    } else {
        format!("Refused: {error}")
    }
}

/// L3-18: the custom-rank editor from `Data.editor` and the catalogue.
/// `typed`: keep the name being typed (a base or command change, or the
/// catalogue arriving) instead of the editor's own (Edit, New rank).
fn render_editor(window: &AppWindow, typed: bool) {
    if typed {
        let name = window
            .global::<MaintData>()
            .get_rank_edit_name()
            .trim()
            .to_string();
        with(|s| s.data.editor.name = name);
    }
    let Some((editor, catalog)) = with(|s| (s.data.editor.clone(), s.data.catalog.clone())) else {
        return;
    };
    let d = window.global::<MaintData>();
    let existing = with(|s| {
        s.data
            .ranks
            .ranks
            .iter()
            .any(|k| !k.builtin && k.name == editor.name)
    })
    .unwrap_or(false);
    d.set_rank_edit_title(
        if existing {
            format!("Edit custom rank {}", editor.name)
        } else {
            "New custom rank".to_string()
        }
        .into(),
    );
    d.set_rank_edit_name(editor.name.clone().into());
    d.set_rank_edit_base(editor.base.clone().into());
    d.set_rank_edit_note(rk::base_note(&editor.base).into());
    d.set_rank_edit_summary(editor.summary().into());
    d.set_rank_edit_error("".into());
    d.set_rank_cmds_note(
        if catalog.is_empty() {
            "The command list comes from the Controller's catalogue. Choose Refresh on Plugin commands to load it."
        } else {
            ""
        }
        .into(),
    );
    let rows: Vec<RankCmd> = catalog
        .iter()
        .map(|c| {
            let by_base = if editor.base_runs(&c.level) {
                "in its base"
            } else {
                "not in its base"
            };
            RankCmd {
                name: c.name.clone().into(),
                detail: format!("{} and up · {by_base}", c.level).into(),
                choice: editor.choice(&c.name).into(),
            }
        })
        .collect();
    with(|s| s.models.rank_cmds.set_vec(rows));
}

/// L3-18: `PUT /v1/commands/ranks/{name}` with the editor's rank.
fn save_rank(window: &AppWindow) {
    let d = window.global::<MaintData>();
    let name = d.get_rank_edit_name().trim().to_string();
    let Some(editor) = with(|s| {
        s.data.editor.name = name;
        s.data.editor.clone()
    }) else {
        return;
    };
    if let Err(why) = editor.check_name() {
        d.set_rank_edit_error(why.clone().into());
        return toast(window, &why);
    }
    d.set_rank_edit_error("".into());
    send(
        window,
        Tag::RankWrite(format!("Rank {} is saved", editor.name), true),
        Api::Controller,
        "PUT",
        format!("/v1/commands/ranks/{}", m::encode(&editor.name)),
        Some(editor.put_body()),
    );
}
