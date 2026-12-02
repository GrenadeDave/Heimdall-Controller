//! Offline reader for a Space Engineers save folder.
//!
//! Reads `Sandbox.sbc` (the checkpoint: session, mods, identities, players,
//! factions) and `SANDBOX_0_0_0_.sbs` (the sector: planets, voxel maps, grids,
//! characters and other entities). Both are XML; a gzip-compressed file
//! (the "compress saves" option) is detected by its magic bytes. Files are
//! opened read-only and nothing is ever written next to them.

use crate::ids;
use crate::xml::{self, Attrs, Handler};
use flate2::read::GzDecoder;
use serde::Serialize;
use std::collections::BTreeMap;
use std::fmt;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;

pub const CHECKPOINT_FILE: &str = "Sandbox.sbc";
pub const SECTOR_FILE: &str = "SANDBOX_0_0_0_.sbs";
pub const SECTOR_PROTOBUF_FILE: &str = "SANDBOX_0_0_0_.sbsB5";

pub const LARGE_CELL_M: f64 = 2.5;
pub const SMALL_CELL_M: f64 = 0.5;

#[derive(Debug)]
pub struct ReadError {
    pub message: String,
}

impl fmt::Display for ReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ReadError {}

fn err(message: impl Into<String>) -> ReadError {
    ReadError {
        message: message.into(),
    }
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveWorld {
    pub source: String,
    pub session_name: String,
    pub app_version: Option<String>,
    pub mods: Vec<ModRef>,
    pub planets: Vec<Planet>,
    pub voxel_maps: Vec<VoxelMap>,
    pub grids: Vec<Grid>,
    pub characters: Vec<Character>,
    /// Entities that are neither planets, voxel maps, grids nor characters
    /// (floating objects, inventory bags, safe zones, meteors...).
    pub other_entities: Vec<OtherEntity>,
    pub identities: Vec<Identity>,
    pub players: Vec<Player>,
    pub factions: Vec<Faction>,
    #[serde(serialize_with = "ids::ser_vec")]
    pub npc_identities: Vec<i64>,
    pub warnings: Vec<String>,
}

impl SaveWorld {
    pub fn total_blocks(&self) -> u64 {
        self.grids.iter().map(|grid| u64::from(grid.blocks)).sum()
    }

    pub fn identity_name(&self, id: i64) -> Option<&str> {
        self.identities
            .iter()
            .find(|identity| identity.identity_id == id)
            .map(|identity| identity.name.as_str())
    }
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModRef {
    pub name: String,
    pub friendly_name: Option<String>,
    pub published_file_id: Option<String>,
    pub service: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Planet {
    #[serde(serialize_with = "ids::ser")]
    pub entity_id: i64,
    pub name: String,
    pub generator: String,
    pub storage_name: String,
    pub seed: Option<i64>,
    /// `PositionAndOrientation.Position`: the voxel storage's minimum corner.
    pub corner: [f64; 3],
    /// Planet centre, derived as corner + storage size / 2.
    pub center: [f64; 3],
    pub radius: f64,
    pub atmosphere_radius: Option<f64>,
    pub maximum_hill_radius: Option<f64>,
    /// Edge length of the derived voxel storage cube, metres.
    pub storage_size: f64,
}

impl Planet {
    /// Outer radius that contains the terrain (hills) of this planet.
    pub fn terrain_radius(&self) -> f64 {
        self.maximum_hill_radius
            .filter(|value| *value > 0.0)
            .unwrap_or(self.radius * 1.12)
    }

    /// The radius a sector should at least reach: atmosphere or terrain.
    pub fn influence_radius(&self) -> f64 {
        self.atmosphere_radius
            .unwrap_or(0.0)
            .max(self.terrain_radius())
    }
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VoxelMap {
    #[serde(serialize_with = "ids::ser")]
    pub entity_id: i64,
    pub storage_name: String,
    /// Minimum corner of the voxel storage, as saved.
    pub position: [f64; 3],
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub enum GridSize {
    #[default]
    Large,
    Small,
}

impl GridSize {
    pub fn cell(self) -> f64 {
        match self {
            Self::Large => LARGE_CELL_M,
            Self::Small => SMALL_CELL_M,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum LinkKind {
    /// Rotor, piston, hinge, wheel suspension (TopBlockId / ParentEntityId).
    Mechanical,
    /// A locked connector (ConnectedEntityId).
    Connector,
    /// A locked landing gear or magnetic plate (AttachedEntityId).
    LandingGear,
}

impl LinkKind {
    pub fn is_mechanical(self) -> bool {
        matches!(self, Self::Mechanical)
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Link {
    pub kind: LinkKind,
    #[serde(serialize_with = "ids::ser")]
    pub from_block: i64,
    /// A block entity ID, or for landing gear a grid or voxel entity ID.
    #[serde(serialize_with = "ids::ser")]
    pub target: i64,
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Grid {
    #[serde(serialize_with = "ids::ser")]
    pub entity_id: i64,
    pub name: String,
    pub size: GridSize,
    pub is_static: bool,
    pub position: [f64; 3],
    /// Unit quaternion `[x, y, z, w]`.
    pub orientation: [f64; 4],
    pub blocks: u32,
    /// Block `Owner` identity → block count (blocks without an owner omitted).
    #[serde(serialize_with = "ids::ser_map")]
    pub owners: BTreeMap<i64, u32>,
    /// Block `BuiltBy` identity → block count.
    #[serde(serialize_with = "ids::ser_map")]
    pub built_by: BTreeMap<i64, u32>,
    /// Cell-space bounds of block `Min` coordinates.
    pub cell_min: [i32; 3],
    pub cell_max: [i32; 3],
    /// Sum of block `Min` cell coordinates (for the block centroid).
    #[serde(skip)]
    pub cell_sum: [f64; 3],
    pub links: Vec<Link>,
    #[serde(skip)]
    pub block_ids: Vec<i64>,
    /// Characters seated in cockpits, cryo pods and seats on this grid.
    pub pilots: Vec<Pilot>,
}

impl Grid {
    /// The owner with the most owned blocks, else the most frequent builder.
    pub fn main_owner(&self) -> Option<i64> {
        let pick = |map: &BTreeMap<i64, u32>| {
            map.iter()
                .max_by(|a, b| a.1.cmp(b.1).then(b.0.cmp(a.0)))
                .map(|(id, _)| *id)
        };
        pick(&self.owners).or_else(|| pick(&self.built_by))
    }

    pub fn rotate(&self, local: [f64; 3]) -> [f64; 3] {
        rotate(self.orientation, local)
    }

    /// Local (grid-frame) metres to world metres.
    pub fn to_world(&self, local: [f64; 3]) -> [f64; 3] {
        let r = self.rotate(local);
        [
            r[0] + self.position[0],
            r[1] + self.position[1],
            r[2] + self.position[2],
        ]
    }

    /// World position of the mean block cell.
    pub fn block_centroid(&self) -> [f64; 3] {
        if self.blocks == 0 {
            return self.position;
        }
        let n = f64::from(self.blocks);
        let cell = self.size.cell();
        self.to_world(self.cell_sum.map(|value| value / n * cell))
    }

    /// World-space axis-aligned bounds of the block cells, padded by one cell
    /// (block `Min` does not carry a multi-cell block's far corner).
    pub fn world_bounds(&self) -> ([f64; 3], [f64; 3]) {
        if self.blocks == 0 {
            return (self.position, self.position);
        }
        let cell = self.size.cell();
        let lo = self.cell_min.map(|v| (f64::from(v) - 1.0) * cell);
        let hi = self.cell_max.map(|v| (f64::from(v) + 1.0) * cell);
        let mut min = [f64::INFINITY; 3];
        let mut max = [f64::NEG_INFINITY; 3];
        for corner in 0..8 {
            let local = [
                if corner & 1 == 0 { lo[0] } else { hi[0] },
                if corner & 2 == 0 { lo[1] } else { hi[1] },
                if corner & 4 == 0 { lo[2] } else { hi[2] },
            ];
            let world = self.to_world(local);
            for axis in 0..3 {
                min[axis] = min[axis].min(world[axis]);
                max[axis] = max[axis].max(world[axis]);
            }
        }
        (min, max)
    }
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Pilot {
    #[serde(serialize_with = "ids::ser")]
    pub block: i64,
    #[serde(serialize_with = "ids::ser")]
    pub entity_id: i64,
    #[serde(serialize_with = "ids::ser_opt")]
    pub identity_id: Option<i64>,
    pub name: String,
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Character {
    #[serde(serialize_with = "ids::ser")]
    pub entity_id: i64,
    pub name: String,
    #[serde(serialize_with = "ids::ser_opt")]
    pub identity_id: Option<i64>,
    pub position: [f64; 3],
    /// Set for a pilot stored inside a cockpit block on this grid.
    #[serde(serialize_with = "ids::ser_opt")]
    pub seated_on_grid: Option<i64>,
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OtherEntity {
    #[serde(serialize_with = "ids::ser")]
    pub entity_id: i64,
    pub kind: String,
    pub position: [f64; 3],
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Identity {
    #[serde(serialize_with = "ids::ser")]
    pub identity_id: i64,
    pub name: String,
    #[serde(serialize_with = "ids::ser")]
    pub character_entity_id: i64,
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Player {
    /// Platform (Steam) client ID, as a string to keep 64-bit precision.
    pub client_id: String,
    pub serial_id: u32,
    #[serde(serialize_with = "ids::ser")]
    pub identity_id: i64,
    pub name: String,
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Faction {
    #[serde(serialize_with = "ids::ser")]
    pub faction_id: i64,
    pub tag: String,
    pub name: String,
    #[serde(serialize_with = "ids::ser_vec")]
    pub members: Vec<i64>,
    /// Members with `IsLeader` true.
    #[serde(serialize_with = "ids::ser_vec")]
    pub leaders: Vec<i64>,
    /// Members with `IsFounder` true.
    #[serde(serialize_with = "ids::ser_vec")]
    pub founders: Vec<i64>,
}

/// Rotates `v` by the unit quaternion `q = [x, y, z, w]`.
pub fn rotate(q: [f64; 4], v: [f64; 3]) -> [f64; 3] {
    let norm = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    if !norm.is_finite() || norm < 1e-9 {
        return v;
    }
    let (x, y, z, w) = (q[0] / norm, q[1] / norm, q[2] / norm, q[3] / norm);
    // t = 2 * (u × v); v' = v + w t + u × t
    let t = [
        2.0 * (y * v[2] - z * v[1]),
        2.0 * (z * v[0] - x * v[2]),
        2.0 * (x * v[1] - y * v[0]),
    ];
    [
        v[0] + w * t[0] + (y * t[2] - z * t[1]),
        v[1] + w * t[1] + (z * t[0] - x * t[2]),
        v[2] + w * t[2] + (x * t[1] - y * t[0]),
    ]
}

/// Edge length of a planet's voxel storage: the engine sizes the storage to
/// the next power of two that holds the hill diameter.
pub fn planet_storage_size(maximum_hill_radius: f64) -> f64 {
    let diameter = (2.0 * maximum_hill_radius).ceil().max(1.0);
    let mut size = 1.0f64;
    while size < diameter {
        size *= 2.0;
    }
    size
}

/// The seed in a planet storage name such as `EarthLike-1779144428d120000`.
pub fn seed_from_storage(storage: &str) -> Option<i64> {
    storage.split('-').skip(1).find_map(|token| {
        let (seed, diameter) = token.split_once('d')?;
        let numeric = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit() || b == b'.');
        (numeric(seed) && numeric(diameter))
            .then(|| seed.parse().ok())
            .flatten()
    })
}

fn open_xml(path: &Path) -> Result<Box<dyn BufRead>, ReadError> {
    let file =
        File::open(path).map_err(|e| err(format!("Could not open {}: {e}", path.display())))?;
    let mut reader = BufReader::with_capacity(1 << 16, file);
    let head = reader
        .fill_buf()
        .map_err(|e| err(format!("Could not read {}: {e}", path.display())))?;
    if head.starts_with(&[0x1f, 0x8b]) {
        Ok(Box::new(BufReader::with_capacity(
            1 << 16,
            GzDecoder::new(reader),
        )))
    } else {
        Ok(Box::new(reader))
    }
}

/// Reads a save folder (a copy, never a live original). Warnings for things
/// the reader skipped are collected in `warnings`.
pub fn read_save(folder: &Path) -> Result<SaveWorld, ReadError> {
    if !folder.is_dir() {
        return Err(err(format!("{} is not a folder.", folder.display())));
    }
    let checkpoint = folder.join(CHECKPOINT_FILE);
    let sector = folder.join(SECTOR_FILE);
    if !checkpoint.is_file() {
        return Err(err(format!(
            "{} has no {CHECKPOINT_FILE}; choose the world's save folder.",
            folder.display()
        )));
    }
    if !sector.is_file() {
        let binary = folder.join(SECTOR_PROTOBUF_FILE).is_file();
        return Err(err(if binary {
            format!(
                "{} has only the binary sector ({SECTOR_PROTOBUF_FILE}). Heimdall reads the XML sector: load the world once in Space Engineers or the dedicated server and save it, which writes {SECTOR_FILE}.",
                folder.display()
            )
        } else {
            format!("{} has no {SECTOR_FILE}.", folder.display())
        }));
    }
    let mut world = SaveWorld {
        source: folder.display().to_string(),
        ..SaveWorld::default()
    };
    read_checkpoint(open_xml(&checkpoint)?, &mut world)
        .map_err(|e| err(format!("{}: {}", checkpoint.display(), e.0)))?;
    read_sector(open_xml(&sector)?, &mut world)
        .map_err(|e| err(format!("{}: {}", sector.display(), e.0)))?;
    // Stock scenarios store a localisation key such as `{LOCG:CustomWorld_X}`.
    if world.session_name.trim().is_empty() || world.session_name.starts_with("{LOC") {
        world.session_name = folder
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Imported world".into());
    }
    link_characters(&mut world);
    Ok(world)
}

/// Fills a world from in-memory XML (tests and tools).
pub fn read_save_text(checkpoint: &str, sector: &str) -> Result<SaveWorld, ReadError> {
    let mut world = SaveWorld {
        source: "<memory>".into(),
        ..SaveWorld::default()
    };
    read_checkpoint(checkpoint.as_bytes(), &mut world).map_err(|e| err(e.0))?;
    read_sector(sector.as_bytes(), &mut world).map_err(|e| err(e.0))?;
    link_characters(&mut world);
    Ok(world)
}

/// Gives each free-floating character its identity when the character entity
/// did not carry one, using `Identity.CharacterEntityId`.
fn link_characters(world: &mut SaveWorld) {
    for character in &mut world.characters {
        if character.identity_id.is_none()
            && let Some(identity) = world
                .identities
                .iter()
                .find(|identity| identity.character_entity_id == character.entity_id)
        {
            character.identity_id = Some(identity.identity_id);
            if character.name.is_empty() {
                character.name = identity.name.clone();
            }
        }
    }
}

fn parse_i64(text: &str) -> Option<i64> {
    text.trim().parse().ok()
}

fn parse_f64(text: &str) -> Option<f64> {
    text.trim().parse().ok()
}

// ---------------------------------------------------------------- checkpoint

fn read_checkpoint<R: BufRead>(input: R, world: &mut SaveWorld) -> Result<(), xml::XmlError> {
    let mut handler = CheckpointHandler {
        world,
        mod_item: None,
        identity: None,
        player: None,
        faction: None,
    };
    xml::walk(input, &mut handler)
}

struct CheckpointHandler<'w> {
    world: &'w mut SaveWorld,
    mod_item: Option<ModRef>,
    identity: Option<Identity>,
    player: Option<Player>,
    faction: Option<Faction>,
}

impl Handler for CheckpointHandler<'_> {
    fn start(&mut self, path: &[String], attrs: &Attrs<'_>) {
        let p: Vec<&str> = path.iter().map(String::as_str).collect();
        match p.as_slice() {
            ["MyObjectBuilder_Checkpoint", "Mods", "ModItem"] => {
                self.mod_item = Some(ModRef {
                    friendly_name: attrs.get("FriendlyName"),
                    ..ModRef::default()
                });
            }
            [
                "MyObjectBuilder_Checkpoint",
                "Identities",
                "MyObjectBuilder_Identity",
            ] => {
                self.identity = Some(Identity::default());
            }
            [
                "MyObjectBuilder_Checkpoint",
                "AllPlayersData",
                "dictionary",
                "item",
            ] => {
                self.player = Some(Player::default());
            }
            [
                "MyObjectBuilder_Checkpoint",
                "Factions",
                "Factions",
                "MyObjectBuilder_Faction",
            ] => {
                self.faction = Some(Faction::default());
            }
            _ => {}
        }
    }

    fn end(&mut self, path: &[String], text: &str) {
        let p: Vec<&str> = path.iter().map(String::as_str).collect();
        match p.as_slice() {
            ["MyObjectBuilder_Checkpoint", "SessionName"] => {
                self.world.session_name = text.trim().to_string();
            }
            ["MyObjectBuilder_Checkpoint", "AppVersion"] => {
                self.world.app_version = Some(text.trim().to_string());
            }
            ["MyObjectBuilder_Checkpoint", "Mods", "ModItem", field] => {
                if let Some(item) = &mut self.mod_item {
                    let value = Some(text.trim().to_string());
                    match *field {
                        "Name" => item.name = text.trim().to_string(),
                        "PublishedFileId" => item.published_file_id = value,
                        "PublishedServiceName" => item.service = value,
                        _ => {}
                    }
                }
            }
            ["MyObjectBuilder_Checkpoint", "Mods", "ModItem"] => {
                if let Some(item) = self.mod_item.take() {
                    self.world.mods.push(item);
                }
            }
            [
                "MyObjectBuilder_Checkpoint",
                "Identities",
                "MyObjectBuilder_Identity",
                field,
            ] => {
                if let Some(identity) = &mut self.identity {
                    match *field {
                        "IdentityId" => identity.identity_id = parse_i64(text).unwrap_or(0),
                        "DisplayName" => identity.name = text.trim().to_string(),
                        "CharacterEntityId" => {
                            identity.character_entity_id = parse_i64(text).unwrap_or(0)
                        }
                        _ => {}
                    }
                }
            }
            [
                "MyObjectBuilder_Checkpoint",
                "Identities",
                "MyObjectBuilder_Identity",
            ] => {
                if let Some(identity) = self.identity.take() {
                    self.world.identities.push(identity);
                }
            }
            [
                "MyObjectBuilder_Checkpoint",
                "AllPlayersData",
                "dictionary",
                "item",
                section,
                field,
            ] => {
                if let Some(player) = &mut self.player {
                    match (*section, *field) {
                        ("Key", "ClientId") => player.client_id = text.trim().to_string(),
                        ("Key", "SerialId") => player.serial_id = text.trim().parse().unwrap_or(0),
                        ("Value", "DisplayName") => player.name = text.trim().to_string(),
                        ("Value", "IdentityId") => {
                            player.identity_id = parse_i64(text).unwrap_or(0)
                        }
                        _ => {}
                    }
                }
            }
            [
                "MyObjectBuilder_Checkpoint",
                "AllPlayersData",
                "dictionary",
                "item",
            ] => {
                if let Some(player) = self.player.take() {
                    self.world.players.push(player);
                }
            }
            [
                "MyObjectBuilder_Checkpoint",
                "Factions",
                "Factions",
                "MyObjectBuilder_Faction",
                field,
            ] => {
                if let Some(faction) = &mut self.faction {
                    match *field {
                        "FactionId" => faction.faction_id = parse_i64(text).unwrap_or(0),
                        "Tag" => faction.tag = text.trim().to_string(),
                        "Name" => faction.name = text.trim().to_string(),
                        _ => {}
                    }
                }
            }
            [
                "MyObjectBuilder_Checkpoint",
                "Factions",
                "Factions",
                "MyObjectBuilder_Faction",
                "Members",
                "MyObjectBuilder_FactionMember",
                "PlayerId",
            ] => {
                if let (Some(faction), Some(id)) = (&mut self.faction, parse_i64(text)) {
                    faction.members.push(id);
                }
            }
            [
                "MyObjectBuilder_Checkpoint",
                "Factions",
                "Factions",
                "MyObjectBuilder_Faction",
                "Members",
                "MyObjectBuilder_FactionMember",
                flag @ ("IsLeader" | "IsFounder"),
            ] => {
                if let Some(faction) = &mut self.faction
                    && text.trim() == "true"
                    && let Some(member) = faction.members.last().copied()
                {
                    if *flag == "IsLeader" {
                        faction.leaders.push(member);
                    } else {
                        faction.founders.push(member);
                    }
                }
            }
            [
                "MyObjectBuilder_Checkpoint",
                "Factions",
                "Factions",
                "MyObjectBuilder_Faction",
            ] => {
                if let Some(faction) = self.faction.take() {
                    self.world.factions.push(faction);
                }
            }
            ["MyObjectBuilder_Checkpoint", "NonPlayerIdentities", "long"] => {
                if let Some(id) = parse_i64(text) {
                    self.world.npc_identities.push(id);
                }
            }
            _ => {}
        }
    }
}

// -------------------------------------------------------------------- sector

#[derive(Default)]
struct EntityDraft {
    kind: String,
    entity_id: i64,
    name: String,
    display_name: String,
    storage_name: String,
    generator: String,
    radius: Option<f64>,
    atmosphere_radius: Option<f64>,
    maximum_hill_radius: Option<f64>,
    owning_identity: Option<i64>,
    position: Option<[f64; 3]>,
    orientation: [f64; 4],
    grid: Grid,
}

#[derive(Default)]
struct BlockDraft {
    entity_id: i64,
    min: Option<[f64; 3]>,
    owner: Option<i64>,
    built_by: Option<i64>,
    top: Option<i64>,
    parent: Option<i64>,
    connected: Option<i64>,
    attached: Option<i64>,
    pilot: Option<Pilot>,
}

fn read_sector<R: BufRead>(input: R, world: &mut SaveWorld) -> Result<(), xml::XmlError> {
    let mut handler = SectorHandler {
        world,
        entity: None,
        block: None,
    };
    xml::walk(input, &mut handler)
}

struct SectorHandler<'w> {
    world: &'w mut SaveWorld,
    entity: Option<EntityDraft>,
    block: Option<BlockDraft>,
}

/// Entity path: MyObjectBuilder_Sector / SectorObjects / MyObjectBuilder_EntityBase.
fn entity_rel(path: &[String]) -> Option<&[String]> {
    if path.len() >= 3
        && path[0] == "MyObjectBuilder_Sector"
        && path[1] == "SectorObjects"
        && path[2] == "MyObjectBuilder_EntityBase"
    {
        Some(&path[3..])
    } else {
        None
    }
}

impl Handler for SectorHandler<'_> {
    fn start(&mut self, path: &[String], attrs: &Attrs<'_>) {
        let Some(rel) = entity_rel(path) else {
            return;
        };
        let rel: Vec<&str> = rel.iter().map(String::as_str).collect();
        match rel.as_slice() {
            [] => {
                let kind = attrs
                    .get("type")
                    .unwrap_or_default()
                    .trim_start_matches("MyObjectBuilder_")
                    .to_string();
                self.entity = Some(EntityDraft {
                    kind,
                    orientation: [0.0, 0.0, 0.0, 1.0],
                    grid: Grid {
                        cell_min: [i32::MAX; 3],
                        cell_max: [i32::MIN; 3],
                        orientation: [0.0, 0.0, 0.0, 1.0],
                        ..Grid::default()
                    },
                    ..EntityDraft::default()
                });
            }
            ["PositionAndOrientation", "Position"] => {
                if let Some(entity) = &mut self.entity {
                    entity.position = attrs.vector();
                }
            }
            ["CubeBlocks", _] => self.block = Some(BlockDraft::default()),
            ["CubeBlocks", _, "Min"] => {
                if let Some(block) = &mut self.block {
                    block.min = attrs.vector();
                }
            }
            ["CubeBlocks", _, "Pilot"] => {
                if let Some(block) = &mut self.block {
                    block.pilot = Some(Pilot::default());
                }
            }
            _ => {}
        }
    }

    fn end(&mut self, path: &[String], text: &str) {
        let Some(rel) = entity_rel(path) else {
            return;
        };
        let rel: Vec<&str> = rel.iter().map(String::as_str).collect();
        match rel.as_slice() {
            [] => {
                if let Some(entity) = self.entity.take() {
                    self.finish_entity(entity);
                }
            }
            [field] => {
                if let Some(entity) = &mut self.entity {
                    match *field {
                        "EntityId" => entity.entity_id = parse_i64(text).unwrap_or(0),
                        "Name" => entity.name = text.trim().to_string(),
                        "DisplayName" => entity.display_name = text.trim().to_string(),
                        "StorageName" => entity.storage_name = text.trim().to_string(),
                        "PlanetGenerator" => entity.generator = text.trim().to_string(),
                        "Radius" => entity.radius = parse_f64(text),
                        "AtmosphereRadius" => entity.atmosphere_radius = parse_f64(text),
                        "MaximumHillRadius" => entity.maximum_hill_radius = parse_f64(text),
                        "OwningPlayerIdentityId" => entity.owning_identity = parse_i64(text),
                        "GridSizeEnum" => {
                            entity.grid.size = if text.trim().eq_ignore_ascii_case("small") {
                                GridSize::Small
                            } else {
                                GridSize::Large
                            }
                        }
                        "IsStatic" => entity.grid.is_static = text.trim() == "true",
                        _ => {}
                    }
                }
            }
            ["PositionAndOrientation", "Orientation", axis] => {
                if let (Some(entity), Some(value)) = (&mut self.entity, parse_f64(text)) {
                    let index = match *axis {
                        "X" => 0,
                        "Y" => 1,
                        "Z" => 2,
                        "W" => 3,
                        _ => return,
                    };
                    entity.orientation[index] = value;
                }
            }
            ["CubeBlocks", _] => {
                if let (Some(entity), Some(block)) = (&mut self.entity, self.block.take()) {
                    add_block(&mut entity.grid, block);
                }
            }
            ["CubeBlocks", _, field] => {
                if let Some(block) = &mut self.block {
                    let id = parse_i64(text).filter(|id| *id != 0);
                    match *field {
                        "EntityId" => block.entity_id = id.unwrap_or(0),
                        "Owner" => block.owner = id,
                        "BuiltBy" => block.built_by = id,
                        "TopBlockId" => block.top = id,
                        "ParentEntityId" => block.parent = id,
                        "ConnectedEntityId" => block.connected = id,
                        "AttachedEntityId" => block.attached = id,
                        _ => {}
                    }
                }
            }
            ["CubeBlocks", _, "Pilot", field] => {
                if let Some(pilot) = self.block.as_mut().and_then(|b| b.pilot.as_mut()) {
                    match *field {
                        "EntityId" => pilot.entity_id = parse_i64(text).unwrap_or(0),
                        "DisplayName" => pilot.name = text.trim().to_string(),
                        "OwningPlayerIdentityId" => pilot.identity_id = parse_i64(text),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
}

fn add_block(grid: &mut Grid, block: BlockDraft) {
    grid.blocks += 1;
    if block.entity_id != 0 {
        grid.block_ids.push(block.entity_id);
    }
    let min = block.min.unwrap_or([0.0; 3]);
    for axis in 0..3 {
        let cell = min[axis] as i32;
        grid.cell_min[axis] = grid.cell_min[axis].min(cell);
        grid.cell_max[axis] = grid.cell_max[axis].max(cell);
        grid.cell_sum[axis] += min[axis];
    }
    if let Some(owner) = block.owner {
        *grid.owners.entry(owner).or_default() += 1;
    }
    if let Some(builder) = block.built_by {
        *grid.built_by.entry(builder).or_default() += 1;
    }
    let mut link = |kind, target: Option<i64>| {
        if let Some(target) = target {
            grid.links.push(Link {
                kind,
                from_block: block.entity_id,
                target,
            });
        }
    };
    link(LinkKind::Mechanical, block.top);
    link(LinkKind::Mechanical, block.parent);
    link(LinkKind::Connector, block.connected);
    link(LinkKind::LandingGear, block.attached);
    if let Some(mut pilot) = block.pilot {
        pilot.block = block.entity_id;
        grid.pilots.push(pilot);
    }
}

impl SectorHandler<'_> {
    fn finish_entity(&mut self, entity: EntityDraft) {
        let position = entity.position.unwrap_or([0.0; 3]);
        if entity.position.is_none() {
            self.world.warnings.push(format!(
                "{} {} has no position; it is placed at the origin.",
                entity.kind, entity.entity_id
            ));
        }
        match entity.kind.as_str() {
            "Planet" => {
                let radius = entity.radius.unwrap_or(0.0);
                let hill = entity
                    .maximum_hill_radius
                    .filter(|value| *value > 0.0)
                    .unwrap_or(radius * 1.12);
                let storage_size = planet_storage_size(hill);
                let half = storage_size / 2.0;
                let name = if entity.name.is_empty() {
                    entity.storage_name.clone()
                } else {
                    entity.name.clone()
                };
                self.world.planets.push(Planet {
                    entity_id: entity.entity_id,
                    seed: seed_from_storage(&entity.storage_name),
                    name,
                    generator: entity.generator,
                    storage_name: entity.storage_name,
                    corner: position,
                    center: position.map(|value| value + half),
                    radius,
                    atmosphere_radius: entity.atmosphere_radius,
                    maximum_hill_radius: entity.maximum_hill_radius,
                    storage_size,
                });
            }
            "VoxelMap" => self.world.voxel_maps.push(VoxelMap {
                entity_id: entity.entity_id,
                storage_name: entity.storage_name,
                position,
            }),
            "CubeGrid" => {
                let mut grid = entity.grid;
                grid.entity_id = entity.entity_id;
                grid.name = entity.display_name;
                grid.position = position;
                grid.orientation = entity.orientation;
                if grid.blocks == 0 {
                    grid.cell_min = [0; 3];
                    grid.cell_max = [0; 3];
                }
                for pilot in &grid.pilots {
                    self.world.characters.push(Character {
                        entity_id: pilot.entity_id,
                        name: pilot.name.clone(),
                        identity_id: pilot.identity_id,
                        position,
                        seated_on_grid: Some(grid.entity_id),
                    });
                }
                self.world.grids.push(grid);
            }
            "Character" => self.world.characters.push(Character {
                entity_id: entity.entity_id,
                name: entity.display_name,
                identity_id: entity.owning_identity,
                position,
                seated_on_grid: None,
            }),
            _ => self.world.other_entities.push(OtherEntity {
                entity_id: entity.entity_id,
                kind: entity.kind,
                position,
            }),
        }
    }
}
