//! Universe editor operations on a `universe::Draft` (port step 4).
//!
//! Toolkit-free. The rules (what can be added, how removal reparents child
//! sectors, field validation and the "what changed" summary) mirror the GDI
//! editor in `windows.rs` so a plan edited in either app is the same file.
//! All edits go through `Draft::edit`, which re-validates with
//! `heimdall-sector` and keeps unknown JSON fields untouched.

use crate::universe::Draft;
use serde_json::{Value, json};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Sel {
    Body(String),
    Sector(String),
    General,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddKind {
    Planet,
    Moon,
    Sector,
    General,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub sel: Sel,
    pub name: String,
    pub meta: String,
    pub kind: String,
    pub depth: usize,
}

/// Which inputs the properties form shows for a selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldId {
    Name,
    Kind,
    Definition,
    Seed,
    X,
    Y,
    Z,
    Radius,
    Owner,
    Parent,
    Role,
    SizeX,
    SizeY,
    SizeZ,
    Texture,
}

/// The properties form as text, exactly as the user typed it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Form {
    pub name: String,
    pub kind: String,
    pub definition: String,
    pub seed: String,
    pub x: String,
    pub y: String,
    pub z: String,
    pub radius: String,
    pub owner: String,
    /// Empty means "no parent" (root).
    pub parent: String,
    pub role: String,
    pub size_x: String,
    pub size_y: String,
    pub size_z: String,
    pub texture: String,
}

/// One shape for the editor map (X/Z plane, km).
#[derive(Clone, Debug, PartialEq)]
pub struct Shape {
    pub sel: Sel,
    pub name: String,
    pub body: bool,
    pub boxed: bool,
    pub x: f64,
    pub z: f64,
    /// Radius for bodies and sphere sectors; half size for boxes.
    pub rx: f64,
    pub rz: f64,
}

pub struct RemovalPreview {
    pub label: String,
    pub children: Vec<String>,
    pub new_parent: Option<String>,
}

pub fn number_text(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 1e15 {
        format!("{value:.0}")
    } else {
        let text = format!("{value:.3}");
        text.trim_end_matches('0').trim_end_matches('.').to_owned()
    }
}

fn s<'a>(value: &'a Value, fallback: &'a str) -> &'a str {
    value.as_str().unwrap_or(fallback)
}

fn schema(draft: &Draft) -> u64 {
    draft.value()["schemaVersion"].as_u64().unwrap_or(1)
}

fn sectors(draft: &Draft) -> Vec<&Value> {
    draft.value()["universe"]["sectors"]
        .as_array()
        .map(|a| a.iter().collect())
        .unwrap_or_default()
}

fn depth_of(all: &[&Value], id: &str) -> usize {
    let mut depth = 0;
    let mut current = id.to_owned();
    while let Some(parent) = all
        .iter()
        .find(|s| s["id"] == current.as_str())
        .and_then(|s| s["parent"].as_str())
    {
        depth += 1;
        current = parent.to_owned();
        if depth > 32 {
            break;
        }
    }
    depth
}

pub fn selected_value<'a>(draft: &'a Draft, sel: &Sel) -> Option<&'a Value> {
    let universe = &draft.value()["universe"];
    match sel {
        Sel::Body(id) => universe["bodies"]
            .as_array()?
            .iter()
            .find(|b| b["id"] == id.as_str()),
        Sel::Sector(id) => universe["sectors"]
            .as_array()?
            .iter()
            .find(|b| b["id"] == id.as_str()),
        Sel::General => Some(&universe["generalSector"]).filter(|v| v.is_object()),
    }
}

/// Object list: bodies, then sectors by depth, then the General Sector.
pub fn rows(draft: &Draft) -> Vec<Row> {
    let mut rows = Vec::new();
    for body in draft.value()["universe"]["bodies"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let id = s(&body["id"], "");
        let kind = s(&body["kind"], "body");
        rows.push(Row {
            sel: Sel::Body(id.to_owned()),
            name: s(&body["name"], id).to_owned(),
            meta: format!(
                "{kind} · {id} · {} km",
                number_text(body["radius"].as_f64().unwrap_or_default())
            ),
            kind: kind.to_owned(),
            depth: 0,
        });
    }
    let all = sectors(draft);
    let mut ordered: Vec<(usize, &Value)> = all.iter().copied().enumerate().collect();
    ordered.sort_by_key(|(i, sector)| (depth_of(&all, s(&sector["id"], "")), *i));
    for (_, sector) in ordered {
        let id = s(&sector["id"], "");
        let kind = s(&sector["kind"], "sector");
        rows.push(Row {
            sel: Sel::Sector(id.to_owned()),
            name: s(&sector["name"], id).to_owned(),
            meta: match sector["parent"].as_str() {
                Some(parent) => format!("{kind} sector · {id} · inside {parent}"),
                None => format!("{kind} sector · {id} · root"),
            },
            kind: kind.to_owned(),
            depth: depth_of(&all, id) + 1,
        });
    }
    let general = &draft.value()["universe"]["generalSector"];
    if general.is_object() {
        rows.push(Row {
            sel: Sel::General,
            name: s(&general["name"], "General Sector").to_owned(),
            meta: format!(
                "General Sector · everything outside · {}",
                s(&general["owner"], "no owner")
            ),
            kind: "general".into(),
            depth: 0,
        });
    }
    rows
}

pub fn shapes(draft: &Draft) -> Vec<Shape> {
    let mut out = Vec::new();
    for sector in sectors(draft) {
        let id = s(&sector["id"], "").to_owned();
        let boxed = sector["kind"] == "box";
        let (rx, rz) = if boxed {
            (
                sector["size"][0].as_f64().unwrap_or(0.0) / 2.0,
                sector["size"][2].as_f64().unwrap_or(0.0) / 2.0,
            )
        } else {
            let r = sector["radius"].as_f64().unwrap_or(0.0);
            (r, r)
        };
        out.push(Shape {
            name: s(&sector["name"], &id).to_owned(),
            sel: Sel::Sector(id),
            body: false,
            boxed,
            x: sector["position"][0].as_f64().unwrap_or(0.0),
            z: sector["position"][2].as_f64().unwrap_or(0.0),
            rx,
            rz,
        });
    }
    for body in draft.value()["universe"]["bodies"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let id = s(&body["id"], "").to_owned();
        let r = body["radius"].as_f64().unwrap_or(0.0);
        out.push(Shape {
            name: s(&body["name"], &id).to_owned(),
            sel: Sel::Body(id),
            body: true,
            boxed: false,
            x: body["position"][0].as_f64().unwrap_or(0.0),
            z: body["position"][2].as_f64().unwrap_or(0.0),
            rx: r,
            rz: r,
        });
    }
    out
}

/// Center and half-extent (km) that fit every shape.
pub fn fit(shapes: &[Shape]) -> (f64, f64, f64) {
    if shapes.is_empty() {
        return (0.0, 0.0, 100.0);
    }
    let (mut x0, mut x1, mut z0, mut z1) = (f64::MAX, f64::MIN, f64::MAX, f64::MIN);
    for s in shapes {
        x0 = x0.min(s.x - s.rx);
        x1 = x1.max(s.x + s.rx);
        z0 = z0.min(s.z - s.rz);
        z1 = z1.max(s.z + s.rz);
    }
    let half = ((x1 - x0).max(z1 - z0) / 2.0).max(1.0) * 1.08;
    ((x0 + x1) / 2.0, (z0 + z1) / 2.0, half)
}

pub fn unique_id(draft: &Draft, prefix: &str) -> String {
    let value = draft.value();
    let mut used = Vec::new();
    for list in ["bodies", "sectors"] {
        for item in value["universe"][list].as_array().into_iter().flatten() {
            if let Some(id) = item["id"].as_str() {
                used.push(id.to_owned());
            }
        }
    }
    if let Some(id) = value["universe"]["generalSector"]["id"].as_str() {
        used.push(id.to_owned());
    }
    (1..10_000)
        .map(|i| format!("{prefix}-{i}"))
        .find(|c| !used.contains(c))
        .unwrap_or_else(|| format!("{prefix}-new"))
}

/// Adds an object the same way the GDI editor does and returns its selection.
pub fn add(draft: &mut Draft, kind: AddKind) -> Result<Sel, String> {
    if !draft.validation().supported {
        return Err("Adding objects is disabled for a plan schema this build cannot check.".into());
    }
    let schema = schema(draft);
    let host = s(&draft.value()["host"]["nodeId"], "node-1").to_owned();
    let world = s(&draft.value()["world"]["id"], "").to_owned();
    let count = draft.value()["universe"]["bodies"]
        .as_array()
        .map_or(0, Vec::len)
        .max(sectors(draft).len());
    let extent = sectors(draft)
        .iter()
        .filter_map(|sector| {
            let x = sector["position"][0].as_f64()?;
            let half = if sector["kind"] == "box" {
                sector["size"][0].as_f64()? / 2.0
            } else {
                sector["radius"].as_f64()?
            };
            Some(x + half)
        })
        .fold(0.0_f64, f64::max);
    let placement = if extent > 0.0 { extent * 0.65 } else { 0.0 };
    let (ox, oz) = match count % 4 {
        0 => (placement, 0.0),
        1 => (0.0, placement),
        2 => (-placement, 0.0),
        _ => (0.0, -placement),
    };
    match kind {
        AddKind::Planet | AddKind::Moon => {
            let moon = kind == AddKind::Moon;
            let id = unique_id(draft, if moon { "moon" } else { "planet" });
            let new = id.clone();
            draft.edit(move |value| {
                if !value["universe"]["bodies"].is_array() {
                    value["universe"]["bodies"] = json!([]);
                }
                value["universe"]["bodies"]
                    .as_array_mut()
                    .expect("bodies is an array")
                    .push(json!({
                        "id": new,
                        "kind": if moon { "moon" } else { "planet" },
                        "name": if moon { "New moon" } else { "New planet" },
                        "position": [ox, 0.0, oz],
                        "radius": if moon { 20.0 } else { 60.0 },
                        "definition": if moon { "Moon" } else { "EarthLike" },
                        "seed": 1
                    }));
            });
            Ok(Sel::Body(id))
        }
        AddKind::Sector => {
            let id = unique_id(draft, "sector");
            let new = id.clone();
            draft.edit(move |value| {
                let mut sector = json!({
                    "id": new,
                    "kind": "sphere",
                    "name": "New sector",
                    "owner": host,
                    "position": [ox, 0.0, oz],
                    "radius": 180.0
                });
                if schema >= 2 {
                    sector["role"] = json!("space");
                    if !world.is_empty() {
                        sector["world"] = json!(world);
                    }
                }
                if !value["universe"]["sectors"].is_array() {
                    value["universe"]["sectors"] = json!([]);
                }
                value["universe"]["sectors"]
                    .as_array_mut()
                    .expect("sectors is an array")
                    .push(sector);
            });
            Ok(Sel::Sector(id))
        }
        AddKind::General => {
            if schema < 2 {
                return Err("A General Sector requires plan schema 2.".into());
            }
            if draft.value()["universe"]["generalSector"].is_object() {
                return Err("This universe already has a General Sector.".into());
            }
            draft.edit(move |value| {
                value["universe"]["generalSector"] = json!({
                    "id": "general",
                    "name": "Deep space",
                    "owner": host,
                    "world": world
                });
            });
            Ok(Sel::General)
        }
    }
}

pub fn label(sel: &Sel) -> String {
    match sel {
        Sel::Body(id) | Sel::Sector(id) => id.clone(),
        Sel::General => "General Sector".into(),
    }
}

/// What a removal will do, for the in-page confirmation.
pub fn removal_preview(draft: &Draft, sel: &Sel) -> RemovalPreview {
    let mut children = Vec::new();
    let mut new_parent = None;
    if let Sel::Sector(id) = sel {
        for sector in sectors(draft) {
            if sector["parent"].as_str() == Some(id) {
                children.push(s(&sector["id"], "").to_owned());
            }
            if sector["id"] == id.as_str() {
                new_parent = sector["parent"].as_str().map(str::to_owned);
            }
        }
    }
    RemovalPreview {
        label: label(sel),
        children,
        new_parent,
    }
}

impl RemovalPreview {
    pub fn question(&self) -> String {
        if self.children.is_empty() {
            format!("Remove {} from this draft?", self.label)
        } else {
            format!(
                "Remove {}? Its {} child sector(s) move to {}.",
                self.label,
                self.children.len(),
                self.new_parent
                    .as_deref()
                    .unwrap_or("the root (role space)")
            )
        }
    }
}

/// Removes the selection; child sectors are reparented to the removed
/// sector's parent (or the root with role "space").
pub fn remove(draft: &mut Draft, sel: &Sel) {
    let parent = removal_preview(draft, sel).new_parent;
    let sel = sel.clone();
    draft.edit(move |value| match &sel {
        Sel::Body(id) => {
            if let Some(bodies) = value["universe"]["bodies"].as_array_mut() {
                bodies.retain(|b| b["id"] != id.as_str());
            }
        }
        Sel::Sector(id) => {
            if let Some(sectors) = value["universe"]["sectors"].as_array_mut() {
                for sector in sectors.iter_mut() {
                    if sector["parent"].as_str() == Some(id) {
                        sector["parent"] = parent.clone().map_or(Value::Null, Value::String);
                        if parent.is_none() {
                            sector["role"] = json!("space");
                        }
                    }
                }
                sectors.retain(|s| s["id"] != id.as_str());
            }
        }
        Sel::General => value["universe"]["generalSector"] = Value::Null,
    });
}

pub fn form_for(draft: &Draft, sel: &Sel) -> Form {
    let Some(v) = selected_value(draft, sel) else {
        return Form::default();
    };
    let pos = &v["position"];
    let size = &v["size"];
    let num = |x: &Value| number_text(x.as_f64().unwrap_or_default());
    Form {
        name: s(&v["name"], "").into(),
        kind: s(&v["kind"], "").into(),
        definition: s(&v["definition"], "").into(),
        seed: v["seed"]
            .as_i64()
            .map(|s| s.to_string())
            .unwrap_or_default(),
        x: num(&pos[0]),
        y: num(&pos[1]),
        z: num(&pos[2]),
        radius: num(&v["radius"]),
        owner: s(&v["owner"], "").into(),
        parent: s(&v["parent"], "").into(),
        role: s(&v["role"], "space").into(),
        size_x: num(&size[0]),
        size_y: num(&size[1]),
        size_z: num(&size[2]),
        texture: s(&v["textureName"], "").into(),
    }
}

/// The inputs to show. A sector's form follows the kind in the form (so
/// switching sphere ↔ box shows the right size fields before Apply).
pub fn fields_for(draft: &Draft, sel: &Sel, form: &Form) -> Vec<FieldId> {
    use FieldId::*;
    match sel {
        Sel::Body(_) => vec![Name, Kind, Definition, Seed, X, Y, Z, Radius, Texture],
        Sel::Sector(_) => {
            let mut f = vec![Name, Kind, Owner, X, Y, Z];
            if form.kind == "box" {
                f.extend([SizeX, SizeY, SizeZ]);
            } else {
                f.push(Radius);
            }
            if schema(draft) >= 2 {
                f.extend([Parent, Role]);
            }
            f
        }
        Sel::General => vec![Name, Owner],
    }
}

/// Parent choices for a sector: every other sector (by ID).
pub fn parent_options(draft: &Draft, sel: &Sel) -> Vec<String> {
    sectors(draft)
        .iter()
        .filter_map(|s| s["id"].as_str())
        .filter(|id| *sel != Sel::Sector((*id).to_owned()))
        .map(str::to_owned)
        .collect()
}

fn number(text: &str, label: &str) -> Result<f64, String> {
    let value: f64 = text
        .trim()
        .parse()
        .map_err(|_| format!("{label} must be a number."))?;
    if !value.is_finite() {
        return Err(format!("{label} must be finite."));
    }
    Ok(value)
}

fn json_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "none".into(),
        Value::Array(items) => items.iter().map(json_text).collect::<Vec<_>>().join(", "),
        Value::Number(n) => n.as_f64().map(number_text).unwrap_or_else(|| n.to_string()),
        other => other.to_string(),
    }
}

/// Validates and applies the form. Returns the changed fields ("radius=18"),
/// or an error and leaves the draft untouched.
pub fn apply(draft: &mut Draft, sel: &Sel, form: &Form) -> Result<Vec<String>, String> {
    if !draft.validation().supported {
        return Err("Editing is disabled for a plan schema this build cannot check.".into());
    }
    if selected_value(draft, sel).is_none() {
        return Err("The selected object no longer exists.".into());
    }
    if form.name.trim().is_empty() {
        return Err("Name cannot be empty.".into());
    }
    let (x, y, z) = match sel {
        Sel::General => (0.0, 0.0, 0.0),
        _ => (
            number(&form.x, "Center X")?,
            number(&form.y, "Center Y")?,
            number(&form.z, "Center Z")?,
        ),
    };
    let mut radius = 0.0;
    let mut size = [0.0; 3];
    let mut seed = None;
    match sel {
        Sel::Body(_) => {
            if !matches!(form.kind.as_str(), "planet" | "moon") {
                return Err("Body kind must be planet or moon.".into());
            }
            radius = number(&form.radius, "Radius")?;
            if radius <= 0.0 {
                return Err("Body radius must be greater than 0 km.".into());
            }
            if !form.seed.trim().is_empty() {
                seed = Some(
                    form.seed
                        .trim()
                        .parse::<i64>()
                        .map_err(|_| "Seed must be a whole number or blank.".to_string())?,
                );
            }
        }
        Sel::Sector(id) => {
            if !matches!(form.kind.as_str(), "sphere" | "box") {
                return Err("Sector kind must be sphere or box.".into());
            }
            if form.owner.trim().is_empty() {
                return Err("Owner node cannot be empty.".into());
            }
            if form.parent == *id {
                return Err("A sector cannot be its own parent.".into());
            }
            if form.kind == "sphere" {
                radius = number(&form.radius, "Radius")?;
                if radius <= 0.0 {
                    return Err("Sector radius must be greater than 0 km.".into());
                }
            } else {
                for (i, (t, l)) in [
                    (&form.size_x, "Size X"),
                    (&form.size_y, "Size Y"),
                    (&form.size_z, "Size Z"),
                ]
                .into_iter()
                .enumerate()
                {
                    size[i] = number(t, l)?;
                    if size[i] <= 0.0 {
                        return Err("Box dimensions must be greater than 0 km.".into());
                    }
                }
            }
        }
        Sel::General => {
            if form.owner.trim().is_empty() {
                return Err("Owner node cannot be empty.".into());
            }
        }
    }
    let before = selected_value(draft, sel).cloned().unwrap_or_default();
    let was_dirty = draft.dirty();
    let f = form.clone();
    let target = sel.clone();
    draft.edit(move |value| {
        let item = match &target {
            Sel::Body(id) => value["universe"]["bodies"]
                .as_array_mut()
                .and_then(|a| a.iter_mut().find(|b| b["id"] == id.as_str())),
            Sel::Sector(id) => value["universe"]["sectors"]
                .as_array_mut()
                .and_then(|a| a.iter_mut().find(|b| b["id"] == id.as_str())),
            Sel::General => Some(&mut value["universe"]["generalSector"]),
        };
        let Some(item) = item else { return };
        let Some(obj) = item.as_object_mut() else {
            return;
        };
        obj.insert("name".into(), json!(f.name.trim()));
        match &target {
            Sel::Body(_) => {
                obj.insert("kind".into(), json!(f.kind));
                obj.insert("position".into(), json!([x, y, z]));
                obj.insert("radius".into(), json!(radius));
                set_or_remove(obj, "definition", f.definition.trim());
                match seed {
                    Some(seed) => {
                        obj.insert("seed".into(), json!(seed));
                    }
                    None => {
                        obj.remove("seed");
                    }
                }
                set_or_remove(obj, "textureName", f.texture.trim());
            }
            Sel::Sector(_) => {
                obj.insert("kind".into(), json!(f.kind));
                obj.insert("owner".into(), json!(f.owner.trim()));
                obj.insert("position".into(), json!([x, y, z]));
                if f.kind == "sphere" {
                    obj.insert("radius".into(), json!(radius));
                    obj.remove("size");
                } else {
                    obj.insert("size".into(), json!(size));
                    obj.remove("radius");
                }
                obj.insert(
                    "parent".into(),
                    if f.parent.trim().is_empty() {
                        Value::Null
                    } else {
                        json!(f.parent.trim())
                    },
                );
                if !f.role.is_empty() {
                    obj.insert("role".into(), json!(f.role));
                }
            }
            Sel::General => {
                obj.insert("owner".into(), json!(f.owner.trim()));
            }
        }
    });
    let after = selected_value(draft, sel).cloned().unwrap_or_default();
    let keys: &[&str] = match sel {
        Sel::Body(_) => &[
            "name",
            "kind",
            "position",
            "radius",
            "definition",
            "seed",
            "textureName",
        ],
        Sel::Sector(_) => &[
            "name", "kind", "owner", "position", "radius", "size", "parent", "role",
        ],
        Sel::General => &["name", "owner"],
    };
    let changes: Vec<String> = keys
        .iter()
        .filter(|k| before[**k] != after[**k])
        .map(|k| format!("{k}={}", json_text(&after[*k])))
        .collect();
    if changes.is_empty() {
        draft.set_dirty(was_dirty);
    }
    Ok(changes)
}

fn set_or_remove(obj: &mut serde_json::Map<String, Value>, key: &str, text: &str) {
    if text.is_empty() {
        obj.remove(key);
    } else {
        obj.insert(key.into(), json!(text));
    }
}

/// Centre distance and surface gap (km) between two bodies.
pub fn measure(draft: &Draft, a: &str, b: &str) -> Option<(f64, f64)> {
    let find = |id: &str| selected_value(draft, &Sel::Body(id.to_owned()));
    let (va, vb) = (find(a)?, find(b)?);
    let p = |v: &Value, i: usize| v["position"][i].as_f64().unwrap_or(0.0);
    let d = ((p(va, 0) - p(vb, 0)).powi(2)
        + (p(va, 1) - p(vb, 1)).powi(2)
        + (p(va, 2) - p(vb, 2)).powi(2))
    .sqrt();
    let gap = d - va["radius"].as_f64().unwrap_or(0.0) - vb["radius"].as_f64().unwrap_or(0.0);
    Some((d, gap))
}

pub fn body_ids(draft: &Draft) -> Vec<String> {
    draft.value()["universe"]["bodies"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|b| b["id"].as_str().map(str::to_owned))
        .collect()
}

/// "Saved · 2 bodies · 1 sector · 0 issues" status line.
pub fn status(draft: &Draft) -> String {
    let (bodies, sectors, _, _) = draft.counts();
    let errors = draft.validation().errors.len();
    let plural = |n: usize, one: &str, many: &str| {
        if n == 1 {
            format!("1 {one}")
        } else {
            format!("{n} {many}")
        }
    };
    format!(
        "{} · {} · {} · {}",
        if draft.dirty() {
            "Unsaved changes"
        } else {
            "Saved"
        },
        plural(bodies, "body", "bodies"),
        plural(sectors, "sector", "sectors"),
        plural(errors, "issue", "issues")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp(name: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("heimdall-l3-editor-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// U07: starter planet plus a moon at x=120 with radius 18; save, reopen,
    /// and every value (and an unknown extension field) survives.
    #[test]
    fn u07_two_body_plan_round_trips() {
        let mut draft = Draft::starter();
        draft.edit(|v| v["modCatalog"] = json!({"keep": ["me"]}));
        let moon = add(&mut draft, AddKind::Moon).unwrap();
        let mut form = form_for(&draft, &moon);
        assert_eq!(form.kind, "moon");
        form.x = "120".into();
        form.z = "0".into();
        form.radius = "18".into();
        let changes = apply(&mut draft, &moon, &form).unwrap();
        assert!(changes.iter().any(|c| c == "radius=18"), "{changes:?}");
        assert!(
            draft.validation().errors.is_empty(),
            "{:?}",
            draft.validation().errors
        );
        let (distance, gap) = measure(&draft, "planet-1", "moon-1").unwrap();
        assert_eq!(distance, 120.0);
        assert_eq!(gap, 120.0 - 60.0 - 18.0);

        let dir = temp("u07");
        let path = dir.join("two-body.json");
        draft.save_to(&path).unwrap();
        assert!(!draft.dirty());
        let (reopened, unsupported) = Draft::open_path(&path).unwrap();
        assert!(unsupported.is_none());
        assert_eq!(reopened.value(), draft.value());
        assert_eq!(reopened.counts().0, 2);
        let moon_value = selected_value(&reopened, &Sel::Body("moon-1".into())).unwrap();
        assert_eq!(moon_value["position"][0], 120.0);
        assert_eq!(moon_value["radius"], 18.0);
        assert_eq!(reopened.value()["modCatalog"]["keep"][0], "me");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn invalid_fields_leave_the_draft_unchanged() {
        let mut draft = Draft::starter();
        let body = Sel::Body("planet-1".into());
        let before = draft.value().clone();
        let mut form = form_for(&draft, &body);
        form.radius = "-1".into();
        assert!(
            apply(&mut draft, &body, &form)
                .unwrap_err()
                .contains("greater than 0")
        );
        form.radius = "abc".into();
        assert!(
            apply(&mut draft, &body, &form)
                .unwrap_err()
                .contains("number")
        );
        form = form_for(&draft, &body);
        form.name = "  ".into();
        assert!(apply(&mut draft, &body, &form).is_err());
        assert_eq!(draft.value(), &before);
        // Applying an unchanged form reports no change and keeps dirty state.
        draft.set_dirty(false);
        let form = form_for(&draft, &body);
        assert!(apply(&mut draft, &body, &form).unwrap().is_empty());
        assert!(!draft.dirty());
    }

    #[test]
    fn sector_kind_switch_uses_the_right_size_fields() {
        let mut draft = Draft::starter();
        let sector = Sel::Sector("space-1".into());
        let mut form = form_for(&draft, &sector);
        assert!(fields_for(&draft, &sector, &form).contains(&FieldId::Radius));
        form.kind = "box".into();
        let fields = fields_for(&draft, &sector, &form);
        assert!(fields.contains(&FieldId::SizeX) && !fields.contains(&FieldId::Radius));
        form.size_x = "1600".into();
        form.size_y = "800".into();
        form.size_z = "1600".into();
        apply(&mut draft, &sector, &form).unwrap();
        let v = selected_value(&draft, &sector).unwrap();
        assert_eq!(v["size"], json!([1600.0, 800.0, 1600.0]));
        assert!(v.get("radius").is_none(), "stale radius removed");
    }

    #[test]
    fn removing_a_parent_reparents_children_and_general_is_unique() {
        let mut draft = Draft::starter();
        let child = add(&mut draft, AddKind::Sector).unwrap();
        let mut form = form_for(&draft, &child);
        form.parent = "space-1".into();
        form.radius = "50".into();
        form.x = "0".into();
        form.z = "0".into();
        form.role = "planet".into();
        apply(&mut draft, &child, &form).unwrap();
        let parent = Sel::Sector("space-1".into());
        let preview = removal_preview(&draft, &parent);
        assert_eq!(preview.children, ["sector-1"]);
        assert!(preview.question().contains("move to the root"));
        remove(&mut draft, &parent);
        let v = selected_value(&draft, &child).unwrap();
        assert!(v["parent"].is_null());
        assert_eq!(v["role"], "space");
        assert_eq!(add(&mut draft, AddKind::General).unwrap(), Sel::General);
        assert!(add(&mut draft, AddKind::General).is_err());
        assert!(rows(&draft).iter().any(|r| r.sel == Sel::General));
        assert!(status(&draft).starts_with("Unsaved changes"));
    }

    #[test]
    fn fit_covers_every_shape() {
        let draft = Draft::starter();
        let shapes = shapes(&draft);
        let (cx, cz, half) = fit(&shapes);
        assert_eq!((cx, cz), (0.0, 0.0));
        assert!(half >= 800.0);
        assert_eq!(number_text(120.0), "120");
        assert_eq!(number_text(0.25), "0.25");
    }
}
