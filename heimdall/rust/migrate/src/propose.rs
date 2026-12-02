//! Proposes a Heimdall universe plan (schema 2) from an imported save.
//!
//! One sphere sector per planet or moon, sized to its atmosphere or hills plus
//! a margin, each owned by its own node; one root space sector around
//! everything, owned by the host node; and a General Sector catch-all. The
//! owner reviews and edits the proposal in the Universe editor before saving.
//!
//! A world with no planets (a space-only world) gets a default instead (L6-07):
//! a small marker body at the grids' centre, the root space sector for the
//! first server, and one box sector of open space for each further server,
//! cut along the widest axis so each holds about the same number of blocks.

use crate::groups::{Grouping, distance};
use crate::save::{Planet, SaveWorld};
use serde_json::{Value, json};
use std::collections::BTreeSet;

#[derive(Clone, Debug)]
pub struct ProposeOptions {
    /// Fraction added to each planet's influence radius.
    pub margin_fraction: f64,
    /// Minimum metres between the planet's hills and its sector boundary.
    pub min_margin_m: f64,
    /// Metres added around everything for the space sector.
    pub space_margin_m: f64,
    pub host_node: String,
    /// The owner's servers, first one hosts. Used for a world with no planets:
    /// open space is split between them. Empty: one node, `host_node`.
    pub servers: Vec<String>,
}

impl Default for ProposeOptions {
    fn default() -> Self {
        Self {
            margin_fraction: 0.10,
            min_margin_m: 5_000.0,
            space_margin_m: 50_000.0,
            host_node: "node-space".into(),
            servers: Vec::new(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Proposal {
    pub plan: Value,
    /// Plain-language notes for the owner (shrunk or merged sectors...).
    pub notes: Vec<String>,
}

/// Generators the game ships as moons. Anything else is a planet unless it is
/// smaller than 25 km in radius.
const MOON_GENERATORS: &[&str] = &["moon", "europa", "titan", "triton"];

fn is_moon(planet: &Planet) -> bool {
    let generator = planet.generator.to_ascii_lowercase();
    MOON_GENERATORS
        .iter()
        .any(|moon| generator.starts_with(moon))
        || planet.radius < 25_000.0
}

/// Lower-case ASCII slug for IDs: letters, digits and `-`.
pub fn slug(text: &str) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    let trimmed = out.trim_end_matches('-');
    let mut value: String = trimmed.chars().take(40).collect();
    if value.is_empty() {
        value = "x".into();
    }
    value
}

fn unique(base: String, used: &mut BTreeSet<String>) -> String {
    let mut candidate = base.clone();
    let mut n = 2;
    while !used.insert(candidate.clone()) {
        candidate = format!("{base}-{n}");
        n += 1;
    }
    candidate
}

fn km(point: [f64; 3]) -> [f64; 3] {
    point.map(|value| round3(value / 1000.0))
}

fn round3(value: f64) -> f64 {
    (value * 1000.0).round() / 1000.0
}

struct Cluster {
    planets: Vec<usize>,
    center: [f64; 3],
    /// Desired radius (influence + margin), metres.
    radius: f64,
    /// Smallest radius that still holds every member's terrain, metres.
    floor: f64,
}

fn cluster_for(world: &SaveWorld, planets: Vec<usize>, options: &ProposeOptions) -> Cluster {
    let members: Vec<&Planet> = planets.iter().map(|i| &world.planets[*i]).collect();
    let n = members.len() as f64;
    let mut center = [0.0; 3];
    for planet in &members {
        for (axis, value) in center.iter_mut().enumerate() {
            *value += planet.center[axis] / n;
        }
    }
    let desired = |planet: &Planet| {
        (planet.influence_radius() * (1.0 + options.margin_fraction))
            .max(planet.terrain_radius() + options.min_margin_m)
    };
    let radius = members
        .iter()
        .map(|planet| distance(center, planet.center) + desired(planet))
        .fold(0.0, f64::max);
    let floor = members
        .iter()
        .map(|planet| distance(center, planet.center) + planet.terrain_radius() * 1.01)
        .fold(0.0, f64::max);
    Cluster {
        planets,
        center,
        radius,
        floor,
    }
}

/// Builds the proposal. `grouping` extends the space sector so every grid is
/// inside a bounded sector.
pub fn propose(world: &SaveWorld, grouping: &Grouping, options: &ProposeOptions) -> Proposal {
    let mut notes = Vec::new();
    let mut used = BTreeSet::new();
    let world_id = unique(slug(&world.session_name), &mut used);

    // Bodies.
    let mut bodies = Vec::new();
    for planet in &world.planets {
        let id = unique(format!("body-{}", slug(&planet.name)), &mut used);
        let mut body = json!({
            "id": id,
            "kind": if is_moon(planet) { "moon" } else { "planet" },
            "name": planet.name,
            "position": km(planet.center),
            "radius": round3(planet.radius / 1000.0),
            "definition": planet.generator,
        });
        if let Some(seed) = planet.seed {
            body["seed"] = json!(seed);
        }
        bodies.push(body);
    }

    // Planet sectors: merge bodies whose terrain cannot be separated, then
    // shrink touching neighbours down to their terrain floor.
    let mut clusters: Vec<Cluster> = (0..world.planets.len())
        .map(|index| cluster_for(world, vec![index], options))
        .collect();
    loop {
        let mut merged = false;
        'outer: for a in 0..clusters.len() {
            for b in a + 1..clusters.len() {
                let gap = distance(clusters[a].center, clusters[b].center);
                if clusters[a].floor + clusters[b].floor >= gap * 0.98 {
                    let mut planets = clusters[a].planets.clone();
                    planets.extend(clusters[b].planets.iter().copied());
                    let names: Vec<&str> = planets
                        .iter()
                        .map(|i| world.planets[*i].name.as_str())
                        .collect();
                    notes.push(format!(
                        "{} are too close for separate sectors; they share one sector and one server.",
                        names.join(" and ")
                    ));
                    let cluster = cluster_for(world, planets, options);
                    clusters.remove(b);
                    clusters[a] = cluster;
                    merged = true;
                    break 'outer;
                }
            }
        }
        if !merged {
            break;
        }
    }
    for a in 0..clusters.len() {
        for b in a + 1..clusters.len() {
            let gap = distance(clusters[a].center, clusters[b].center) * 0.98;
            let total = clusters[a].radius + clusters[b].radius;
            if total >= gap {
                // Shrink both proportionally, but never below their floors.
                let scale = gap / total;
                for index in [a, b] {
                    let cluster = &mut clusters[index];
                    cluster.radius = (cluster.radius * scale).max(cluster.floor);
                }
                let (ra, rb) = (clusters[a].radius, clusters[b].radius);
                if ra + rb >= gap {
                    // One hit its floor: give the other the remainder.
                    if clusters[a].radius <= clusters[a].floor + 1e-6 {
                        clusters[b].radius = (gap - ra).max(clusters[b].floor);
                    } else {
                        clusters[a].radius = (gap - rb).max(clusters[a].floor);
                    }
                }
                notes.push(format!(
                    "Sectors for {} and {} were shrunk so they do not overlap; check the planet margins.",
                    cluster_label(world, &clusters[a]),
                    cluster_label(world, &clusters[b])
                ));
            }
        }
    }

    // Space sector: holds every planet sector, grid, character and asteroid.
    let mut points: Vec<([f64; 3], f64)> = clusters.iter().map(|c| (c.center, c.radius)).collect();
    for group in &grouping.groups {
        points.push((group.anchor, group.extent_radius));
    }
    for character in &world.characters {
        points.push((character.position, 10.0));
    }
    for voxel in &world.voxel_maps {
        points.push((voxel.position, 2_000.0));
    }
    for other in &world.other_entities {
        points.push((other.position, 10.0));
    }
    let (host, sectors) = if world.planets.is_empty() {
        let layout = space_only(grouping, options, &world_id, &mut used, &points);
        bodies.push(layout.marker);
        notes.push(layout.note);
        (layout.host, layout.sectors)
    } else {
        let (space_center, space_radius) = if points.is_empty() {
            ([0.0; 3], 100_000.0)
        } else {
            let mut min = [f64::INFINITY; 3];
            let mut max = [f64::NEG_INFINITY; 3];
            for (point, radius) in &points {
                for axis in 0..3 {
                    min[axis] = min[axis].min(point[axis] - radius);
                    max[axis] = max[axis].max(point[axis] + radius);
                }
            }
            let center = [0, 1, 2].map(|axis| (min[axis] + max[axis]) / 2.0);
            let radius = points
                .iter()
                .map(|(point, radius)| distance(center, *point) + radius)
                .fold(0.0, f64::max);
            (center, radius * 1.02 + options.space_margin_m)
        };

        let host = options.host_node.clone();
        let space_id = unique("space".into(), &mut used);
        let mut sectors = vec![json!({
            "id": space_id,
            "kind": "sphere",
            "name": "Space",
            "owner": host,
            "position": km(space_center),
            // Round up so rounding never puts a child on the boundary.
            "radius": (space_radius / 1000.0).ceil(),
            "role": "space",
            "world": world_id,
        })];
        let mut nodes = BTreeSet::from([host.clone()]);
        for cluster in &clusters {
            let lead = cluster
                .planets
                .iter()
                .copied()
                .max_by(|a, b| {
                    world.planets[*a]
                        .radius
                        .total_cmp(&world.planets[*b].radius)
                })
                .expect("a cluster has a planet");
            let planet = &world.planets[lead];
            let base = slug(&planet.name);
            let id = unique(format!("sector-{base}"), &mut used);
            let node = unique(format!("node-{base}"), &mut nodes);
            let role = if cluster
                .planets
                .iter()
                .all(|index| is_moon(&world.planets[*index]))
            {
                "moon"
            } else {
                "planet"
            };
            sectors.push(json!({
                "id": id,
                "kind": "sphere",
                "name": cluster_label(world, cluster),
                "owner": node,
                "position": km(cluster.center),
                // Round down so rounding never touches a neighbour.
                "radius": cluster.radius.floor() / 1000.0,
                "role": role,
                "parent": space_id,
                "world": world_id,
            }));
        }
        (host, sectors)
    };

    let general_id = unique("general".into(), &mut used);
    let plan = json!({
        "schemaVersion": 2,
        "units": "km",
        "world": { "id": world_id, "name": world.session_name },
        "host": { "nodeId": host },
        "universe": {
            "bodies": bodies,
            "sectors": sectors,
            "generalSector": {
                "id": general_id,
                "name": "General",
                "owner": host,
                "world": world_id,
            },
        },
        "migration": {
            "importedBy": concat!("heimdall-migrate ", env!("CARGO_PKG_VERSION")),
            "source": world.source,
            "sessionName": world.session_name,
            "appVersion": world.app_version,
            "planets": world.planets.len(),
            "grids": world.grids.len(),
            "gridGroups": grouping.groups.len(),
            "blocks": world.total_blocks(),
            "characters": world.characters.len(),
            "identities": world.identities.len(),
            "factions": world.factions.len(),
            "mods": world.mods.iter().map(|m| json!({
                "name": m.name,
                "friendlyName": m.friendly_name,
                "publishedFileId": m.published_file_id,
            })).collect::<Vec<_>>(),
        },
    });
    Proposal { plan, notes }
}

fn cluster_label(world: &SaveWorld, cluster: &Cluster) -> String {
    cluster
        .planets
        .iter()
        .map(|index| world.planets[*index].name.as_str())
        .collect::<Vec<_>>()
        .join(" + ")
}

/// Metres left between neighbouring space boxes, so they never touch.
const SPACE_GAP_M: f64 = 10.0;

/// How the default space split was cut.
enum Cut {
    /// Through gaps no ship reaches across.
    Clear,
    /// Between ships' centres; some may reach across.
    Balanced,
    /// Evenly, too few ships to balance.
    Even,
}

struct SpaceOnly {
    host: String,
    marker: Value,
    sectors: Vec<Value>,
    note: String,
}

/// The default for a world with no planets: a marker body at the grids'
/// centre, the root space sector for the first server, and a box of open
/// space for each further server. The boxes are slabs of everything's bounding
/// box along its widest axis, cut between grids so each server gets about the
/// same number of blocks; the root keeps the first slab and the corners.
fn space_only(
    grouping: &Grouping,
    options: &ProposeOptions,
    world_id: &str,
    used: &mut BTreeSet<String>,
    points: &[([f64; 3], f64)],
) -> SpaceOnly {
    let mut nodes: Vec<String> = Vec::new();
    for server in &options.servers {
        let server = server.trim();
        if !server.is_empty() && !nodes.iter().any(|n| n == server) {
            nodes.push(server.to_string());
        }
    }
    if nodes.is_empty() {
        nodes.push(options.host_node.clone());
    }
    let host = nodes[0].clone();

    // Everything's bounding box, plus the space margin.
    let mut min = [f64::INFINITY; 3];
    let mut max = [f64::NEG_INFINITY; 3];
    for (point, radius) in points {
        for axis in 0..3 {
            min[axis] = min[axis].min(point[axis] - radius);
            max[axis] = max[axis].max(point[axis] + radius);
        }
    }
    if points.is_empty() {
        min = [-100_000.0; 3];
        max = [100_000.0; 3];
    }
    for axis in 0..3 {
        min[axis] -= options.space_margin_m;
        max[axis] += options.space_margin_m;
    }
    let center = [0, 1, 2].map(|axis| (min[axis] + max[axis]) / 2.0);
    // Round up, plus a kilometre, so every box (inside the bounding box) is
    // strictly inside the root.
    let root_radius_km = (distance(center, max) * 1.02 / 1000.0).ceil() + 1.0;

    // The marker: the grids' centre, or the middle of everything.
    let anchors: Vec<[f64; 3]> = grouping.groups.iter().map(|g| g.anchor).collect();
    let marker_at = if anchors.is_empty() {
        center
    } else {
        let n = anchors.len() as f64;
        [0, 1, 2].map(|axis| anchors.iter().map(|a| a[axis]).sum::<f64>() / n)
    };
    let marker = json!({
        "id": unique("body-world-centre".into(), used),
        "kind": "moon",
        "name": "World centre (marker, not a planet)",
        "position": km(marker_at),
        "radius": 1.0,
    });

    // Cut along the axis where the grids spread most.
    let spread = |axis: usize| {
        if anchors.is_empty() {
            max[axis] - min[axis]
        } else {
            let lo = anchors
                .iter()
                .map(|a| a[axis])
                .fold(f64::INFINITY, f64::min);
            let hi = anchors
                .iter()
                .map(|a| a[axis])
                .fold(f64::NEG_INFINITY, f64::max);
            hi - lo
        }
    };
    let mut axes = [0, 1, 2];
    axes.sort_by(|a, b| spread(*b).total_cmp(&spread(*a)));
    let n = nodes.len();
    // Prefer cuts that go through no ship (on any axis, widest first); then
    // balanced cuts on the widest axis, leaving boundary grids to decide;
    // then an even split.
    let (axis, cuts, how) = axes
        .iter()
        .find_map(|a| space_cuts(grouping, *a, n, true).map(|c| (*a, c, Cut::Clear)))
        .or_else(|| space_cuts(grouping, axes[0], n, false).map(|c| (axes[0], c, Cut::Balanced)))
        .unwrap_or_else(|| {
            let a = axes[0];
            let even = (1..n)
                .map(|k| min[a] + (max[a] - min[a]) * k as f64 / n as f64)
                .collect();
            (a, even, Cut::Even)
        });

    let space_id = unique("space".into(), used);
    let mut sectors = vec![json!({
        "id": space_id,
        "kind": "sphere",
        "name": if n > 1 { format!("Space, part 1 of {n}") } else { "Space".into() },
        "owner": host,
        "position": km(center),
        "radius": root_radius_km,
        "role": "space",
        "world": world_id,
    })];
    for (index, node) in nodes.iter().enumerate().skip(1) {
        let mut box_min = min;
        let mut box_max = max;
        box_min[axis] = cuts[index - 1] + SPACE_GAP_M;
        box_max[axis] = cuts.get(index).copied().unwrap_or(max[axis]) - SPACE_GAP_M;
        let box_center = [0, 1, 2].map(|a| (box_min[a] + box_max[a]) / 2.0);
        // Whole metres, rounded down, so rounding never makes neighbours touch.
        let size = [0, 1, 2].map(|a| (box_max[a] - box_min[a]).floor() / 1000.0);
        sectors.push(json!({
            "id": unique(format!("space-{}", index + 1), used),
            "kind": "box",
            "name": format!("Space, part {} of {n}", index + 1),
            "owner": node,
            "position": km(box_center),
            "size": size,
            "role": "space",
            "parent": space_id,
            "world": world_id,
        }));
    }

    let axis_name = ["X", "Y", "Z"][axis];
    let note = if n > 1 {
        let how = match how {
            Cut::Clear => "with about the same number of blocks on each and no ship cut in two",
            Cut::Balanced => {
                "with about the same number of blocks on each; some ships reach across a boundary, so decide those in the cluster panel"
            }
            Cut::Even => "in equal parts (there are too few ships to balance them)",
        };
        format!(
            "This world has no planets, so Heimdall marked its centre and split open space between your {n} servers ({}) along the {axis_name} axis, {how}. {host} hosts and also keeps everything outside the boxes. Move or resize the boxes in the editor for a different split.",
            nodes.join(", ")
        )
    } else {
        format!(
            "This world has no planets, so Heimdall marked its centre and gave all of space to {host}. To spread it over more servers, add them in Heimdall and import again, or add box sectors in the editor."
        )
    };
    SpaceOnly {
        host,
        marker,
        sectors,
        note,
    }
}

/// `parts - 1` cut positions (metres along `axis`), increasing, near the
/// points where about the same number of blocks falls on each side. With
/// `clear`, each cut lies in a gap no grid group reaches across, so the split
/// leaves no boundary grids to decide; without it, halfway between two
/// groups' centres. `None` if there aren't enough such places.
fn space_cuts(grouping: &Grouping, axis: usize, parts: usize, clear: bool) -> Option<Vec<f64>> {
    if parts < 2 {
        return Some(Vec::new());
    }
    // (anchor, blocks, bounds start, bounds end) along the axis, by anchor.
    let mut order: Vec<(f64, u64, f64, f64)> = grouping
        .groups
        .iter()
        .map(|g| {
            let (a, b) = (g.bounds_min[axis], g.bounds_max[axis]);
            (g.anchor[axis], g.blocks.max(1), a.min(b), a.max(b))
        })
        .collect();
    order.sort_by(|a, b| a.0.total_cmp(&b.0));
    if order.len() < parts {
        return None;
    }
    // A cut after index i must clear the furthest reach of every group up to
    // i and the nearest start of every group after it.
    let n = order.len();
    let mut reach = vec![f64::NEG_INFINITY; n];
    let mut start = vec![f64::INFINITY; n];
    for i in 0..n {
        reach[i] = order[i].3.max(if i > 0 {
            reach[i - 1]
        } else {
            f64::NEG_INFINITY
        });
    }
    for i in (0..n).rev() {
        start[i] = order[i].2.min(if i + 1 < n {
            start[i + 1]
        } else {
            f64::INFINITY
        });
    }
    let cut_after = |i: usize| -> Option<f64> {
        let (left, right) = if clear {
            (reach[i], start[i + 1])
        } else {
            (order[i].0, order[i + 1].0)
        };
        (right - left > 4.0 * SPACE_GAP_M).then_some((left + right) / 2.0)
    };
    let mut cumulative = Vec::with_capacity(n);
    let mut acc = 0u64;
    for item in &order {
        acc += item.1;
        cumulative.push(acc);
    }
    let total = acc as f64;
    let mut cuts: Vec<f64> = Vec::new();
    let mut after: Option<usize> = None;
    for part in 1..parts {
        let target = total * part as f64 / parts as f64;
        let ideal = cumulative
            .iter()
            .position(|c| *c as f64 >= target)
            .unwrap_or(n - 1)
            .min(n - 2);
        // Nearest usable gap to the ideal one, after the previous cut, leaving
        // at least one group for each later part.
        let first = after.map_or(0, |i| i + 1);
        let last = n - 1 - (parts - 1 - part);
        let chosen = (0..n).find_map(|d| {
            [ideal.checked_add(d), ideal.checked_sub(d)]
                .into_iter()
                .flatten()
                .filter(|i| *i >= first && *i < last)
                .find_map(|i| cut_after(i).map(|cut| (i, cut)))
        });
        match chosen {
            Some((i, cut)) => {
                after = Some(i);
                cuts.push(cut);
            }
            None => return None,
        }
    }
    Some(cuts)
}
