//! Binds the `SetupData` Slint global to `app::setup_flow::Flow` (port step 3).
//! The flow and all file I/O run on the UI thread; dialogs are modal to the
//! app window.

use crate::app::dialogs::{self, Kind};
use crate::app::prefs::{self, ModsView, Prefs};
use crate::app::setup_flow::{self, Advance, Flow, QueryAction};
use crate::app::{clipboard, steam, thumbs};
use crate::{AppWindow, ModItem, SetupData};
use slint::{
    ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel,
};
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// The thumbnail worker (L3-11): which Workshop IDs it has been asked for,
/// and whether it is running.
#[derive(Default)]
struct Thumbs {
    asked: BTreeSet<u64>,
    busy: bool,
}

/// Thumbnails from the worker (Workshop ID, pixels), and whether it is done.
type Arrived = (Vec<(u64, Vec<u32>)>, bool);

thread_local! {
    /// Thumbnails posted by the worker, picked up by the next `with` (kept
    /// here so one that arrives while a file dialog holds the state is not lost).
    static ARRIVED: RefCell<Arrived> = const { RefCell::new((Vec::new(), false)) };
}

struct Bound {
    flow: Flow,
    mods: Rc<VecModel<ModItem>>,
    order: Rc<VecModel<ModItem>>,
    warnings: Rc<VecModel<SharedString>>,
    issues: Rc<VecModel<SharedString>>,
    available: Rc<VecModel<ModItem>>,
    load_order: Rc<VecModel<ModItem>>,
    bulk_report: Rc<VecModel<SharedString>>,
    selected_id: Option<String>,
    cache_dir: PathBuf,
    undo_timer: Rc<slint::Timer>,
    /// Workshop thumbnails that have arrived: Workshop ID → SIZE×SIZE ARGB.
    steam_thumbs: HashMap<u64, Vec<u32>>,
    thumbs: Thumbs,
    settings: Option<PathBuf>,
}

thread_local! {
    static BOUND: RefCell<Option<Bound>> = const { RefCell::new(None) };
}

fn hwnd(window: &AppWindow) -> isize {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match window
        .window()
        .window_handle()
        .window_handle()
        .map(|h| h.as_raw())
    {
        Ok(RawWindowHandle::Win32(h)) => h.hwnd.get(),
        _ => 0,
    }
}

fn hue(id: &str) -> f32 {
    let h = id.bytes().fold(2_166_136_261u32, |h, b| {
        (h ^ b as u32).wrapping_mul(16_777_619)
    });
    (h % 360) as f32 / 360.0
}

fn mod_item(
    flow: &Flow,
    workshop: &HashMap<u64, Vec<u32>>,
    entry: &crate::setup::ModEntry,
) -> ModItem {
    let priority = flow.priority(&entry.id);
    // The Workshop image, else the mod folder's thumb, else the initial.
    let pixels = thumbs::pick(
        entry.workshop_id.and_then(|id| workshop.get(&id)),
        entry.thumbnail.as_ref(),
    );
    let (has_thumb, thumb) = match pixels {
        Some(pixels) => (
            true,
            Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
                &setup_flow::argb_to_rgba(pixels),
                thumbs::SIZE,
                thumbs::SIZE,
            )),
        ),
        None => (false, Image::default()),
    };
    let (source, source_tone) = flow.source_label(entry);
    let detail = flow.row_detail(entry);
    ModItem {
        id: entry.id.as_str().into(),
        name: entry.name.as_str().into(),
        detail: detail.into(),
        priority: priority.map(|p| p.to_string()).unwrap_or_default().into(),
        in_order: priority.is_some(),
        missing: flow.setup.is_missing(&entry.id),
        has_thumb,
        thumb,
        initial: entry
            .name
            .chars()
            .next()
            .map(|c| c.to_uppercase().to_string())
            .unwrap_or_default()
            .into(),
        hue: hue(&entry.id),
        workshop_id: entry
            .workshop_id
            .map(|id| id.to_string())
            .unwrap_or_default()
            .into(),
        source: source.into(),
        source_tone,
    }
}

fn sync<T: Clone + 'static>(model: &VecModel<T>, rows: Vec<T>) {
    use slint::Model;
    let n = rows.len();
    for (i, row) in rows.into_iter().enumerate() {
        if i < model.row_count() {
            model.set_row_data(i, row);
        } else {
            model.push(row);
        }
    }
    while model.row_count() > n {
        model.remove(model.row_count() - 1);
    }
}

fn render(window: &AppWindow, b: &Bound) {
    let data = window.global::<SetupData>();
    let flow = &b.flow;
    let s = &flow.setup;
    data.set_step(flow.step() as i32);
    // Only push field text when it differs, so typing is never interrupted.
    if data.get_server_name().as_str() != s.server_name {
        data.set_server_name(s.server_name.as_str().into());
    }
    if data.get_server_port().as_str() != s.port {
        data.set_server_port(s.port.as_str().into());
    }
    data.set_notice(s.notice.as_str().into());
    let tone = if s.notice.starts_with("Exported") {
        1
    } else if s.notice.contains("cannot")
        || s.notice.contains("must")
        || s.notice.contains("Could not")
        || s.notice.contains("failed")
        || s.notice.contains("not valid")
        || s.notice.contains("not a Heimdall")
    {
        3
    } else {
        0
    };
    data.set_notice_tone(tone);
    data.set_has_universe(flow.draft.is_some());
    data.set_universe_title(flow.universe_title().into());
    data.set_universe_summary(flow.universe_summary().into());
    data.set_universe_source(flow.universe_source().into());
    sync(
        &b.issues,
        flow.universe_issues()
            .into_iter()
            .take(8)
            .map(SharedString::from)
            .collect(),
    );
    data.set_folder(
        s.folder
            .as_ref()
            .map(|f| f.display().to_string())
            .unwrap_or_else(|| "No folder chosen".into())
            .into(),
    );
    let entries = s.display_entries();
    sync(
        &b.mods,
        entries
            .iter()
            .map(|e| mod_item(flow, &b.steam_thumbs, e))
            .collect(),
    );
    data.set_selection(flow.selection as i32);
    let selected = entries.get(flow.selection);
    data.set_selection_in_order(selected.is_some_and(|e| flow.priority(&e.id).is_some()));
    data.set_selection_missing(selected.is_some_and(|e| s.is_missing(&e.id)));
    sync(
        &b.order,
        s.selected()
            .into_iter()
            .map(|e| mod_item(flow, &b.steam_thumbs, e))
            .collect(),
    );
    sync(
        &b.warnings,
        s.warnings
            .iter()
            .map(|w| SharedString::from(w.as_str()))
            .collect(),
    );
    data.set_exported(flow.exported_label().into());

    // Mods page
    if data.get_query().as_str() != flow.query {
        data.set_query(flow.query.as_str().into());
    }
    let (action, message) = match flow.query_action() {
        QueryAction::Filter => (0, String::new()),
        QueryAction::Add(id) => (
            1,
            format!("Workshop item {id} is not in your list. Add it at the lowest priority?"),
        ),
        QueryAction::Duplicate { id, priority, name } => (
            2,
            format!(
                "Workshop item {id} is already in the load order at priority {priority} ({name})."
            ),
        ),
        QueryAction::Invalid(reason) => (3, format!("Can't add this: {reason}.")),
    };
    data.set_query_action(action);
    data.set_query_message(message.into());
    let available: Vec<ModItem> = flow
        .available_filtered()
        .into_iter()
        .map(|e| mod_item(flow, &b.steam_thumbs, e))
        .collect();
    let order: Vec<ModItem> = flow
        .order_filtered()
        .into_iter()
        .map(|(_, e)| mod_item(flow, &b.steam_thumbs, e))
        .collect();
    data.set_available_count(available.len().to_string().into());
    data.set_order_count(s.order.len().to_string().into());
    sync(&b.available, available);
    sync(&b.load_order, order);
    data.set_can_drag(flow.query.trim().is_empty());
    data.set_selected_id(b.selected_id.clone().unwrap_or_default().into());
    data.set_selected_in_order(
        b.selected_id
            .as_deref()
            .is_some_and(|id| s.priority_of(id).is_some()),
    );
    data.set_looking_up(flow.looking_up);
    sync(&b.bulk_report, bulk_lines(flow));
}

fn bulk_lines(flow: &Flow) -> Vec<SharedString> {
    let Some(report) = &flow.bulk else {
        return Vec::new();
    };
    let mut lines = vec![SharedString::from(format!(
        "Added {} · already in the load order {} · not usable {}",
        report.added.len(),
        report.duplicates.len(),
        report.rejected.len()
    ))];
    lines.extend(
        report
            .duplicates
            .iter()
            .map(|d| SharedString::from(d.as_str())),
    );
    lines.extend(
        report
            .rejected
            .iter()
            .map(|r| SharedString::from(format!("Line {}: \"{}\" — {}", r.line, r.text, r.reason))),
    );
    lines
}

fn with(window: &AppWindow, f: impl FnOnce(&mut Bound, &AppWindow)) {
    BOUND.with(|cell| {
        // A modal file dialog runs a nested message loop; ignore re-entrant
        // callbacks instead of panicking on the borrow.
        let Ok(mut cell) = cell.try_borrow_mut() else {
            return;
        };
        if let Some(b) = cell.as_mut() {
            ARRIVED.with(|a| {
                let mut a = a.borrow_mut();
                b.steam_thumbs.extend(a.0.drain(..));
                if std::mem::take(&mut a.1) {
                    b.thumbs.busy = false;
                }
            });
            f(b, window);
            render(window, b);
            fetch_thumbs(window, b);
        }
    });
}

/// Starts the thumbnail worker for Workshop IDs it has not been asked for
/// yet (one worker at a time; IDs added meanwhile go in the next round).
/// Cached images show without the network; a missing or failed image just
/// leaves the tile as it was.
fn fetch_thumbs(window: &AppWindow, b: &mut Bound) {
    if b.thumbs.busy {
        return;
    }
    let ids: Vec<u64> = b
        .flow
        .lookup_ids()
        .into_iter()
        .filter(|id| !b.thumbs.asked.contains(id))
        .collect();
    if ids.is_empty() {
        return;
    }
    b.thumbs.asked.extend(&ids);
    b.thumbs.busy = true;
    let weak = window.as_weak();
    let cache_dir = b.cache_dir.clone();
    let post = move |images: Vec<(u64, Vec<u32>)>, done: bool| {
        let weak = weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            ARRIVED.with(|a| {
                let mut a = a.borrow_mut();
                a.0.extend(images);
                a.1 |= done;
            });
            if let Some(window) = weak.upgrade() {
                with(&window, |_, _| {});
            }
        });
    };
    let spawned = std::thread::Builder::new()
        .name("heimdall-thumbs".into())
        .spawn(move || {
            let from = thumbs::Sources {
                details: &|ids| steam::lookup(ids, &cache_dir),
                get: &steam::get_image,
                decode: &|path| crate::terrain::thumbnail(path, thumbs::SIZE),
            };
            thumbs::refresh(&ids, &cache_dir, &from, &mut |id, pixels| {
                post(vec![(id, pixels)], false)
            });
            post(Vec::new(), true);
        });
    if spawned.is_err() {
        b.thumbs.busy = false;
    }
}

fn save_view(b: &mut Bound, view: ModsView) {
    let Some(path) = &b.settings else {
        return;
    };
    if let Err(error) = prefs::save(path, &Prefs { mods_view: view }) {
        b.flow.setup.notice = format!("Could not save the view setting: {error}");
    }
}

thread_local! {
    /// Last folder used by any file dialog, so the next one opens there.
    static LAST_DIR: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

/// Shows a file dialog modal to the window. Usable while other state is
/// borrowed (it touches only `LAST_DIR`).
pub fn choose(window: &AppWindow, kind: Kind<'_>, title: &str) -> Result<Option<PathBuf>, String> {
    let start = LAST_DIR.with(|d| d.borrow().clone());
    let result = dialogs::show(hwnd(window), kind, title, start.as_deref())?;
    if let Some(path) = &result {
        let dir = if path.is_dir() {
            Some(path.clone())
        } else {
            path.parent().map(Path::to_path_buf)
        };
        LAST_DIR.with(|d| *d.borrow_mut() = dir);
    }
    Ok(result)
}

fn pick(window: &AppWindow, b: &mut Bound, kind: Kind<'_>, title: &str) -> Option<PathBuf> {
    if LAST_DIR.with(|d| d.borrow().is_none())
        && let Some(dir) = b.flow.export_folder()
    {
        LAST_DIR.with(|d| *d.borrow_mut() = Some(dir));
    }
    match choose(window, kind, title) {
        Ok(path) => path,
        Err(error) => {
            b.flow.setup.notice = error;
            None
        }
    }
}

/// Runs `f` on the shared setup flow (and its universe draft), then
/// re-renders the Setup page. `None` if the state is busy (modal dialog).
pub fn with_flow<R>(window: &AppWindow, f: impl FnOnce(&mut Flow) -> R) -> Option<R> {
    let mut out = None;
    with(window, |b, _| out = Some(f(&mut b.flow)));
    out
}

fn read_fields(window: &AppWindow, b: &mut Bound) {
    let data = window.global::<SetupData>();
    b.flow.set_server_fields(
        data.get_server_name().as_str(),
        data.get_server_port().as_str(),
    );
}

fn export(window: &AppWindow, b: &mut Bound) {
    read_fields(window, b);
    if b.flow.export_value().is_err() {
        return;
    }
    let name = b.flow.default_export_name();
    match pick(window, b, Kind::SaveJson(&name), "Export setup plan") {
        Some(path) => {
            let _ = b.flow.export_to(&path);
        }
        None if b.flow.setup.notice.starts_with("The Windows file dialog") => {}
        None => b.flow.setup.notice = "Export cancelled. No file was written.".into(),
    }
}

pub fn open_plan_path(window: &AppWindow, path: &Path) {
    with(window, |b, _| match Flow::reopen(path) {
        Ok(flow) => {
            b.flow = flow;
        }
        Err(error) => b.flow.setup.notice = error,
    });
}

pub fn install(
    window: &AppWindow,
    setup_plan: Option<PathBuf>,
    mod_folder: Option<PathBuf>,
    cache_dir: PathBuf,
    settings: Option<PathBuf>,
) {
    let view = settings
        .as_deref()
        .map(prefs::load)
        .unwrap_or_default()
        .mods_view;
    window.global::<SetupData>().set_mods_view(view.index());
    let mut flow = Flow::default();
    if let Some(folder) = &mod_folder {
        flow.choose_folder(folder);
    }
    BOUND.with(|cell| {
        let b = Bound {
            flow,
            mods: Rc::new(VecModel::default()),
            order: Rc::new(VecModel::default()),
            warnings: Rc::new(VecModel::default()),
            issues: Rc::new(VecModel::default()),
            available: Rc::new(VecModel::default()),
            load_order: Rc::new(VecModel::default()),
            bulk_report: Rc::new(VecModel::default()),
            selected_id: None,
            cache_dir,
            undo_timer: Rc::new(slint::Timer::default()),
            steam_thumbs: HashMap::new(),
            thumbs: Thumbs::default(),
            settings,
        };
        let data = window.global::<SetupData>();
        data.set_mods(ModelRc::from(b.mods.clone()));
        data.set_order(ModelRc::from(b.order.clone()));
        data.set_warnings(ModelRc::from(b.warnings.clone()));
        data.set_universe_issues(ModelRc::from(b.issues.clone()));
        data.set_available(ModelRc::from(b.available.clone()));
        data.set_load_order(ModelRc::from(b.load_order.clone()));
        data.set_bulk_report(ModelRc::from(b.bulk_report.clone()));
        render(window, &b);
        *cell.borrow_mut() = Some(b);
    });
    if let Some(path) = setup_plan {
        open_plan_path(window, &path);
    }

    let data = window.global::<SetupData>();
    macro_rules! on {
        ($setter:ident, |$b:ident, $w:ident $(, $arg:ident : $ty:ty)*| $body:expr) => {{
            let weak = window.as_weak();
            data.$setter(move |$($arg: $ty),*| {
                if let Some(window) = weak.upgrade() {
                    with(&window, |$b, $w| $body);
                }
            });
        }};
    }
    on!(on_server_edited, |b, w| read_fields(w, b));
    on!(on_next, |b, w| {
        read_fields(w, b);
        if b.flow.next() == Advance::Export {
            export(w, b);
        }
    });
    on!(on_back, |b, w| {
        read_fields(w, b);
        b.flow.back()
    });
    on!(on_go_to, |b, w, step: i32| {
        read_fields(w, b);
        b.flow.go_to(step.max(0) as usize);
    });
    on!(on_use_starter, |b, _w| b.flow.use_starter_universe());
    on!(on_open_universe, |b, w| {
        if let Some(path) = pick(w, b, Kind::OpenJson, "Open universe plan") {
            b.flow.open_universe(&path);
        }
    });
    {
        // Not wrapped in `with`: the editor borrows the flow itself.
        let weak = window.as_weak();
        data.on_edit_universe(move || {
            if let Some(window) = weak.upgrade() {
                crate::slint_editor::open_from_setup(&window);
            }
        });
    }
    on!(on_choose_folder, |b, w| {
        if let Some(path) = pick(
            w,
            b,
            Kind::Folder,
            "Choose the folder that contains your mods",
        ) {
            b.flow.choose_folder(&path);
        }
    });
    on!(on_rescan, |b, _w| b.flow.rescan());
    on!(on_select_mod, |b, _w, index: i32| b.flow.selection =
        index.max(0) as usize);
    on!(on_add_mod, |b, _w| b.flow.add_selected());
    on!(on_move_mod, |b, _w, delta: i32| b
        .flow
        .move_selected(delta as isize));
    on!(on_remove_mod, |b, _w| b.flow.remove_selected());
    on!(on_open_plan, |b, w| {
        if let Some(path) = pick(w, b, Kind::OpenJson, "Open setup plan") {
            match Flow::reopen(&path) {
                Ok(flow) => b.flow = flow,
                Err(error) => b.flow.setup.notice = error,
            }
        } else if !b.flow.setup.notice.starts_with("The Windows file dialog") {
            b.flow.setup.notice =
                "Open setup plan cancelled. The current plan was not changed.".into();
        }
    });
    on!(on_export_plan, |b, w| export(w, b));

    // ---- Mods page ----
    on!(on_mods_view_changed, |b, w| {
        let view = ModsView::from_index(w.global::<SetupData>().get_mods_view());
        save_view(b, view);
    });
    // Thumbnails for the mods the folder or plan already has.
    with(window, |_, _| {});
    on!(on_query_edited, |b, w| {
        b.flow.query = w.global::<SetupData>().get_query().to_string();
    });
    on!(on_add_from_query, |b, w| {
        b.flow.query = w.global::<SetupData>().get_query().to_string();
        b.flow.add_from_query();
        if let Some(last) = b.flow.setup.order.last() {
            b.selected_id = Some(last.clone());
        }
    });
    on!(on_select_id, |b, _w, id: SharedString| b.selected_id =
        Some(id.to_string()));
    on!(on_add_id, |b, _w, id: SharedString| {
        b.flow.add_id(id.as_str());
        b.selected_id = Some(id.to_string());
    });
    on!(on_move_id, |b, _w, id: SharedString, delta: i32| {
        b.flow.move_id(id.as_str(), delta as isize);
        b.selected_id = Some(id.to_string());
    });
    on!(on_drop, |b, _w, from: i32, to: i32| {
        if from >= 0 && to >= 0 {
            let moved = b.flow.setup.order.get(from as usize).cloned();
            b.flow.drop_at(from as usize, to as usize);
            b.selected_id = moved;
        }
    });
    on!(on_remove_id, |b, w, id: SharedString| {
        b.flow.remove_with_undo(id.as_str());
        if let Some(removed) = &b.flow.removed {
            w.global::<SetupData>()
                .set_undo_text(format!("Removed {}.", removed.entry.name).into());
            let weak = w.as_weak();
            b.undo_timer.start(
                slint::TimerMode::SingleShot,
                std::time::Duration::from_secs(8),
                move || {
                    if let Some(w) = weak.upgrade() {
                        w.global::<SetupData>().set_undo_text("".into());
                    }
                },
            );
        }
    });
    on!(on_undo, |b, w| {
        b.flow.undo_remove();
        b.undo_timer.stop();
        w.global::<SetupData>().set_undo_text("".into());
    });
    on!(on_copy_id, |b, w, id: SharedString| {
        b.flow.setup.notice = match clipboard::set_text(hwnd(w), id.as_str()) {
            Ok(()) => format!("Copied Workshop ID {id}."),
            Err(error) => error,
        };
    });
    on!(on_copy_ids, |b, w| {
        let (text, without) = b.flow.setup.export_ids();
        let count = text.lines().count();
        b.flow.setup.notice = if count == 0 {
            "No mod in the load order has a Workshop ID to copy.".into()
        } else {
            match clipboard::set_text(hwnd(w), &text) {
                Ok(()) if without.is_empty() => {
                    format!("Copied {count} Workshop IDs, highest priority first.")
                }
                Ok(()) => format!(
                    "Copied {count} Workshop IDs. Not included (no Workshop ID): {}.",
                    without.join(", ")
                ),
                Err(error) => error,
            }
        };
    });
    on!(on_bulk_apply, |b, w| {
        let data = w.global::<SetupData>();
        let report = b.flow.bulk_add(data.get_bulk_text().as_str());
        // Keep only the unusable lines in the box so they can be fixed.
        let left: Vec<String> = report.rejected.iter().map(|r| r.text.clone()).collect();
        data.set_bulk_text(left.join("\n").into());
    });
    on!(on_lookup, |b, w| {
        let ids = b.flow.lookup_ids();
        if ids.is_empty() {
            b.flow.setup.notice = "No Workshop IDs to look up yet.".into();
            return;
        }
        b.flow.looking_up = true;
        b.flow.setup.notice = format!(
            "Looking up {} Workshop item(s) on Steam. Only the IDs are sent.",
            ids.len()
        );
        let weak = w.as_weak();
        let cache_dir = b.cache_dir.clone();
        let spawned = std::thread::Builder::new()
            .name("heimdall-steam".into())
            .spawn(move || {
                let results = steam::lookup(&ids, &cache_dir);
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(window) = weak.upgrade() {
                        with(&window, |b, _| b.flow.apply_lookups(results));
                    }
                });
            });
        if spawned.is_err() {
            b.flow.looking_up = false;
            b.flow.setup.notice = "Could not start the Steam lookup.".into();
        }
    });
}
