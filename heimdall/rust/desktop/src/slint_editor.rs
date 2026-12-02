//! Binds the `EditorData` Slint global to `app::editor` (port step 4).
//!
//! The editor works on the same `Draft` as Server setup (`Flow::draft`), so
//! "Edit in Universe editor" and "Back to setup" never copy or lose changes.

use crate::app::dialogs::Kind;
use crate::app::editor::{self, AddKind, Form, Sel};
use crate::universe::Draft;
use crate::{AppWindow, EdRow, EdShape, EditorData};
use slint::{
    ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel,
};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;

#[derive(Clone, Copy, PartialEq)]
enum Pending {
    Remove,
    New,
    Open,
    Import,
}

struct State {
    sel: Option<Sel>,
    /// Form as last loaded from the draft, to detect edits and for Revert.
    loaded: Form,
    pending: Option<Pending>,
    notice: String,
    tone: i32,
    from_setup: bool,
    content: Vec<PathBuf>,
    previews: HashMap<(String, i64), Option<Image>>,
    rows: Rc<VecModel<EdRow>>,
    shapes: Rc<VecModel<EdShape>>,
    fields: Rc<VecModel<SharedString>>,
    kinds: Rc<VecModel<SharedString>>,
    parents: Rc<VecModel<SharedString>>,
    bodies: Rc<VecModel<SharedString>>,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

const NO_PARENT: &str = "None (root)";

fn key(sel: &Sel) -> String {
    match sel {
        Sel::Body(id) => format!("b:{id}"),
        Sel::Sector(id) => format!("s:{id}"),
        Sel::General => "g".into(),
    }
}

fn parse_key(key: &str) -> Option<Sel> {
    match key.split_once(':') {
        Some(("b", id)) => Some(Sel::Body(id.into())),
        Some(("s", id)) => Some(Sel::Sector(id.into())),
        _ if key == "g" => Some(Sel::General),
        _ => None,
    }
}

fn field_name(f: editor::FieldId) -> &'static str {
    use editor::FieldId::*;
    match f {
        Name => "name",
        Kind => "kind",
        Definition => "definition",
        Seed => "seed",
        X => "x",
        Y => "y",
        Z => "z",
        Radius => "radius",
        Owner => "owner",
        Parent => "parent",
        Role => "role",
        SizeX => "size-x",
        SizeY => "size-y",
        SizeZ => "size-z",
        Texture => "texture",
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

fn read_form(data: &EditorData<'_>) -> Form {
    let parent = data.get_f_parent().to_string();
    Form {
        name: data.get_f_name().into(),
        kind: data.get_f_kind().into(),
        definition: data.get_f_definition().into(),
        seed: data.get_f_seed().into(),
        x: data.get_f_x().into(),
        y: data.get_f_y().into(),
        z: data.get_f_z().into(),
        radius: data.get_f_radius().into(),
        owner: data.get_f_owner().into(),
        parent: if parent == NO_PARENT {
            String::new()
        } else {
            parent
        },
        role: data.get_f_role().into(),
        size_x: data.get_f_size_x().into(),
        size_y: data.get_f_size_y().into(),
        size_z: data.get_f_size_z().into(),
        texture: data.get_f_texture().into(),
    }
}

fn write_form(data: &EditorData<'_>, form: &Form) {
    data.set_f_name(form.name.as_str().into());
    data.set_f_kind(form.kind.as_str().into());
    data.set_f_definition(form.definition.as_str().into());
    data.set_f_seed(form.seed.as_str().into());
    data.set_f_x(form.x.as_str().into());
    data.set_f_y(form.y.as_str().into());
    data.set_f_z(form.z.as_str().into());
    data.set_f_radius(form.radius.as_str().into());
    data.set_f_owner(form.owner.as_str().into());
    data.set_f_parent(
        if form.parent.is_empty() {
            NO_PARENT
        } else {
            form.parent.as_str()
        }
        .into(),
    );
    data.set_f_role(form.role.as_str().into());
    data.set_f_size_x(form.size_x.as_str().into());
    data.set_f_size_y(form.size_y.as_str().into());
    data.set_f_size_z(form.size_z.as_str().into());
    data.set_f_texture(form.texture.as_str().into());
}

fn preview(st: &mut State, definition: &str, seed: i64) -> Option<Image> {
    if st.content.is_empty() || definition.is_empty() {
        return None;
    }
    st.previews
        .entry((definition.to_owned(), seed))
        .or_insert_with(|| {
            let side = crate::terrain::SIDE as u32;
            st.content
                .iter()
                .find_map(|root| crate::terrain::preview(root, definition, seed))
                .map(|px| {
                    Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
                        &crate::app::setup_flow::argb_to_rgba(&px),
                        side,
                        side,
                    ))
                })
        })
        .clone()
}

/// Refreshes everything the page shows from the draft (not the form, unless
/// `reload_form`, so typing is never overwritten).
fn render(window: &AppWindow, st: &mut State, draft: Option<&Draft>, reload_form: bool) {
    let data = window.global::<EditorData>();
    data.set_has_draft(draft.is_some());
    data.set_from_setup(st.from_setup);
    data.set_notice(st.notice.as_str().into());
    data.set_notice_tone(st.tone);
    let Some(draft) = draft else {
        data.set_title("".into());
        data.set_status("No universe open".into());
        data.set_dirty(false);
        data.set_supported(false);
        sync(&st.rows, Vec::new());
        sync(&st.shapes, Vec::new());
        data.set_selected_key("".into());
        data.set_confirm_text("".into());
        return;
    };
    data.set_supported(draft.validation().supported);
    data.set_title(
        format!(
            "{} · {}",
            draft.value()["world"]["name"]
                .as_str()
                .unwrap_or("Unnamed world"),
            draft
                .source()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "not saved to a file yet".into())
        )
        .into(),
    );
    data.set_status(editor::status(draft).into());
    data.set_dirty(draft.dirty());
    // Keep the selection only if it still exists.
    if let Some(sel) = &st.sel
        && editor::selected_value(draft, sel).is_none()
    {
        st.sel = None;
    }
    let rows: Vec<EdRow> = editor::rows(draft)
        .into_iter()
        .map(|r| EdRow {
            key: key(&r.sel).into(),
            name: r.name.into(),
            meta: r.meta.into(),
            kind: r.kind.into(),
            depth: r.depth as i32,
        })
        .collect();
    sync(&st.rows, rows);
    let mut shapes = Vec::new();
    for s in editor::shapes(draft) {
        let (has_preview, image) = match (&s.sel, s.body) {
            (Sel::Body(_), true) => {
                let v = editor::selected_value(draft, &s.sel);
                let def = v
                    .and_then(|v| v["definition"].as_str())
                    .unwrap_or("")
                    .to_owned();
                let seed = v.and_then(|v| v["seed"].as_i64()).unwrap_or(0);
                match preview(st, &def, seed) {
                    Some(img) => (true, img),
                    None => (false, Image::default()),
                }
            }
            _ => (false, Image::default()),
        };
        shapes.push(EdShape {
            key: key(&s.sel).into(),
            name: s.name.into(),
            body: s.body,
            boxed: s.boxed,
            x: s.x as f32,
            z: s.z as f32,
            rx: s.rx as f32,
            rz: s.rz as f32,
            has_preview,
            preview: image,
        });
    }
    sync(&st.shapes, shapes);
    data.set_selected_key(st.sel.as_ref().map(key).unwrap_or_default().into());
    match &st.sel {
        Some(sel) => {
            data.set_selected_kind(
                match sel {
                    Sel::Body(_) => "body",
                    Sel::Sector(_) => "sector",
                    Sel::General => "general",
                }
                .into(),
            );
            data.set_selected_label(
                editor::selected_value(draft, sel)
                    .and_then(|v| v["name"].as_str())
                    .unwrap_or("Selected")
                    .into(),
            );
            if reload_form {
                st.loaded = editor::form_for(draft, sel);
                write_form(&data, &st.loaded);
            }
            let form = read_form(&data);
            data.set_form_dirty(form != st.loaded);
            sync(
                &st.fields,
                editor::fields_for(draft, sel, &form)
                    .into_iter()
                    .map(|f| SharedString::from(field_name(f)))
                    .collect(),
            );
            sync(
                &st.kinds,
                match sel {
                    Sel::Body(_) => vec!["planet".into(), "moon".into()],
                    Sel::Sector(_) => vec!["sphere".into(), "box".into()],
                    Sel::General => Vec::new(),
                },
            );
            let mut parents = vec![SharedString::from(NO_PARENT)];
            parents.extend(
                editor::parent_options(draft, sel)
                    .into_iter()
                    .map(SharedString::from),
            );
            sync(&st.parents, parents);
        }
        None => {
            data.set_selected_kind("".into());
            data.set_selected_label("".into());
            data.set_form_dirty(false);
            sync(&st.fields, Vec::new());
        }
    }
    // Measure
    let ids = editor::body_ids(draft);
    let a = data.get_measure_a().to_string();
    let b = data.get_measure_b().to_string();
    let a = if ids.contains(&a) {
        a
    } else {
        ids.first().cloned().unwrap_or_default()
    };
    let b = if ids.contains(&b) && b != a {
        b
    } else {
        ids.iter().find(|i| **i != a).cloned().unwrap_or_default()
    };
    data.set_measure_a(a.as_str().into());
    data.set_measure_b(b.as_str().into());
    sync(
        &st.bodies,
        ids.into_iter().map(SharedString::from).collect(),
    );
    data.set_measure_text(
        match editor::measure(draft, &a, &b) {
            Some((d, gap)) if gap >= 0.0 => format!(
                "Centre distance {} km · surface gap {} km",
                editor::number_text((d * 10.0).round() / 10.0),
                editor::number_text((gap * 10.0).round() / 10.0)
            ),
            Some((d, gap)) => format!(
                "Centre distance {} km · the bodies overlap by {} km",
                editor::number_text((d * 10.0).round() / 10.0),
                editor::number_text((-gap * 10.0).round() / 10.0)
            ),
            None => String::new(),
        }
        .into(),
    );
    // Confirmation text
    data.set_confirm_text(
        match st.pending {
            Some(Pending::Remove) => st
                .sel
                .as_ref()
                .map(|s| editor::removal_preview(draft, s).question())
                .unwrap_or_default(),
            Some(Pending::New) => {
                "This universe has unsaved changes. Start a new one and discard them?".into()
            }
            Some(Pending::Open) => {
                "This universe has unsaved changes. Open another plan and discard them?".into()
            }
            Some(Pending::Import) => {
                "This universe has unsaved changes. Import a world and discard them?".into()
            }
            None => String::new(),
        }
        .into(),
    );
    data.set_confirm_label(
        match st.pending {
            Some(Pending::Remove) => "Remove",
            Some(_) => "Discard changes",
            None => "",
        }
        .into(),
    );
}

fn fit(window: &AppWindow, draft: Option<&Draft>) {
    let data = window.global::<EditorData>();
    let (cx, cz, half) = draft
        .map(|d| editor::fit(&editor::shapes(d)))
        .unwrap_or((0.0, 0.0, 100.0));
    data.set_center_x(cx as f32);
    data.set_center_z(cz as f32);
    data.set_half(half as f32);
    data.set_zoom(1.0);
    data.set_pan_x(0.0);
    data.set_pan_y(0.0);
}

/// Runs `f` with the editor state and the shared draft, then re-renders.
fn with(window: &AppWindow, reload_form: bool, f: impl FnOnce(&mut State, &mut Option<Draft>)) {
    STATE.with(|cell| {
        let Ok(mut cell) = cell.try_borrow_mut() else {
            return;
        };
        let Some(st) = cell.as_mut() else { return };
        crate::slint_setup::with_flow(window, |flow| {
            f(st, &mut flow.draft);
            render(window, st, flow.draft.as_ref(), reload_form);
        });
    });
}

/// L6: runs `f` on the shared draft (read or edit), then re-renders the
/// editor. Used by the cluster panel (`slint_migrate`).
pub fn with_draft<T>(window: &AppWindow, f: impl FnOnce(&mut Option<Draft>) -> T) -> Option<T> {
    let mut out = None;
    with(window, false, |_, draft| out = Some(f(draft)));
    out
}

fn say(st: &mut State, tone: i32, text: impl Into<String>) {
    st.notice = text.into();
    st.tone = tone;
}

/// Opens the editor from Server setup ("Edit in Universe editor").
pub fn open_from_setup(window: &AppWindow) {
    with(window, true, |st, draft| {
        st.from_setup = true;
        say(
            st,
            0,
            "Editing the setup's universe. Changes go straight back to Server setup.",
        );
        if st.sel.is_none() {
            st.sel = draft
                .as_ref()
                .and_then(|d| editor::rows(d).first().map(|r| r.sel.clone()));
        }
        fit(window, draft.as_ref());
    });
    window.set_nav(4);
}

/// L6 world import: asks for a save folder, reads it with `heimdall-migrate`
/// (read-only) and replaces the draft with the proposed, unsaved plan.
fn import_world(st: &mut State, draft: &mut Option<Draft>, window: &AppWindow) {
    let path = match crate::slint_setup::choose(
        window,
        Kind::Folder,
        "Choose a copied Space Engineers world folder (with Sandbox.sbc)",
    ) {
        Ok(Some(path)) => path,
        Ok(None) => {
            say(
                st,
                0,
                "Import cancelled. The current universe is unchanged.",
            );
            return;
        }
        Err(e) => {
            say(st, 3, e);
            return;
        }
    };
    // L6-07: a world with no planets is split between these servers.
    let servers = crate::slint_migrate::server_names();
    let imported = match heimdall_migrate::import_for_editor_with(&path, &servers) {
        Ok(imported) => imported,
        Err(error) => {
            say(st, 3, error.message);
            return;
        }
    };
    match Draft::open_text(&imported.plan_json, None) {
        Ok((mut opened, _)) => {
            opened.set_dirty(true);
            *draft = Some(opened);
            st.sel = None;
            let mut text = imported.summary;
            for note in &imported.notes {
                text.push(' ');
                text.push_str(note);
            }
            say(st, if imported.notes.is_empty() { 1 } else { 2 }, text);
            fit(window, draft.as_ref());
            crate::slint_migrate::imported(window, &path);
        }
        Err(error) => say(st, 3, error.message),
    }
}

fn open_path(st: &mut State, draft: &mut Option<Draft>, path: &std::path::Path) {
    match Draft::open_path(path) {
        Ok((opened, unsupported)) => {
            *draft = Some(opened);
            st.sel = None;
            match unsupported {
                Some(note) => say(st, 2, note),
                None => say(st, 1, format!("Opened {}.", path.display())),
            }
        }
        Err(error) => say(st, 3, error.message),
    }
}

pub fn install(window: &AppWindow, content: Vec<PathBuf>, planet: Image, plan: Option<PathBuf>) {
    let st = State {
        sel: None,
        loaded: Form::default(),
        pending: None,
        notice: String::new(),
        tone: 0,
        from_setup: false,
        content,
        previews: HashMap::new(),
        rows: Rc::new(VecModel::default()),
        shapes: Rc::new(VecModel::default()),
        fields: Rc::new(VecModel::default()),
        kinds: Rc::new(VecModel::default()),
        parents: Rc::new(VecModel::default()),
        bodies: Rc::new(VecModel::default()),
    };
    let data = window.global::<EditorData>();
    data.set_rows(ModelRc::from(st.rows.clone()));
    data.set_shapes(ModelRc::from(st.shapes.clone()));
    data.set_fields(ModelRc::from(st.fields.clone()));
    data.set_kind_options(ModelRc::from(st.kinds.clone()));
    data.set_parent_options(ModelRc::from(st.parents.clone()));
    data.set_body_ids(ModelRc::from(st.bodies.clone()));
    data.set_planet_art(planet);
    STATE.with(|cell| *cell.borrow_mut() = Some(st));
    if let Some(path) = plan {
        with(window, true, |st, draft| open_path(st, draft, &path));
    } else {
        with(window, true, |_, _| {});
    }
    crate::slint_setup::with_flow(window, |flow| fit(window, flow.draft.as_ref()));

    macro_rules! on {
        ($setter:ident, $reload:expr, |$st:ident, $draft:ident, $w:ident $(, $arg:ident : $ty:ty)*| $body:block) => {{
            let weak = window.as_weak();
            data.$setter(move |$($arg: $ty),*| {
                if let Some($w) = weak.upgrade() {
                    let w2 = $w.clone_strong();
                    with(&w2, $reload, |$st, $draft| $body);
                }
            });
        }};
    }

    on!(on_select, true, |st, _draft, _w, k: SharedString| {
        st.sel = parse_key(k.as_str());
        st.pending = None;
    });
    on!(on_form_edited, false, |_st, _draft, _w| {});
    on!(on_add, true, |st, draft, _w, which: i32| {
        let Some(d) = draft.as_mut() else {
            say(st, 3, "Open or start a universe before adding objects.");
            return;
        };
        let kind = match which {
            0 => AddKind::Planet,
            1 => AddKind::Moon,
            2 => AddKind::Sector,
            _ => AddKind::General,
        };
        match editor::add(d, kind) {
            Ok(sel) => {
                let errors = d.validation().errors.len();
                st.sel = Some(sel);
                if errors == 0 {
                    say(
                        st,
                        1,
                        "Added and selected. Edit its properties, then Apply.",
                    );
                } else {
                    say(
                        st,
                        2,
                        format!("Added, but the draft now has {errors} validation issue(s)."),
                    );
                }
            }
            Err(e) => say(st, 3, e),
        }
    });
    on!(on_apply, false, |st, draft, w| {
        let (Some(d), Some(sel)) = (draft.as_mut(), st.sel.clone()) else {
            return;
        };
        let form = read_form(&w.global::<EditorData>());
        match editor::apply(d, &sel, &form) {
            Ok(changes) if changes.is_empty() => say(
                st,
                0,
                "Nothing changed; the draft already matches the form.",
            ),
            Ok(changes) => {
                let errors = d.validation().errors.clone();
                if errors.is_empty() {
                    say(st, 1, format!("Applied: {}. Unsaved.", changes.join(", ")));
                } else {
                    say(
                        st,
                        2,
                        format!(
                            "Applied: {}. {} validation issue(s). First: {}",
                            changes.join(", "),
                            errors.len(),
                            errors[0]
                        ),
                    );
                }
                st.loaded = editor::form_for(d, &sel);
                write_form(&w.global::<EditorData>(), &st.loaded);
            }
            Err(e) => say(st, 3, format!("Not applied: {e}")),
        }
    });
    on!(on_revert, true, |st, _draft, _w| {
        say(st, 0, "Reverted the form to the draft's values.");
    });
    on!(on_remove_ask, false, |st, draft, _w| {
        if draft.is_some() && st.sel.is_some() {
            st.pending = Some(Pending::Remove);
        }
    });
    on!(on_remove_cancel, false, |st, _draft, _w| {
        st.pending = None;
    });
    on!(on_remove_confirm, true, |st, draft, w| {
        let pending = st.pending.take();
        match pending {
            Some(Pending::Remove) => {
                if let (Some(d), Some(sel)) = (draft.as_mut(), st.sel.take()) {
                    let label = editor::label(&sel);
                    editor::remove(d, &sel);
                    say(st, 1, format!("Removed {label}. Unsaved."));
                }
            }
            Some(Pending::New) => {
                *draft = Some(Draft::starter());
                st.sel = None;
                say(st, 1, "New starter universe. Save it to keep it.");
                fit(&w, draft.as_ref());
            }
            Some(Pending::Open) => {
                if let Ok(Some(path)) =
                    crate::slint_setup::choose(&w, Kind::OpenJson, "Open universe plan")
                {
                    open_path(st, draft, &path);
                    fit(&w, draft.as_ref());
                }
            }
            Some(Pending::Import) => import_world(st, draft, &w),
            None => {}
        }
    });
    on!(on_new_draft, true, |st, draft, w| {
        if draft.as_ref().is_some_and(Draft::dirty) {
            st.pending = Some(Pending::New);
        } else {
            *draft = Some(Draft::starter());
            st.sel = None;
            say(st, 1, "New starter universe. Save it to keep it.");
            fit(&w, draft.as_ref());
        }
    });
    on!(on_import_world, true, |st, draft, w| {
        if draft.as_ref().is_some_and(Draft::dirty) {
            st.pending = Some(Pending::Import);
            return;
        }
        import_world(st, draft, &w);
    });
    on!(on_open_draft, true, |st, draft, w| {
        if draft.as_ref().is_some_and(Draft::dirty) {
            st.pending = Some(Pending::Open);
            return;
        }
        match crate::slint_setup::choose(&w, Kind::OpenJson, "Open universe plan") {
            Ok(Some(path)) => {
                open_path(st, draft, &path);
                fit(&w, draft.as_ref());
            }
            Ok(None) => say(st, 0, "Open cancelled. The current universe is unchanged."),
            Err(e) => say(st, 3, e),
        }
    });
    let save = |st: &mut State, draft: &mut Option<Draft>, w: &AppWindow, save_as: bool| {
        let Some(d) = draft.as_mut() else { return };
        let target = if save_as {
            None
        } else {
            d.source().map(PathBuf::from)
        };
        let path = match target {
            Some(path) => Some(path),
            None => match crate::slint_setup::choose(
                w,
                Kind::SaveJson("universe-plan.json"),
                "Save universe plan",
            ) {
                Ok(p) => p,
                Err(e) => {
                    say(st, 3, e);
                    return;
                }
            },
        };
        match path {
            Some(path) => match d.save_to(&path) {
                Ok(()) => say(st, 1, format!("Saved {}.", path.display())),
                Err(e) => say(st, 3, e),
            },
            None => say(st, 0, "Save cancelled. Nothing was written."),
        }
    };
    on!(on_save, false, |st, draft, w| {
        save(st, draft, &w, false);
    });
    on!(on_save_as, false, |st, draft, w| {
        save(st, draft, &w, true);
    });
    on!(on_back_to_setup, false, |st, _draft, w| {
        st.from_setup = false;
        w.set_nav(3);
    });
    on!(on_measure_changed, false, |_st, _draft, _w| {});
    on!(on_fit, false, |_st, draft, w| {
        fit(&w, draft.as_ref());
    });
}
