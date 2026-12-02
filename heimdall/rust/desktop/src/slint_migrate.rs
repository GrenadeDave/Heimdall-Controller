//! L6-03: the Universe editor's "Create cluster from this world" panel.
//!
//! The work is `heimdall_migrate::cluster` (lane L6). This file only wires it
//! to the UI. Slint objects stay on the UI thread. Reading the world, the
//! preview, the migration and undo run on worker threads and post back with
//! `invoke_from_event_loop`. The draft is read and edited on the UI thread
//! through `slint_editor::with_draft`.

use crate::{AppWindow, EditorData, MgNode, MgStraddler, MigrateData};
use heimdall_migrate::Decision;
use heimdall_migrate::cluster::{self, Preview, Progress, Source, Target};
use serde_json::Value;
use slint::{ComponentHandle, ModelRc, SharedString, VecModel, Weak};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

const CHOOSE: &str = "Choose a server…";
const UNDECIDED: &str = "Undecided";
const GENERAL: &str = "Keep in General";
const ASSIGN: &str = "Assign to ";

#[derive(Clone, Copy, PartialEq)]
enum Ask {
    Create,
    Undo,
}

#[derive(Default)]
struct State {
    /// Heimdall's data folder (`data\`, holding `heimdall.json`).
    data_root: Option<PathBuf>,
    source_path: Option<PathBuf>,
    source: Option<Arc<Source>>,
    reading: bool,
    busy: bool,
    ask: Option<Ask>,
    undo_id: Option<String>,
    /// Bumped on every refresh, so a stale preview is dropped.
    generation: u64,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

fn with<T>(f: impl FnOnce(&mut State) -> T) -> T {
    STATE.with(|cell| f(&mut cell.borrow_mut()))
}

fn strings(items: Vec<String>) -> ModelRc<SharedString> {
    ModelRc::from(Rc::new(VecModel::from(
        items
            .into_iter()
            .map(SharedString::from)
            .collect::<Vec<_>>(),
    )))
}

/// `data\` from `--supervisor-state data\state\supervisor`.
fn data_root(supervisor_state: Option<PathBuf>) -> Option<PathBuf> {
    let root = supervisor_state?.parent()?.parent()?.to_path_buf();
    root.join("heimdall.json").is_file().then_some(root)
}

pub fn install(window: &AppWindow, supervisor_state: Option<PathBuf>) {
    with(|st| st.data_root = data_root(supervisor_state));
    // An owner coming back later can reach Undo without importing again.
    refresh_undo(window);
    let data = window.global::<MigrateData>();
    let weak = window.as_weak();
    data.on_open_panel({
        let weak = weak.clone();
        move || {
            if let Some(w) = weak.upgrade() {
                let data = w.global::<MigrateData>();
                data.set_open(true);
                data.set_result("".into());
                refresh(&w);
            }
        }
    });
    data.on_import_world({
        let weak = weak.clone();
        move || {
            if let Some(w) = weak.upgrade()
                && !with(|st| st.busy)
            {
                w.global::<MigrateData>().set_open(false);
                w.global::<EditorData>().invoke_import_world();
            }
        }
    });
    data.on_close_panel({
        let weak = weak.clone();
        move || {
            if let Some(w) = weak.upgrade()
                && !with(|st| st.busy)
            {
                w.global::<MigrateData>().set_open(false);
            }
        }
    });
    data.on_refresh({
        let weak = weak.clone();
        move || {
            if let Some(w) = weak.upgrade() {
                refresh(&w);
            }
        }
    });
    data.on_map_owner({
        let weak = weak.clone();
        move |node, server| {
            let Some(w) = weak.upgrade() else { return };
            if server.as_str() == CHOOSE {
                return;
            }
            crate::slint_editor::with_draft(&w, |draft| {
                if let Some(draft) = draft {
                    draft.edit(|plan| {
                        cluster::map_owner(plan, &node, &server);
                    });
                }
            });
            refresh(&w);
        }
    });
    data.on_decide({
        let weak = weak.clone();
        move |key, choice| {
            let Some(w) = weak.upgrade() else { return };
            let decision = if choice.as_str() == GENERAL {
                Decision::General
            } else if let Some(sector) = choice.strip_prefix(ASSIGN) {
                Decision::Assign(sector.to_string())
            } else {
                return;
            };
            let result = crate::slint_editor::with_draft(&w, |draft| match draft {
                Some(draft) => {
                    let mut plan = draft.value().clone();
                    cluster::decide(&mut plan, &key, &decision)?;
                    draft.edit(|value| *value = plan);
                    Ok(())
                }
                None => Err("There is no universe open.".to_string()),
            });
            if let Some(Err(error)) = result {
                show_result(&w, 3, error);
            }
            refresh(&w);
        }
    });
    data.on_create_ask({
        let weak = weak.clone();
        move || {
            let Some(w) = weak.upgrade() else { return };
            with(|st| st.ask = Some(Ask::Create));
            let data = w.global::<MigrateData>();
            data.set_confirm_label("Create cluster".into());
            data.set_confirm_text(
                "Create the cluster now? Each server's current world is set aside (Undo puts it back), a copy of the imported world goes in, and every ship or base that belongs on another server is backed up, then removed. Keep the servers stopped until it says Cluster created. A small world takes a few minutes per server; a very large one (hundreds of MB, thousands of grids) can take about an hour. Your original world is never changed."
                    .into(),
            );
        }
    });
    data.on_undo_ask({
        let weak = weak.clone();
        move || {
            let Some(w) = weak.upgrade() else { return };
            with(|st| st.ask = Some(Ask::Undo));
            let data = w.global::<MigrateData>();
            data.set_confirm_label("Undo migration".into());
            data.set_confirm_text(
                format!(
                    "{}? Each server gets back the world it had before. Anything played on the split worlds since is kept in the migration folder, not deleted. Stop the servers first.",
                    data.get_undo_text()
                )
                .into(),
            );
        }
    });
    data.on_cancel({
        let weak = weak.clone();
        move || {
            with(|st| st.ask = None);
            if let Some(w) = weak.upgrade() {
                w.global::<MigrateData>().set_confirm_text("".into());
            }
        }
    });
    data.on_confirm(move || {
        let Some(w) = weak.upgrade() else { return };
        w.global::<MigrateData>().set_confirm_text("".into());
        match with(|st| st.ask.take()) {
            Some(Ask::Create) => start_create(&w),
            Some(Ask::Undo) => start_undo(&w),
            None => {}
        }
    });
}

/// The servers in Heimdall's data folder, in supervisor order (the first one
/// hosts), for the import's default split of a world with no planets (L6-07).
/// Empty when the data folder is unknown or unreadable.
pub fn server_names() -> Vec<String> {
    with(|st| st.data_root.clone())
        .and_then(|root| Target::discover(&root).ok())
        .map(|t| t.servers.iter().map(|s| s.node.clone()).collect())
        .unwrap_or_default()
}

/// Called by the editor after "Import existing world…" succeeds. Reads the
/// world again on a worker (the editor's import reads it for the plan only).
pub fn imported(window: &AppWindow, path: &Path) {
    let path = path.to_path_buf();
    let generation = with(|st| {
        st.source_path = Some(path.clone());
        st.source = None;
        st.reading = true;
        st.generation += 1;
        st.generation
    });
    window.global::<MigrateData>().set_available(true);
    let weak = window.as_weak();
    std::thread::Builder::new()
        .name("heimdall-migrate-read".into())
        .spawn(move || {
            let read = Source::read(&path);
            let _ = slint::invoke_from_event_loop(move || {
                let Some(w) = weak.upgrade() else { return };
                let current = with(|st| {
                    if st.source_path.as_deref() != Some(path.as_path()) {
                        return false;
                    }
                    st.reading = false;
                    st.generation = st.generation.max(generation);
                    true
                });
                if !current {
                    return;
                }
                match read {
                    Ok(source) => with(|st| st.source = Some(Arc::new(source))),
                    Err(error) => show_result(&w, 3, error),
                }
                if w.global::<MigrateData>().get_open() {
                    refresh(&w);
                }
            });
        })
        .ok();
}

fn show_result(window: &AppWindow, tone: i32, text: impl Into<SharedString>) {
    let data = window.global::<MigrateData>();
    data.set_result(text.into());
    data.set_result_tone(tone);
}

/// Recomputes the preview on a worker from the current draft.
fn refresh(window: &AppWindow) {
    let data = window.global::<MigrateData>();
    let (source, reading, root, generation) = with(|st| {
        st.generation += 1;
        (
            st.source.clone(),
            st.reading,
            st.data_root.clone(),
            st.generation,
        )
    });
    let Some(source) = source else {
        refresh_undo(window);
        data.set_summary(
            if reading {
                "Reading the imported world… (a large world can take a few minutes)"
            } else {
                "Import a world first: choose Import existing world… below."
            }
            .into(),
        );
        data.set_ready(false);
        return;
    };
    let plan: Option<Value> =
        crate::slint_editor::with_draft(window, |draft| draft.as_ref().map(|d| d.value().clone()))
            .flatten();
    let Some(plan) = plan else {
        data.set_summary("There is no universe open.".into());
        data.set_ready(false);
        return;
    };
    data.set_summary("Checking the split…".into());
    let weak = window.as_weak();
    std::thread::Builder::new()
        .name("heimdall-migrate-preview".into())
        .spawn(move || {
            let target = root.as_deref().map(Target::discover);
            let (target, target_error) = match target {
                Some(Ok(target)) => (Some(target), None),
                Some(Err(error)) => (None, Some(error)),
                None => (None, None),
            };
            let preview = cluster::preview(target.as_ref(), &source, &plan);
            let undo = target.as_ref().and_then(cluster::last_migration);
            let servers: Vec<String> = target
                .as_ref()
                .map(|t| t.servers.iter().map(|s| s.node.clone()).collect())
                .unwrap_or_default();
            let _ = slint::invoke_from_event_loop(move || {
                let Some(w) = weak.upgrade() else { return };
                if with(|st| st.generation) != generation {
                    return;
                }
                show_preview(&w, &preview, servers, target_error);
                show_undo(&w, undo);
            });
        })
        .ok();
}

/// Looks up the last migration that can be undone (worker thread).
fn refresh_undo(window: &AppWindow) {
    let Some(root) = with(|st| st.data_root.clone()) else {
        return;
    };
    let weak = window.as_weak();
    std::thread::Builder::new()
        .name("heimdall-migrate-undo-state".into())
        .spawn(move || {
            let undo = Target::discover(&root)
                .ok()
                .and_then(|t| cluster::last_migration(&t));
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(w) = weak.upgrade() {
                    show_undo(&w, undo);
                }
            });
        })
        .ok();
}

fn show_undo(window: &AppWindow, undo: Option<cluster::Summary>) {
    let data = window.global::<MigrateData>();
    with(|st| st.undo_id = undo.as_ref().map(|u| u.id.clone()));
    data.set_can_undo(undo.is_some());
    if let Some(undo) = undo {
        data.set_undo_text(
            format!(
                "Undo the migration of {} ({}){}",
                cluster::when_text(undo.created_unix),
                undo.nodes.join(", "),
                match undo.state.as_str() {
                    "failed" => ", which stopped part-way",
                    "running" => ", which was interrupted",
                    _ => "",
                }
            )
            .into(),
        );
    }
}

fn show_preview(
    window: &AppWindow,
    preview: &Preview,
    servers: Vec<String>,
    error: Option<String>,
) {
    let data = window.global::<MigrateData>();
    data.set_summary(preview.summary.clone().into());
    data.set_balanced(preview.balanced);
    let busy = with(|st| st.busy);
    data.set_ready(preview.ready && !busy);
    let mut choices = vec![CHOOSE.to_string()];
    choices.extend(servers.iter().cloned());
    let nodes: Vec<MgNode> = preview
        .plan_nodes
        .iter()
        .map(|n| MgNode {
            node: n.node.clone().into(),
            choice: if n.is_server {
                n.node.clone()
            } else {
                CHOOSE.into()
            }
            .into(),
            detail: format!(
                "{} sector{} · {} groups · {} grids · {} blocks",
                n.sectors.len(),
                if n.sectors.len() == 1 { "" } else { "s" },
                n.groups,
                n.grids,
                n.blocks
            )
            .into(),
            ok: n.is_server,
        })
        .collect();
    data.set_nodes(ModelRc::from(Rc::new(VecModel::from(nodes))));
    data.set_servers(strings(choices));
    let straddlers: Vec<MgStraddler> = preview
        .straddlers
        .iter()
        .map(|s| {
            let mut options = vec![UNDECIDED.to_string()];
            options.extend(preview.sectors.iter().map(|id| format!("{ASSIGN}{id}")));
            options.push(GENERAL.into());
            let choice = match s.decision.as_deref() {
                None => UNDECIDED.to_string(),
                Some("general") => GENERAL.to_string(),
                Some(other) => format!(
                    "{ASSIGN}{}",
                    other
                        .trim_start_matches("assign")
                        .trim()
                        .trim_start_matches("to ")
                ),
            };
            MgStraddler {
                key: s.key.clone().into(),
                name: s.name.clone().into(),
                anchor: s.assigned_sector.clone().into(),
                title: format!("{} · {} blocks", s.name, s.blocks).into(),
                detail: format!(
                    "Its centre is in {}; it also reaches into {}.",
                    s.assigned_sector,
                    s.crosses.join(", ")
                )
                .into(),
                choice: choice.into(),
                options: strings(options),
            }
        })
        .collect();
    data.set_straddlers(ModelRc::from(Rc::new(VecModel::from(straddlers))));
    let mut blockers = preview.blockers.clone();
    if let Some(error) = error {
        blockers.insert(0, format!("Heimdall's data folder: {error}"));
    }
    data.set_blockers(strings(blockers));
}

fn progress_poster(weak: Weak<AppWindow>) -> impl FnMut(Progress) {
    move |p: Progress| {
        let weak = weak.clone();
        let line = p.line();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(w) = weak.upgrade() {
                w.global::<MigrateData>().set_progress(line.into());
            }
        });
    }
}

fn set_busy(window: &AppWindow, busy: bool) {
    with(|st| st.busy = busy);
    let data = window.global::<MigrateData>();
    data.set_busy(busy);
    if busy {
        data.set_ready(false);
        data.set_result("".into());
    }
}

fn start_create(window: &AppWindow) {
    let (source, root) = with(|st| (st.source.clone(), st.data_root.clone()));
    let (Some(source), Some(root)) = (source, root) else {
        show_result(
            window,
            3,
            "The world or Heimdall's data folder is not available.",
        );
        return;
    };
    let Some(plan) =
        crate::slint_editor::with_draft(window, |d| d.as_ref().map(|d| d.value().clone()))
            .flatten()
    else {
        return;
    };
    set_busy(window, true);
    window
        .global::<MigrateData>()
        .set_progress("Starting…".into());
    let weak = window.as_weak();
    std::thread::Builder::new()
        .name("heimdall-migrate-create".into())
        .spawn(move || {
            let mut post = progress_poster(weak.clone());
            let result = Target::discover(&root)
                .map_err(|message| cluster::Failure { id: None, message })
                .and_then(|target| cluster::create(&target, &source, &plan, &mut post));
            let _ = slint::invoke_from_event_loop(move || {
                let Some(w) = weak.upgrade() else { return };
                set_busy(&w, false);
                match result {
                    Ok(outcome) => {
                        let removed: usize = outcome.nodes.iter().map(|n| n.removed_groups).sum();
                        show_result(
                            &w,
                            1,
                            format!(
                                "Cluster created: {} servers; {} groups backed up and removed from the servers they don't belong on; {} player(s) and {} faction(s) added to Heimdall's player list. {}",
                                outcome.nodes.len(),
                                removed,
                                outcome.identities_seeded,
                                outcome.factions_created,
                                outcome.next
                            ),
                        );
                    }
                    Err(failure) => show_result(&w, 3, failure.message),
                }
                refresh(&w);
            });
        })
        .ok();
}

fn start_undo(window: &AppWindow) {
    let (root, id) = with(|st| (st.data_root.clone(), st.undo_id.clone()));
    let (Some(root), Some(id)) = (root, id) else {
        return;
    };
    set_busy(window, true);
    let weak = window.as_weak();
    std::thread::Builder::new()
        .name("heimdall-migrate-undo".into())
        .spawn(move || {
            let mut post = progress_poster(weak.clone());
            let result = Target::discover(&root).and_then(|t| cluster::undo(&t, &id, &mut post));
            let _ = slint::invoke_from_event_loop(move || {
                let Some(w) = weak.upgrade() else { return };
                set_busy(&w, false);
                match result {
                    Ok(outcome) => {
                        let mut text = format!(
                            "Undone: {} got their previous world back{}{}. Restart Heimdall so the Controller loads the previous sector map.",
                            outcome.servers_restored.join(", "),
                            if outcome.sector_plan_restored { ", the previous sector map is back" } else { "" },
                            if outcome.factions_removed > 0 {
                                format!(", {} factions removed from the registry", outcome.factions_removed)
                            } else {
                                String::new()
                            }
                        );
                        if outcome.departed_reverted > 0 {
                            text.push_str(&format!(
                                " The servers' backups no longer mark {} grid(s) as moved.",
                                outcome.departed_reverted
                            ));
                        }
                        for warning in &outcome.warnings {
                            text.push(' ');
                            text.push_str(warning);
                        }
                        show_result(&w, if outcome.warnings.is_empty() { 1 } else { 2 }, text);
                    }
                    Err(error) => show_result(&w, 3, error),
                }
                refresh(&w);
            });
        })
        .ok();
}
