//! Offline tests for the L6 world importer, plan proposal and split dry run.
//! Fixtures are small inline XML documents in the shape the game writes.

use heimdall_migrate::save::{self, GridSize};
use heimdall_migrate::{ProposeOptions, group_grids, propose, read_save, read_save_text, split};
use std::fmt::Write as _;
use std::io::Write as _;

const CHECKPOINT: &str = r#"<?xml version="1.0"?>
<MyObjectBuilder_Checkpoint xmlns:xsd="http://www.w3.org/2001/XMLSchema" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <SessionName>Two Planets &amp; Friends</SessionName>
  <AppVersion>1205026</AppVersion>
  <Mods>
    <ModItem FriendlyName="Better Stone">
      <Name>406244471.sbm</Name>
      <PublishedFileId>406244471</PublishedFileId>
      <PublishedServiceName>Steam</PublishedServiceName>
    </ModItem>
  </Mods>
  <Factions>
    <Factions>
      <MyObjectBuilder_Faction>
        <FactionId>900</FactionId>
        <Tag>ABC</Tag>
        <Name>Alpha</Name>
        <Members>
          <MyObjectBuilder_FactionMember><PlayerId>101</PlayerId><IsLeader>true</IsLeader></MyObjectBuilder_FactionMember>
          <MyObjectBuilder_FactionMember><PlayerId>102</PlayerId></MyObjectBuilder_FactionMember>
        </Members>
      </MyObjectBuilder_Faction>
    </Factions>
  </Factions>
  <Identities>
    <MyObjectBuilder_Identity><IdentityId>101</IdentityId><DisplayName>Ann</DisplayName><CharacterEntityId>5001</CharacterEntityId></MyObjectBuilder_Identity>
    <MyObjectBuilder_Identity><IdentityId>102</IdentityId><DisplayName>Bob</DisplayName><CharacterEntityId>0</CharacterEntityId></MyObjectBuilder_Identity>
    <MyObjectBuilder_Identity><IdentityId>103</IdentityId><DisplayName>Cy</DisplayName><CharacterEntityId>0</CharacterEntityId></MyObjectBuilder_Identity>
    <MyObjectBuilder_Identity><IdentityId>199</IdentityId><DisplayName>Pirates</DisplayName><CharacterEntityId>0</CharacterEntityId></MyObjectBuilder_Identity>
  </Identities>
  <AllPlayersData>
    <dictionary>
      <item>
        <Key xsi:type="PlayerId"><ClientId>76561190000000001</ClientId><SerialId>0</SerialId></Key>
        <Value xsi:type="MyObjectBuilder_Player"><DisplayName>Ann</DisplayName><IdentityId>101</IdentityId><Toolbar><Slots><Slot><Index>0</Index></Slot></Slots></Toolbar></Value>
      </item>
      <item>
        <Key xsi:type="PlayerId"><ClientId>76561190000000002</ClientId><SerialId>0</SerialId></Key>
        <Value xsi:type="MyObjectBuilder_Player"><DisplayName>Bob</DisplayName><IdentityId>102</IdentityId></Value>
      </item>
      <item>
        <Key xsi:type="PlayerId"><ClientId>76561190000000003</ClientId><SerialId>0</SerialId></Key>
        <Value xsi:type="MyObjectBuilder_Player"><DisplayName>Cy</DisplayName><IdentityId>103</IdentityId></Value>
      </item>
    </dictionary>
  </AllPlayersData>
  <NonPlayerIdentities><long>199</long></NonPlayerIdentities>
</MyObjectBuilder_Checkpoint>
"#;

fn planet(id: i64, name: &str, corner: f64, radius: f64, hill: f64, atmosphere: f64) -> String {
    format!(
        r#"    <MyObjectBuilder_EntityBase xsi:type="MyObjectBuilder_Planet">
      <EntityId>{id}</EntityId>
      <Name>{name}</Name>
      <PositionAndOrientation><Position x="{corner}" y="{corner}" z="{corner}" /><Orientation><X>0</X><Y>0</Y><Z>0</Z><W>1</W></Orientation></PositionAndOrientation>
      <StorageName>{name}-12345d{diameter}</StorageName>
      <Radius>{radius}</Radius>
      <AtmosphereRadius>{atmosphere}</AtmosphereRadius>
      <MaximumHillRadius>{hill}</MaximumHillRadius>
      <PlanetGenerator>{name}</PlanetGenerator>
    </MyObjectBuilder_EntityBase>
"#,
        diameter = radius * 2.0
    )
}

/// A planet whose centre is at `center` (storage is 2^k around the hills).
fn planet_at(
    id: i64,
    name: &str,
    center: [f64; 3],
    radius: f64,
    hill: f64,
    atmosphere: f64,
) -> String {
    let half = save::planet_storage_size(hill) / 2.0;
    planet(id, name, 0.0, radius, hill, atmosphere).replacen(
        r#"<Position x="0" y="0" z="0" />"#,
        &format!(
            r#"<Position x="{}" y="{}" z="{}" />"#,
            center[0] - half,
            center[1] - half,
            center[2] - half
        ),
        1,
    )
}

struct Block<'a> {
    kind: &'a str,
    id: i64,
    min: [i32; 3],
    owner: Option<i64>,
    extra: String,
}

fn block(id: i64, min: [i32; 3], owner: Option<i64>) -> Block<'static> {
    Block {
        kind: "CubeBlock",
        id,
        min,
        owner,
        extra: String::new(),
    }
}

fn grid(
    id: i64,
    name: &str,
    position: [f64; 3],
    is_static: bool,
    small: bool,
    blocks: &[Block<'_>],
) -> String {
    let mut text = String::new();
    for b in blocks {
        let owner = b
            .owner
            .map(|o| format!("<Owner>{o}</Owner><BuiltBy>{o}</BuiltBy>"))
            .unwrap_or_default();
        let _ = write!(
            text,
            r#"        <MyObjectBuilder_CubeBlock xsi:type="MyObjectBuilder_{kind}">
          <SubtypeName>X</SubtypeName>
          <EntityId>{id}</EntityId>
          <Min x="{x}" y="{y}" z="{z}" />
          {owner}
          <ComponentContainer><Components><ComponentData><Component xsi:type="MyObjectBuilder_Inventory"><Items><MyObjectBuilder_InventoryItem><EntityId>777</EntityId><Owner>55</Owner></MyObjectBuilder_InventoryItem></Items></Component></ComponentData></Components></ComponentContainer>
          {extra}
        </MyObjectBuilder_CubeBlock>
"#,
            kind = b.kind,
            id = b.id,
            x = b.min[0],
            y = b.min[1],
            z = b.min[2],
            extra = b.extra
        );
    }
    format!(
        r#"    <MyObjectBuilder_EntityBase xsi:type="MyObjectBuilder_CubeGrid">
      <EntityId>{id}</EntityId>
      <PositionAndOrientation><Position x="{px}" y="{py}" z="{pz}" /><Orientation><X>0</X><Y>0</Y><Z>0</Z><W>1</W></Orientation></PositionAndOrientation>
      <GridSizeEnum>{size}</GridSizeEnum>
      <CubeBlocks>
{text}      </CubeBlocks>
      <DisplayName>{name}</DisplayName>
      <IsStatic>{is_static}</IsStatic>
    </MyObjectBuilder_EntityBase>
"#,
        px = position[0],
        py = position[1],
        pz = position[2],
        size = if small { "Small" } else { "Large" },
    )
}

fn character(id: i64, name: &str, position: [f64; 3]) -> String {
    format!(
        r#"    <MyObjectBuilder_EntityBase xsi:type="MyObjectBuilder_Character">
      <EntityId>{id}</EntityId>
      <PositionAndOrientation><Position x="{}" y="{}" z="{}" /></PositionAndOrientation>
      <DisplayName>{name}</DisplayName>
    </MyObjectBuilder_EntityBase>
"#,
        position[0], position[1], position[2]
    )
}

fn sector(objects: &str) -> String {
    format!(
        r#"<?xml version="1.0"?>
<MyObjectBuilder_Sector xmlns:xsd="http://www.w3.org/2001/XMLSchema" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <Position><X>0</X><Y>0</Y><Z>0</Z></Position>
  <SectorObjects>
{objects}  </SectorObjects>
</MyObjectBuilder_Sector>
"#
    )
}

const EARTH: [f64; 3] = [0.0, 0.0, 0.0];
const MARS: [f64; 3] = [1_000_000.0, 0.0, 0.0];

/// Earth at the origin, Mars 1,000 km away, a base on each, a rotor ship on
/// Earth, a ship docked to the Mars base by connector, a seated pilot, a
/// free-floating player, an asteroid, a floating object, a straddler at the
/// edge of Earth's sector, and a drifting ship in open space.
fn two_planet_world() -> String {
    let mut objects = String::new();
    objects.push_str(&planet_at(
        1,
        "EarthLike",
        EARTH,
        60_000.0,
        67_200.0,
        105_000.0,
    ));
    objects.push_str(&planet_at(2, "Mars", MARS, 60_000.0, 67_200.0, 105_000.0));
    objects.push_str(
        r#"    <MyObjectBuilder_EntityBase xsi:type="MyObjectBuilder_VoxelMap">
      <EntityId>3</EntityId>
      <PositionAndOrientation><Position x="500000" y="0" z="0" /></PositionAndOrientation>
      <StorageName>Rock</StorageName>
    </MyObjectBuilder_EntityBase>
    <MyObjectBuilder_EntityBase xsi:type="MyObjectBuilder_FloatingObject">
      <EntityId>4</EntityId>
      <PositionAndOrientation><Position x="10" y="61000" z="0" /></PositionAndOrientation>
    </MyObjectBuilder_EntityBase>
"#,
    );
    // Earth base: static, 3 blocks owned by Ann (101), one with a seated pilot.
    let mut cockpit = block(1102, [0, 0, 1], Some(101));
    cockpit.kind = "Cockpit";
    cockpit.extra = r#"<Pilot><EntityId>5002</EntityId><DisplayName>Bob</DisplayName><OwningPlayerIdentityId>102</OwningPlayerIdentityId></Pilot>"#.into();
    objects.push_str(&grid(
        11,
        "Earth Base",
        [0.0, 61_000.0, 0.0],
        true,
        false,
        &[
            block(1101, [0, 0, 0], Some(101)),
            cockpit,
            block(1103, [0, 0, 2], Some(101)),
        ],
    ));
    // Rotor ship on Earth: stator on grid 12 (TopBlockId → 1301 on grid 13),
    // rotor head on grid 13 (ParentEntityId → 1201).
    let mut stator = block(1201, [0, 0, 0], Some(102));
    stator.kind = "MotorAdvancedStator";
    stator.extra = "<TopBlockId>1301</TopBlockId>".into();
    let mut head = block(1301, [0, 0, 0], Some(102));
    head.kind = "MotorAdvancedRotor";
    head.extra = "<ParentEntityId>1201</ParentEntityId>".into();
    objects.push_str(&grid(
        12,
        "Rover",
        [100.0, 61_000.0, 0.0],
        false,
        true,
        &[stator, block(1202, [1, 0, 0], Some(102))],
    ));
    objects.push_str(&grid(
        13,
        "Rover Arm",
        [101.0, 61_001.0, 0.0],
        false,
        true,
        &[head],
    ));
    // Mars base with a docked ship (connector each way) and a landing gear
    // locked to the planet (external, does not join anything).
    let mut port = block(1401, [0, 0, 0], Some(103));
    port.kind = "ShipConnector";
    port.extra = "<ConnectedEntityId>1501</ConnectedEntityId>".into();
    let mut gear = block(1402, [0, 1, 0], Some(103));
    gear.kind = "LandingGear";
    gear.extra = "<AttachedEntityId>2</AttachedEntityId>".into();
    objects.push_str(&grid(
        14,
        "Mars Base",
        [MARS[0], 61_000.0, 0.0],
        true,
        false,
        &[port, gear],
    ));
    let mut dock = block(1501, [0, 0, 0], Some(103));
    dock.kind = "ShipConnector";
    dock.extra = "<ConnectedEntityId>1401</ConnectedEntityId>".into();
    objects.push_str(&grid(
        15,
        "Hauler",
        [MARS[0] + 5.0, 61_000.0, 0.0],
        false,
        false,
        &[dock, block(1502, [0, 0, 1], None)],
    ));
    // A long station whose extent crosses Earth's sector boundary (115.5 km).
    let long: Vec<Block<'_>> = (0..40)
        .map(|i| block(1600 + i, [0, 0, i as i32], Some(101)))
        .collect();
    objects.push_str(&grid(
        16,
        "Ring",
        [0.0, 0.0, 115_470.0],
        false,
        false,
        &long,
    ));
    // Drifting in open space between the planets.
    objects.push_str(&grid(
        17,
        "Drifter",
        [400_000.0, 0.0, 0.0],
        false,
        true,
        &[block(1701, [0, 0, 0], None)],
    ));
    objects.push_str(&character(5001, "Ann", [MARS[0], 61_010.0, 0.0]));
    sector(&objects)
}

fn plan_text(world: &heimdall_migrate::SaveWorld) -> String {
    let grouping = group_grids(world);
    let proposal = propose(world, &grouping, &ProposeOptions::default());
    serde_json::to_string_pretty(&proposal.plan).unwrap()
}

#[test]
fn reads_checkpoint_identities_players_factions_and_mods() {
    let world = read_save_text(CHECKPOINT, &sector("")).unwrap();
    assert_eq!(world.session_name, "Two Planets & Friends");
    assert_eq!(world.app_version.as_deref(), Some("1205026"));
    assert_eq!(world.mods.len(), 1);
    assert_eq!(
        world.mods[0].published_file_id.as_deref(),
        Some("406244471")
    );
    assert_eq!(world.mods[0].friendly_name.as_deref(), Some("Better Stone"));
    assert_eq!(world.identities.len(), 4);
    assert_eq!(world.players.len(), 3);
    assert_eq!(world.players[0].client_id, "76561190000000001");
    assert_eq!(world.players[0].identity_id, 101);
    assert_eq!(world.factions.len(), 1);
    assert_eq!(world.factions[0].tag, "ABC");
    assert_eq!(world.factions[0].members, vec![101, 102]);
    assert_eq!(world.npc_identities, vec![199]);
}

#[test]
fn reads_planets_with_derived_centres_and_seeds() {
    let world = read_save_text(CHECKPOINT, &two_planet_world()).unwrap();
    assert_eq!(world.planets.len(), 2);
    let earth = &world.planets[0];
    assert_eq!(earth.storage_size, 262_144.0);
    assert_eq!(earth.corner, [-131_072.0; 3]);
    assert_eq!(earth.center, EARTH);
    assert_eq!(earth.seed, Some(12345));
    assert_eq!(world.planets[1].center, MARS);
    assert_eq!(world.voxel_maps.len(), 1);
    assert_eq!(world.other_entities.len(), 1);
    assert_eq!(world.other_entities[0].kind, "FloatingObject");
}

#[test]
fn stock_planet_storage_sizes_match_the_game() {
    // Star System: EarthLike corner -131072 → centre 0; Moon hill 9785 → 32768.
    assert_eq!(save::planet_storage_size(67_200.0), 262_144.0);
    assert_eq!(save::planet_storage_size(9_785.0), 32_768.0);
    assert_eq!(
        save::seed_from_storage("EarthLike-1779144428d120000"),
        Some(1_779_144_428)
    );
    assert_eq!(
        save::seed_from_storage("Mars-12345d120000-0-1-0-0"),
        Some(12345)
    );
    assert_eq!(save::seed_from_storage("BaseAsteroid"), None);
}

#[test]
fn reads_grids_blocks_owners_links_and_ignores_nested_inventory_fields() {
    let world = read_save_text(CHECKPOINT, &two_planet_world()).unwrap();
    assert_eq!(world.grids.len(), 7);
    let base = &world.grids[0];
    assert_eq!(base.name, "Earth Base");
    assert!(base.is_static);
    assert_eq!(base.size, GridSize::Large);
    assert_eq!(base.blocks, 3);
    // Inventory items carry their own EntityId/Owner; they must not count.
    assert_eq!(base.owners.get(&101), Some(&3));
    assert_eq!(base.owners.get(&55), None);
    assert_eq!(base.block_ids, vec![1101, 1102, 1103]);
    assert_eq!(base.pilots.len(), 1);
    let rover = &world.grids[1];
    assert_eq!(rover.size, GridSize::Small);
    assert_eq!(rover.links.len(), 1);
    assert_eq!(rover.links[0].target, 1301);
    assert_eq!(world.total_blocks(), 3 + 2 + 1 + 2 + 2 + 40 + 1);
}

#[test]
fn characters_include_seated_pilots_and_link_identities() {
    let world = read_save_text(CHECKPOINT, &two_planet_world()).unwrap();
    assert_eq!(world.characters.len(), 2);
    let pilot = world
        .characters
        .iter()
        .find(|c| c.entity_id == 5002)
        .unwrap();
    assert_eq!(pilot.seated_on_grid, Some(11));
    assert_eq!(pilot.identity_id, Some(102));
    let free = world
        .characters
        .iter()
        .find(|c| c.entity_id == 5001)
        .unwrap();
    // Linked through Identity.CharacterEntityId.
    assert_eq!(free.identity_id, Some(101));
    assert_eq!(free.seated_on_grid, None);
}

#[test]
fn groups_join_rotors_and_connectors_but_not_planet_landing_gear() {
    let world = read_save_text(CHECKPOINT, &two_planet_world()).unwrap();
    let grouping = group_grids(&world);
    let keys: Vec<Vec<i64>> = grouping.groups.iter().map(|g| g.grid_ids.clone()).collect();
    assert_eq!(
        keys,
        vec![vec![11], vec![12, 13], vec![14, 15], vec![16], vec![17]]
    );
    let docked = &grouping.groups[2];
    assert!(
        docked.is_static,
        "a ship docked to a static base is anchored"
    );
    // Anchor is the static base, not the block centre of base + ship.
    assert_eq!(docked.anchor, world.grids[3].block_centroid());
    assert_eq!(
        grouping.external_links, 1,
        "landing gear locked to the planet"
    );
}

#[test]
fn grid_rotation_moves_blocks_into_world_space() {
    // 90° about Y: local +Z goes to world +X.
    let q = [
        0.0,
        std::f64::consts::FRAC_1_SQRT_2,
        0.0,
        std::f64::consts::FRAC_1_SQRT_2,
    ];
    let v = save::rotate(q, [0.0, 0.0, 10.0]);
    assert!((v[0] - 10.0).abs() < 1e-9 && v[1].abs() < 1e-9 && v[2].abs() < 1e-9);
    // A zero quaternion is treated as identity, not NaN.
    assert_eq!(save::rotate([0.0; 4], [1.0, 2.0, 3.0]), [1.0, 2.0, 3.0]);
}

#[test]
fn proposal_compiles_with_one_sector_per_planet_plus_space_and_general() {
    let world = read_save_text(CHECKPOINT, &two_planet_world()).unwrap();
    let text = plan_text(&world);
    let compiled = heimdall_sector::compile_json(&text, 1).expect("the proposal compiles");
    let map = compiled.map;
    let ids: Vec<&str> = map.sectors.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids, vec!["sector-earthlike", "sector-mars", "space"]);
    assert_eq!(map.general_sector.as_ref().unwrap().id, "general");
    assert_eq!(map.root_node, "node-space");
    assert_eq!(map.nodes.len(), 3);
    let earth = map.sector("sector-earthlike").unwrap();
    assert_eq!(earth.owner, "node-earthlike");
    assert_eq!(earth.parent.as_deref(), Some("space"));
    // Atmosphere 105 km + 10 % margin.
    assert!(
        matches!(earth.shape, heimdall_sector::Shape::Sphere { radius } if (radius - 115_500.0).abs() < 1.0)
    );
    assert!(compiled.warnings.is_empty(), "{:?}", compiled.warnings);
    let plan: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(plan["world"]["name"], "Two Planets & Friends");
    assert_eq!(plan["migration"]["grids"], 7);
    assert_eq!(plan["universe"]["bodies"][0]["definition"], "EarthLike");
    assert_eq!(plan["universe"]["bodies"][0]["seed"], 12345);
}

#[test]
fn close_moon_shrinks_neighbouring_sectors_and_too_close_bodies_merge() {
    // Moon 130 km from Earth: desired 115.5 + 18.3 > 127.4 → shrink, still compiles.
    let mut objects = planet_at(1, "EarthLike", EARTH, 60_000.0, 67_200.0, 105_000.0);
    objects.push_str(&planet_at(
        2,
        "Moon",
        [130_000.0, 0.0, 0.0],
        9_500.0,
        9_785.0,
        16_625.0,
    ));
    let world = read_save_text(CHECKPOINT, &sector(&objects)).unwrap();
    let grouping = group_grids(&world);
    let proposal = propose(&world, &grouping, &ProposeOptions::default());
    assert!(
        proposal.notes.iter().any(|n| n.contains("shrunk")),
        "{:?}",
        proposal.notes
    );
    let text = serde_json::to_string(&proposal.plan).unwrap();
    let map = heimdall_sector::compile_json(&text, 1)
        .expect("shrunk plan compiles")
        .map;
    assert_eq!(map.sectors.len(), 3);
    assert_eq!(
        map.sector("sector-moon").unwrap().role,
        heimdall_sector::SectorRole::Moon
    );

    // Moon 80 km from Earth: terrain floors (67.9 + 9.9) leave no gap → merge.
    let mut objects = planet_at(1, "EarthLike", EARTH, 60_000.0, 67_200.0, 105_000.0);
    objects.push_str(&planet_at(
        2,
        "Moon",
        [79_000.0, 0.0, 0.0],
        9_500.0,
        9_785.0,
        16_625.0,
    ));
    let world = read_save_text(CHECKPOINT, &sector(&objects)).unwrap();
    let proposal = propose(&world, &group_grids(&world), &ProposeOptions::default());
    assert!(
        proposal
            .notes
            .iter()
            .any(|n| n.contains("share one sector")),
        "{:?}",
        proposal.notes
    );
    let text = serde_json::to_string(&proposal.plan).unwrap();
    let map = heimdall_sector::compile_json(&text, 1)
        .expect("merged plan compiles")
        .map;
    assert_eq!(map.sectors.len(), 2);
    assert_eq!(
        map.sector("sector-earthlike").unwrap().name,
        "EarthLike + Moon"
    );
}

#[test]
fn split_assigns_every_group_once_and_reconciles() {
    let world = read_save_text(CHECKPOINT, &two_planet_world()).unwrap();
    let grouping = group_grids(&world);
    let map = heimdall_sector::compile_json(&plan_text(&world), 1)
        .unwrap()
        .map;
    let report = split(&world, &grouping, &map);
    let by_id = |id: &str| report.sectors.iter().find(|s| s.sector_id == id).unwrap();
    let earth = by_id("sector-earthlike");
    let earth_groups: Vec<i64> = earth.groups.iter().map(|g| g.key).collect();
    assert_eq!(earth_groups, vec![11, 12]);
    assert_eq!(earth.blocks, 3 + 2 + 1);
    let mars = by_id("sector-mars");
    assert_eq!(mars.groups.len(), 1);
    assert_eq!(mars.grid_count, 2, "the docked hauler stays with its base");
    let space = by_id("space");
    let space_groups: Vec<i64> = space.groups.iter().map(|g| g.key).collect();
    assert_eq!(space_groups, vec![16, 17]);
    // Characters: the seated pilot goes with its base; Ann stands on Mars.
    assert_eq!(earth.characters.len(), 1);
    assert_eq!(earth.characters[0].entity_id, 5002);
    assert_eq!(mars.characters.len(), 1);
    assert!(mars.characters[0].is_player);
    assert_eq!(earth.other_entities.get("FloatingObject"), Some(&1));
    assert_eq!(space.voxel_maps, 1);
    // Owners per sector, by block count.
    assert_eq!(earth.owners[0].name, "Ann");
    assert_eq!(earth.owners[0].blocks, 3);
    // Cy has no character entity.
    assert_eq!(report.players_without_body.len(), 1);
    assert_eq!(report.players_without_body[0].name, "Cy");
    assert_eq!(report.registry_seed.factions, 1);
    assert_eq!(report.registry_seed.faction_members, 2);

    let r = &report.reconciliation;
    assert!(r.balanced, "{r:?}");
    assert_eq!((r.assigned_grids, r.source_grids), (7, 7));
    assert_eq!((r.assigned_groups, r.source_groups), (5, 5));
    assert_eq!(r.assigned_blocks, world.total_blocks());
    assert_eq!(r.placed_characters, 2);
}

#[test]
fn split_flags_boundary_straddlers() {
    let world = read_save_text(CHECKPOINT, &two_planet_world()).unwrap();
    let grouping = group_grids(&world);
    let map = heimdall_sector::compile_json(&plan_text(&world), 1)
        .unwrap()
        .map;
    let report = split(&world, &grouping, &map);
    assert_eq!(report.straddlers.len(), 1);
    let ring = &report.straddlers[0];
    assert_eq!(ring.key, 16);
    assert_eq!(ring.crosses, vec!["sector-earthlike".to_string()]);
    assert_eq!(ring.assigned_sector, "space");
    let table = heimdall_migrate::render_table(&report);
    assert!(table.contains("Boundary straddlers (owner decides)"));
    assert!(table.contains("BALANCED"));
}

#[test]
fn without_a_general_sector_far_grids_are_unassigned_and_the_split_does_not_balance() {
    let world = read_save_text(CHECKPOINT, &two_planet_world()).unwrap();
    let grouping = group_grids(&world);
    let mut plan: serde_json::Value = serde_json::from_str(&plan_text(&world)).unwrap();
    // Owner shrinks space to just Earth's neighbourhood and drops General.
    let universe = plan["universe"].as_object_mut().unwrap();
    universe.remove("generalSector");
    let sectors = universe["sectors"].as_array_mut().unwrap();
    sectors.retain(|s| s["id"] != "sector-mars");
    sectors[0]["position"] = serde_json::json!([0.0, 0.0, 0.0]);
    sectors[0]["radius"] = serde_json::json!(200.0);
    let map = heimdall_sector::compile_json(&plan.to_string(), 1)
        .unwrap()
        .map;
    let report = split(&world, &grouping, &map);
    let r = &report.reconciliation;
    assert!(!r.balanced);
    // Mars base+hauler (2 grids) and the drifter are outside every sector.
    assert_eq!(r.unassigned_grids, 3);
    assert_eq!(r.assigned_grids, 7, "still listed, never silently dropped");
    assert!(r.never_assigned.is_empty());
    assert_eq!(report.outside_bounded_sectors, vec![14, 17]);
}

#[test]
fn general_sector_keeps_grids_outside_bounded_sectors() {
    let world = read_save_text(CHECKPOINT, &two_planet_world()).unwrap();
    let grouping = group_grids(&world);
    let mut plan: serde_json::Value = serde_json::from_str(&plan_text(&world)).unwrap();
    let sectors = plan["universe"]["sectors"].as_array_mut().unwrap();
    sectors.retain(|s| s["id"] != "sector-mars");
    sectors[0]["position"] = serde_json::json!([0.0, 0.0, 0.0]);
    sectors[0]["radius"] = serde_json::json!(200.0);
    let map = heimdall_sector::compile_json(&plan.to_string(), 1)
        .unwrap()
        .map;
    let report = split(&world, &grouping, &map);
    assert!(report.reconciliation.balanced);
    let general = report.sectors.iter().find(|s| s.general).unwrap();
    assert_eq!(general.grid_count, 3);
    assert_eq!(report.outside_bounded_sectors, vec![14, 17]);
}

#[test]
fn duplicate_grid_ids_in_the_source_block_the_split() {
    let mut objects = planet_at(1, "EarthLike", EARTH, 60_000.0, 67_200.0, 105_000.0);
    objects.push_str(&grid(
        20,
        "A",
        [0.0, 61_000.0, 0.0],
        false,
        false,
        &[block(2001, [0, 0, 0], None)],
    ));
    objects.push_str(&grid(
        20,
        "A copy",
        [0.0, 61_100.0, 0.0],
        false,
        false,
        &[block(2002, [0, 0, 0], None)],
    ));
    let world = read_save_text(CHECKPOINT, &sector(&objects)).unwrap();
    let grouping = group_grids(&world);
    let map = heimdall_sector::compile_json(&plan_text(&world), 1)
        .unwrap()
        .map;
    let report = split(&world, &grouping, &map);
    assert!(!report.reconciliation.balanced);
    assert_eq!(report.reconciliation.duplicate_source_ids, vec![20]);
    assert!(report.reconciliation.assigned_more_than_once.is_empty());
}

#[test]
fn ids_are_written_as_strings_in_json() {
    let world = read_save_text(CHECKPOINT, &two_planet_world()).unwrap();
    let grouping = group_grids(&world);
    let map = heimdall_sector::compile_json(&plan_text(&world), 1)
        .unwrap()
        .map;
    let value = serde_json::to_value(split(&world, &grouping, &map)).unwrap();
    let group = &value["sectors"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["sectorId"] == "sector-mars")
        .unwrap()["groups"][0];
    assert_eq!(group["key"], "14");
    assert_eq!(group["gridIds"], serde_json::json!(["14", "15"]));
}

fn temp_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("heimdall-l6-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn reads_a_folder_including_gzip_compressed_files() {
    let dir = temp_dir("gzip");
    std::fs::write(dir.join(save::CHECKPOINT_FILE), CHECKPOINT).unwrap();
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(two_planet_world().as_bytes()).unwrap();
    std::fs::write(dir.join(save::SECTOR_FILE), encoder.finish().unwrap()).unwrap();
    let world = read_save(&dir).unwrap();
    assert_eq!(world.grids.len(), 7);
    assert_eq!(world.planets.len(), 2);
    let editor = heimdall_migrate::import_for_editor(&dir).unwrap();
    assert!(editor.summary.contains("2 planets/moons"));
    assert!(heimdall_sector::compile_json(&editor.plan_json, 1).is_ok());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_binary_only_sector_is_refused_with_a_clear_reason() {
    let dir = temp_dir("pb");
    std::fs::write(dir.join(save::CHECKPOINT_FILE), CHECKPOINT).unwrap();
    std::fs::write(dir.join(save::SECTOR_PROTOBUF_FILE), [0u8, 1, 2]).unwrap();
    let error = read_save(&dir).unwrap_err();
    assert!(
        error.message.contains("only the binary sector"),
        "{}",
        error.message
    );
    let error = read_save(&dir.join("missing")).unwrap_err();
    assert!(error.message.contains("is not a folder"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn malformed_xml_is_an_error_not_a_partial_world() {
    let broken = two_planet_world().replace("</SectorObjects>", "");
    assert!(read_save_text(CHECKPOINT, &broken).is_err());
}

/// Lab check against copied stock worlds. Set `HEIMDALL_L6_WORLDS` to a
/// folder holding copies (never the Keen install) to run it.
#[test]
fn lab_copied_stock_worlds_import_and_reconcile() {
    let Ok(root) = std::env::var("HEIMDALL_L6_WORLDS") else {
        return;
    };
    for name in ["Star System", "Composite Star System"] {
        let folder = std::path::Path::new(&root).join(name);
        if !folder.is_dir() {
            continue;
        }
        let world = read_save(&folder).unwrap();
        assert_eq!(world.planets.len(), 8, "{name}");
        let grouping = group_grids(&world);
        let map = heimdall_sector::compile_json(&plan_text(&world), 1)
            .unwrap()
            .map;
        assert_eq!(map.sectors.len(), 9, "{name}: 8 planet sectors + space");
        let report = split(&world, &grouping, &map);
        assert!(
            report.reconciliation.balanced,
            "{name}: {:?}",
            report.reconciliation
        );
    }
}

/// The two-planet sector with only the listed grids kept, as a node's copy
/// looks after archive-first removal.
fn keep_grids(sector_xml: &str, keep: &[i64]) -> String {
    let marker = "    <MyObjectBuilder_EntityBase";
    let mut parts = sector_xml.split(marker);
    let mut out = parts.next().unwrap().to_string();
    for part in parts {
        let is_grid = part.starts_with(r#" xsi:type="MyObjectBuilder_CubeGrid""#);
        let id: i64 = part
            .split("<EntityId>")
            .nth(1)
            .and_then(|rest| rest.split('<').next())
            .and_then(|id| id.parse().ok())
            .unwrap_or(0);
        if !is_grid || keep.contains(&id) {
            out.push_str(marker);
            out.push_str(part);
        } else {
            // Keep the closing tags of SectorObjects/Sector that follow the
            // last entity.
            if let Some(tail) = part.split("    </MyObjectBuilder_EntityBase>\n").nth(1) {
                out.push_str(tail);
            }
        }
    }
    out
}

#[test]
fn recount_matches_a_correctly_split_copy_and_catches_mistakes() {
    let source_xml = two_planet_world();
    let original = read_save_text(CHECKPOINT, &source_xml).unwrap();
    let map = heimdall_sector::compile_json(&plan_text(&original), 1)
        .unwrap()
        .map;

    // Mars node keeps the Mars base and its docked hauler.
    let copy = read_save_text(CHECKPOINT, &keep_grids(&source_xml, &[14, 15])).unwrap();
    assert_eq!(copy.grids.len(), 2);
    let result = heimdall_migrate::recount(
        &original,
        &copy,
        &map,
        &heimdall_migrate::Decisions::new(),
        "node-mars",
    );
    assert!(result.ok, "{result:?}");
    assert_eq!(result.sectors, vec!["sector-mars".to_string()]);
    assert_eq!((result.present_grids, result.expected_grids), (2, 2));

    // Space node owns space and General: the ring and the drifter.
    let copy = read_save_text(CHECKPOINT, &keep_grids(&source_xml, &[16, 17])).unwrap();
    let result = heimdall_migrate::recount(
        &original,
        &copy,
        &map,
        &heimdall_migrate::Decisions::new(),
        "node-space",
    );
    assert!(result.ok, "{result:?}");
    assert_eq!(
        result.sectors,
        vec!["general".to_string(), "space".to_string()]
    );

    // A removal that took the docked hauler too: data loss.
    let copy = read_save_text(CHECKPOINT, &keep_grids(&source_xml, &[14])).unwrap();
    let result = heimdall_migrate::recount(
        &original,
        &copy,
        &map,
        &heimdall_migrate::Decisions::new(),
        "node-mars",
    );
    assert!(!result.ok);
    assert_eq!(result.missing, vec![15]);

    // A grid of another sector left behind: a duplicate in the cluster.
    let copy = read_save_text(CHECKPOINT, &keep_grids(&source_xml, &[14, 15, 17])).unwrap();
    let result = heimdall_migrate::recount(
        &original,
        &copy,
        &map,
        &heimdall_migrate::Decisions::new(),
        "node-mars",
    );
    assert!(!result.ok);
    assert_eq!(result.unexpected, vec![17]);

    // A changed block count on a kept grid.
    let damaged = keep_grids(&source_xml, &[14, 15]);
    let mut copy = read_save_text(CHECKPOINT, &damaged).unwrap();
    copy.grids
        .iter_mut()
        .find(|g| g.entity_id == 15)
        .unwrap()
        .blocks = 1;
    let result = heimdall_migrate::recount(
        &original,
        &copy,
        &map,
        &heimdall_migrate::Decisions::new(),
        "node-mars",
    );
    assert!(!result.ok);
    assert_eq!(result.block_mismatches.len(), 1);

    // An unknown node owns nothing and never "matches".
    let result = heimdall_migrate::recount(
        &original,
        &copy,
        &map,
        &heimdall_migrate::Decisions::new(),
        "node-nowhere",
    );
    assert!(!result.ok);
}

#[test]
fn straddler_decisions_live_in_the_plan_and_gate_execution() {
    let world = read_save_text(CHECKPOINT, &two_planet_world()).unwrap();
    let grouping = group_grids(&world);
    let mut plan: serde_json::Value = serde_json::from_str(&plan_text(&world)).unwrap();

    // Undecided: balanced, but not ready.
    let loaded = heimdall_migrate::load_plan_text(&plan.to_string()).unwrap();
    assert!(loaded.decisions.is_empty());
    let report = heimdall_migrate::split_with(&world, &grouping, &loaded.map, &loaded.decisions);
    assert!(report.reconciliation.balanced);
    assert_eq!(report.undecided_straddlers, vec![16]);
    assert!(!report.ready_to_execute);
    assert!(heimdall_migrate::render_table(&report).contains("UNDECIDED"));

    // Assign the ring to Earth: it moves there and the plan is ready.
    heimdall_migrate::set_decision(
        &mut plan,
        16,
        &heimdall_migrate::Decision::Assign("sector-earthlike".into()),
    );
    assert_eq!(
        plan["migration"]["straddlers"]["16"],
        serde_json::json!({ "decision": "assign", "sector": "sector-earthlike" })
    );
    let loaded = heimdall_migrate::load_plan_text(&plan.to_string()).unwrap();
    let report = heimdall_migrate::split_with(&world, &grouping, &loaded.map, &loaded.decisions);
    assert!(report.ready_to_execute, "{:?}", report.invalid_decisions);
    let earth = report
        .sectors
        .iter()
        .find(|s| s.sector_id == "sector-earthlike")
        .unwrap();
    assert!(earth.groups.iter().any(|g| g.key == 16));
    assert_eq!(
        report.straddlers[0].decision.as_deref(),
        Some("assign sector-earthlike")
    );
    assert!(report.reconciliation.balanced);

    // Keep in General instead.
    heimdall_migrate::set_decision(&mut plan, 16, &heimdall_migrate::Decision::General);
    let loaded = heimdall_migrate::load_plan_text(&plan.to_string()).unwrap();
    let report = heimdall_migrate::split_with(&world, &grouping, &loaded.map, &loaded.decisions);
    assert!(report.ready_to_execute);
    let general = report.sectors.iter().find(|s| s.general).unwrap();
    assert!(general.groups.iter().any(|g| g.key == 16));

    // An unknown sector or group is invalid, and not ready.
    heimdall_migrate::set_decision(
        &mut plan,
        16,
        &heimdall_migrate::Decision::Assign("nowhere".into()),
    );
    heimdall_migrate::set_decision(&mut plan, 999, &heimdall_migrate::Decision::General);
    let loaded = heimdall_migrate::load_plan_text(&plan.to_string()).unwrap();
    let report = heimdall_migrate::split_with(&world, &grouping, &loaded.map, &loaded.decisions);
    assert!(!report.ready_to_execute);
    assert_eq!(
        report.invalid_decisions.len(),
        2,
        "{:?}",
        report.invalid_decisions
    );
    assert_eq!(report.undecided_straddlers, vec![16]);

    // A malformed decision is a plan error.
    plan["migration"]["straddlers"]["16"] = serde_json::json!({ "decision": "maybe" });
    assert!(heimdall_migrate::load_plan_text(&plan.to_string()).is_err());
}

#[test]
fn recount_follows_the_owners_decisions() {
    let source_xml = two_planet_world();
    let original = read_save_text(CHECKPOINT, &source_xml).unwrap();
    let mut plan: serde_json::Value = serde_json::from_str(&plan_text(&original)).unwrap();
    heimdall_migrate::set_decision(
        &mut plan,
        16,
        &heimdall_migrate::Decision::Assign("sector-earthlike".into()),
    );
    let loaded = heimdall_migrate::load_plan_text(&plan.to_string()).unwrap();
    let copy = read_save_text(CHECKPOINT, &keep_grids(&source_xml, &[11, 12, 13, 16])).unwrap();
    let result = heimdall_migrate::recount(
        &original,
        &copy,
        &loaded.map,
        &loaded.decisions,
        "node-earthlike",
    );
    assert!(result.ok, "{result:?}");
}

// ------------------------------------------------------------------ slice B

use heimdall_migrate::lab::{self, Stage};

fn decided_plan(world: &heimdall_migrate::SaveWorld) -> heimdall_migrate::LoadedPlan {
    let mut plan: serde_json::Value = serde_json::from_str(&plan_text(world)).unwrap();
    heimdall_migrate::set_decision(&mut plan, 16, &heimdall_migrate::Decision::General);
    heimdall_migrate::load_plan_text(&plan.to_string()).unwrap()
}

/// A Backup census receipt for the given groups of the fixture world, as the
/// plugin writes it (structure digests are stand-ins keyed by group).
fn census_receipt(world: &heimdall_migrate::SaveWorld, keep: Option<&[i64]>) -> serde_json::Value {
    let grouping = group_grids(world);
    let groups: Vec<serde_json::Value> = grouping
        .groups
        .iter()
        .filter(|g| keep.is_none_or(|keep| keep.contains(&g.key)))
        .map(|g| {
            let members: Vec<serde_json::Value> = g
                .members
                .iter()
                .map(|i| {
                    let grid = &world.grids[*i];
                    serde_json::json!({"entityId": grid.entity_id.to_string(), "name": grid.name, "blocks": grid.blocks, "static": grid.is_static})
                })
                .collect();
            serde_json::json!({"rootEntityId": g.key.to_string(), "members": members, "blocks": g.blocks, "structure": format!("s-{}", g.key), "occupied": false})
        })
        .collect();
    serde_json::json!({"schema": "heimdall.backup.receipt/1", "failure": null, "results": [{"op": "census", "outcome": "ok", "groups": groups}]})
}

#[test]
fn execution_refuses_an_undecided_plan_and_shares_cover_every_group_once() {
    let world = read_save_text(CHECKPOINT, &two_planet_world()).unwrap();
    let undecided = heimdall_migrate::load_plan_text(&plan_text(&world)).unwrap();
    let error = lab::ready_split(&world, &undecided.map, &undecided.decisions).unwrap_err();
    assert!(error.contains("straddler"), "{error}");

    let plan = decided_plan(&world);
    let report = lab::ready_split(&world, &plan.map, &plan.decisions).unwrap();
    let nodes = lab::nodes(&report);
    assert_eq!(nodes, vec!["node-earthlike", "node-mars", "node-space"]);
    let mut kept = std::collections::BTreeMap::new();
    for node in &nodes {
        let share = lab::node_share(&report, node);
        assert_eq!(share.keep.len() + share.foreign.len(), 5);
        for key in share.keep.keys() {
            *kept.entry(*key).or_insert(0) += 1;
        }
    }
    assert_eq!(kept.len(), 5);
    assert!(kept.values().all(|count| *count == 1), "{kept:?}");
}

#[test]
fn command_files_follow_the_archive_first_sequence() {
    let world = read_save_text(CHECKPOINT, &two_planet_world()).unwrap();
    let plan = decided_plan(&world);
    let report = lab::ready_split(&world, &plan.map, &plan.decisions).unwrap();
    let mars = lab::node_share(&report, "node-mars");
    assert_eq!(mars.keep.keys().copied().collect::<Vec<_>>(), vec![14]);
    let census = lab::commands(&mars, Stage::Census);
    assert_eq!(census["commands"][0]["op"], "census");
    assert_eq!(census["commands"][0]["linkType"], "Physical");
    let capture = lab::commands(&mars, Stage::Capture);
    let ops: Vec<&str> = capture["commands"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["op"].as_str().unwrap())
        .collect();
    assert_eq!(ops.len(), 8, "capture + verify for 4 foreign groups");
    assert_eq!(&ops[..2], &["capture", "verify-archive"]);
    assert_eq!(capture["commands"][0]["entityId"], "11");
    assert_eq!(capture["commands"][0]["archiveId"], "mig-node-mars-11");
    let remove = lab::commands(&mars, Stage::Remove);
    let list = remove["commands"].as_array().unwrap();
    assert_eq!(list.len(), 6, "census, 4 removes, save");
    assert_eq!(list[0]["op"], "census");
    assert_eq!(list[1]["op"], "remove");
    assert_eq!(list[5]["op"], "save");
    let restore = lab::commands(&mars, Stage::Restore);
    assert_eq!(restore["commands"][0]["placement"], "original");
    assert_eq!(restore["commands"][0]["requestId"], "rb-node-mars-11");
    // Archive IDs fit Backup's ^[a-z0-9][a-z0-9-]{0,63}$.
    let id = lab::archive_id("Node_With CAPS and a very long name indeed", i64::MAX);
    assert!(
        id.len() <= 64
            && id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
        "{id}"
    );
}

#[test]
fn receipt_checks_pass_on_a_clean_run_and_catch_each_failure() {
    let world = read_save_text(CHECKPOINT, &two_planet_world()).unwrap();
    let plan = decided_plan(&world);
    let report = lab::ready_split(&world, &plan.map, &plan.decisions).unwrap();
    let mars = lab::node_share(&report, "node-mars");

    // 1. Census of the untouched copy.
    let census = census_receipt(&world, None);
    assert!(lab::check_census(&world, "node-mars", &census).ok);
    let mut short = census.clone();
    short["results"][0]["groups"].as_array_mut().unwrap().pop();
    let check = lab::check_census(&world, "node-mars", &short);
    assert!(
        !check.ok && check.problems[0].contains("missing"),
        "{check:?}"
    );

    let mut censuses = std::collections::BTreeMap::new();
    for node in ["node-earthlike", "node-mars", "node-space"] {
        censuses.insert(node.to_string(), lab::census_groups(&census).unwrap());
    }
    assert!(lab::check_censuses_agree(&censuses).ok);
    let mut drift = census.clone();
    drift["results"][0]["groups"][0]["structure"] = "other".into();
    censuses.insert("node-space".into(), lab::census_groups(&drift).unwrap());
    assert!(!lab::check_censuses_agree(&censuses).ok);
    censuses.insert("node-space".into(), lab::census_groups(&census).unwrap());

    // 2. Capture: archives equal the owners' census.
    let captures: Vec<serde_json::Value> = mars
        .foreign
        .keys()
        .flat_map(|key| {
            [
                serde_json::json!({"op": "capture", "outcome": "captured", "manifest": {"structureDigest": format!("s-{key}"), "verified": true}}),
                serde_json::json!({"op": "verify-archive", "outcome": "verified", "verification": {"ok": true}}),
            ]
        })
        .collect();
    let capture_receipt = serde_json::json!({"failure": null, "results": captures});
    let check = lab::check_capture(&mars, &capture_receipt, &censuses);
    assert!(check.ok, "{check:?}");
    let mut bad = capture_receipt.clone();
    bad["results"][0]["manifest"]["structureDigest"] = "tampered".into();
    let check = lab::check_capture(&mars, &bad, &censuses);
    assert!(
        !check.ok && check.problems[0].contains("differs"),
        "{check:?}"
    );
    let mut unverified = capture_receipt.clone();
    unverified["results"][1]["outcome"] = "refused".into();
    assert!(!lab::check_capture(&mars, &unverified, &censuses).ok);

    // 3. Census just before removal, removes, durable save.
    let before = lab::census_groups(&census).unwrap();
    let mut removes: Vec<serde_json::Value> = census["results"].as_array().unwrap().clone();
    removes.extend(
        mars.foreign
            .keys()
            .map(|_| serde_json::json!({"op": "remove", "outcome": "removed"})),
    );
    removes.push(serde_json::json!({"op": "save", "outcome": "saved", "saved": true, "durability": {"verdict": "durable", "expectations": 5}}));
    let remove_receipt = serde_json::json!({"failure": null, "results": removes});
    let check = lab::check_remove(&mars, &remove_receipt, &before);
    assert!(check.ok, "{check:?}");
    let mut not_durable = remove_receipt.clone();
    not_durable["results"][5]["durability"]["verdict"] = "not-durable".into();
    assert!(!lab::check_remove(&mars, &not_durable, &before).ok);
    // A foreign group that changed after it was archived is not removed blind.
    let foreign_key = *mars.foreign.keys().next().unwrap();
    let mut changed = remove_receipt.clone();
    for group in changed["results"][0]["groups"].as_array_mut().unwrap() {
        if group["rootEntityId"].as_str().and_then(|s| s.parse().ok()) == Some(foreign_key) {
            group["structure"] = "damaged".into();
        }
    }
    let check = lab::check_remove(&mars, &changed, &before);
    assert!(
        !check.ok && check.problems[0].contains("changed since it was archived"),
        "{check:?}"
    );
    // A grid not in the source (debris) at removal time could be a foreign piece.
    let mut debris = remove_receipt.clone();
    debris["results"][0]["groups"].as_array_mut().unwrap().push(serde_json::json!({"rootEntityId": "999", "members": [{"entityId": "999", "blocks": 2}], "blocks": 2, "structure": "x"}));
    let check = lab::check_remove(&mars, &debris, &before);
    assert!(
        !check.ok && check.problems[0].contains("not in the source"),
        "{check:?}"
    );

    // 4. Reload census: no foreign grid, every kept group.
    let reload = census_receipt(&world, Some(&[14]));
    let check = lab::check_reload(&mars, &reload);
    assert!(check.ok && check.notes.len() == 1, "{check:?}");
    let leftover = census_receipt(&world, Some(&[14, 17]));
    let check = lab::check_reload(&mars, &leftover);
    assert!(
        !check.ok && check.problems[0].contains("still present"),
        "{check:?}"
    );
    let empty = census_receipt(&world, Some(&[]));
    assert!(
        !lab::check_reload(&mars, &empty).ok,
        "a lost kept group fails"
    );
    // A kept grid that broke up under simulation is drift, reported as a note.
    let mut broken = reload.clone();
    broken["results"][0]["groups"].as_array_mut().unwrap().push(serde_json::json!({"rootEntityId": "998", "members": [{"entityId": "998", "blocks": 3}], "blocks": 3, "structure": "debris"}));
    let check = lab::check_reload(&mars, &broken);
    assert!(
        check.ok && check.notes[1].contains("simulation"),
        "{check:?}"
    );

    // 5–6. Rollback: restores with matching structure, then the restored
    // grids (new IDs) present after a fresh load, and no source ID beside them.
    let new_id = |id: i64| id + 1000;
    let mut restores: Vec<serde_json::Value> = mars
        .foreign
        .values()
        .map(|(_, grids)| {
            let map: serde_json::Map<String, serde_json::Value> = grids
                .iter()
                .map(|id| (id.to_string(), new_id(*id).to_string().into()))
                .collect();
            serde_json::json!({"op": "restore", "outcome": "restored", "structureMatches": true, "sourceToRestored": map})
        })
        .collect();
    restores.push(serde_json::json!({"op": "save", "outcome": "saved", "saved": true, "durability": {"verdict": "durable"}}));
    let restore_receipt = serde_json::json!({"failure": null, "results": restores});
    let foreign_ids: Vec<i64> = mars.foreign.values().flat_map(|(_, g)| g.clone()).collect();
    let mut rolled_back = census.clone();
    for group in rolled_back["results"][0]["groups"].as_array_mut().unwrap() {
        for member in group["members"].as_array_mut().unwrap() {
            let id: i64 = member["entityId"].as_str().unwrap().parse().unwrap();
            if foreign_ids.contains(&id) {
                member["entityId"] = new_id(id).to_string().into();
            }
        }
    }
    let check = lab::check_rollback(&mars, &restore_receipt, &rolled_back, &before);
    assert!(check.ok, "{check:?}");
    assert!(
        check
            .notes
            .iter()
            .any(|n| n.contains("structurally identical")),
        "{check:?}"
    );
    let check = lab::check_rollback(&mars, &restore_receipt, &reload, &before);
    assert!(
        !check.ok,
        "restored grids missing after reload is not a rollback"
    );
    let check = lab::check_rollback(&mars, &restore_receipt, &census, &before);
    assert!(
        !check.ok
            && check
                .problems
                .iter()
                .any(|p| p.contains("beside the restored copy")),
        "source IDs present is a duplicate: {check:?}"
    );
    let mut mismatch = restore_receipt.clone();
    mismatch["results"][0]["structureMatches"] = false.into();
    assert!(!lab::check_rollback(&mars, &mismatch, &rolled_back, &before).ok);
    let failed = serde_json::json!({"failure": "runner-error", "results": []});
    assert!(!lab::check_rollback(&mars, &failed, &rolled_back, &before).ok);
}

fn copy_world(name: &str, sector_xml: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    let base = temp_dir(name);
    let original = base.join("original");
    let copy = base.join("copy");
    for dir in [&original, &copy] {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join(save::CHECKPOINT_FILE), CHECKPOINT).unwrap();
        std::fs::write(dir.join(save::SECTOR_FILE), sector_xml).unwrap();
    }
    (original, copy)
}

#[test]
fn foreign_characters_are_archived_cut_and_restored() {
    let xml = two_planet_world();
    let (original, copy) = copy_world("chars", &xml);
    let archive = copy.parent().unwrap().join("archive");
    let edit =
        heimdall_migrate::characters::strip_characters(&copy, &original, &archive, &[5001, 42])
            .unwrap();
    assert_eq!(edit.removed, vec!["5001"]);
    assert_eq!(edit.not_found, vec!["42"]);
    let stripped = read_save(&copy).unwrap();
    assert!(stripped.characters.iter().all(|c| c.entity_id != 5001));
    assert_eq!(stripped.grids.len(), 7, "grids untouched");
    assert!(archive.join("character-5001.xml").is_file());
    // The original is untouched; editing it is refused.
    assert_eq!(
        std::fs::read_to_string(original.join(save::SECTOR_FILE)).unwrap(),
        xml
    );
    assert!(
        heimdall_migrate::characters::strip_characters(&original, &original, &archive, &[5001])
            .is_err()
    );

    let edit =
        heimdall_migrate::characters::restore_characters(&copy, &original, &archive, &[5001])
            .unwrap();
    assert_eq!(edit.restored, vec!["5001"]);
    let back = read_save(&copy).unwrap();
    assert!(
        back.characters
            .iter()
            .any(|c| c.entity_id == 5001 && c.identity_id == Some(101))
    );
    // Restoring twice adds nothing.
    let edit =
        heimdall_migrate::characters::restore_characters(&copy, &original, &archive, &[5001])
            .unwrap();
    assert!(edit.restored.is_empty());
    let _ = std::fs::remove_dir_all(copy.parent().unwrap());
}

#[test]
fn manifest_detects_any_change_to_the_original() {
    let (original, _copy) = copy_world("manifest", &two_planet_world());
    let recorded = heimdall_migrate::manifest::manifest(&original).unwrap();
    assert_eq!(recorded.files.len(), 2);
    assert!(
        heimdall_migrate::manifest::verify_manifest(&original, &recorded)
            .unwrap()
            .ok
    );
    std::fs::write(original.join("extra.txt"), "x").unwrap();
    let check = heimdall_migrate::manifest::verify_manifest(&original, &recorded).unwrap();
    assert!(!check.ok && check.added == vec!["extra.txt".to_string()]);
    std::fs::remove_file(original.join("extra.txt")).unwrap();
    let mut sector = std::fs::read_to_string(original.join(save::SECTOR_FILE)).unwrap();
    sector.push(' ');
    std::fs::write(original.join(save::SECTOR_FILE), sector).unwrap();
    let check = heimdall_migrate::manifest::verify_manifest(&original, &recorded).unwrap();
    assert_eq!(check.changed, vec![save::SECTOR_FILE.to_string()]);
    let _ = std::fs::remove_dir_all(original.parent().unwrap());
}

#[test]
fn registry_seed_plan_maps_players_and_factions_to_steam_ids() {
    let world = read_save_text(CHECKPOINT, &two_planet_world()).unwrap();
    let plan = heimdall_migrate::registry::seed_plan(&world);
    assert_eq!(plan.identities.len(), 3);
    assert_eq!(plan.identities[0].steam, "76561190000000001");
    assert_eq!(plan.identities[0].body["record"]["displayName"], "Ann");
    assert_eq!(plan.identities[0].body["schema"], "heimdall.identity.v1");
    assert_eq!(plan.factions.len(), 1);
    let alpha = &plan.factions[0];
    assert_eq!(
        alpha.founder, "76561190000000001",
        "the leader founds it when no IsFounder"
    );
    assert_eq!(
        alpha.members.get("76561190000000002").map(String::as_str),
        Some("member")
    );
    assert_eq!(alpha.request_id.len(), 32);
    assert!(
        alpha
            .request_id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    );
    // Deterministic: the same world gives the same request ID (replay-safe).
    assert_eq!(
        heimdall_migrate::registry::seed_plan(&world).factions[0].request_id,
        alpha.request_id
    );
}

#[test]
fn registry_seeding_talks_to_the_controller_routes() {
    use std::io::{BufRead, BufReader, Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let server = std::thread::spawn(move || {
        let mut seen = Vec::new();
        for stream in listener.incoming().take(5) {
            let mut stream = stream.unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let mut length = 0;
            let mut auth = String::new();
            loop {
                let mut header = String::new();
                reader.read_line(&mut header).unwrap();
                if header == "\r\n" {
                    break;
                }
                let lower = header.to_ascii_lowercase();
                if let Some(v) = lower.strip_prefix("content-length:") {
                    length = v.trim().parse().unwrap();
                }
                if header.starts_with("Authorization:") {
                    auth = header.trim().to_string();
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let path = line.split_whitespace().nth(1).unwrap().to_string();
            let reply = if line.starts_with("POST /v1/factions") {
                (
                    201,
                    r#"{"faction":{"id":"7","revision":"1"},"replay":false}"#,
                )
            } else if path.contains("/members/") {
                (200, r#"{"faction":{"id":"7","revision":"2"}}"#)
            } else {
                (
                    200,
                    r#"{"schema":"heimdall.identity.v1","revision":"1","changed":true}"#,
                )
            };
            // Chunked, as hyper may send it.
            let chunk = format!("{:x}\r\n{}\r\n0\r\n\r\n", reply.1.len(), reply.1);
            write!(
                stream,
                "HTTP/1.1 {} OK\r\nTransfer-Encoding: chunked\r\nContent-Type: application/json\r\n\r\n{chunk}",
                reply.0
            )
            .unwrap();
            seen.push((
                line.trim().to_string(),
                auth,
                String::from_utf8(body).unwrap(),
            ));
        }
        seen
    });
    let world = read_save_text(CHECKPOINT, &two_planet_world()).unwrap();
    let plan = heimdall_migrate::registry::seed_plan(&world);
    let outcome = heimdall_migrate::registry::run_seed(&plan, &addr, "tok");
    assert!(outcome.ok, "{outcome:?}");
    assert_eq!(outcome.identities_ok, 3);
    assert_eq!(outcome.factions[0].registry_id.as_deref(), Some("7"));
    assert_eq!(outcome.factions[0].members_ok, 1);
    let seen = server.join().unwrap();
    assert!(
        seen[0]
            .0
            .starts_with("PUT /v1/identities/76561190000000001 ")
    );
    assert_eq!(seen[0].1, "Authorization: Bearer tok");
    assert!(seen[3].0.starts_with("POST /v1/factions "));
    assert!(seen[3].2.contains(r#""founder":"76561190000000001""#));
    assert!(
        seen[4]
            .0
            .starts_with("PUT /v1/factions/7/members/76561190000000002 ")
    );
    assert!(seen[4].2.contains(r#""expectedRevision":"1""#));
}

// ------------------------------------------------- L6-03: create cluster

/// A Heimdall data folder as Start-Heimdall.ps1 lays it out, with these
/// servers, each holding a small "previous" world. The Controller port is
/// one nothing listens on.
fn fake_heimdall(base: &std::path::Path, nodes: &[(&str, Option<&str>)]) -> std::path::PathBuf {
    let root = base.join("data");
    std::fs::create_dir_all(root.join("servers")).unwrap();
    std::fs::create_dir_all(root.join("state/supervisor")).unwrap();
    std::fs::write(
        root.join("heimdall.json"),
        serde_json::json!({"schema": "heimdall.install.v1", "controllerPort": 9, "dedicatedServer": base.join("ds")}).to_string(),
    )
    .unwrap();
    let mut toml =
        String::from("schema = 1\nstate_dir = \"state/supervisor\"\nplugin_dir = 'plugins'\n");
    let mut status = Vec::new();
    for (node, state) in nodes {
        toml.push_str(&format!("[[instance]]\nspec = \"servers/{node}.toml\"\n"));
        std::fs::write(
            root.join(format!("servers/{node}.toml")),
            format!("schema = 1\nnode_id = \"{node}\"\ninstall = 'x'\ninstance = \"{node}/instance\"\nworld = \"Saves/World\"\n"),
        )
        .unwrap();
        let world = root.join(format!("servers/{node}/instance/Saves/World"));
        std::fs::create_dir_all(&world).unwrap();
        std::fs::write(world.join("previous.txt"), node).unwrap();
        std::fs::write(
            root.join(format!(
                "servers/{node}/instance/SpaceEngineers-Dedicated.cfg"
            )),
            "<MyConfigDedicated><SteamPort>0</SteamPort></MyConfigDedicated>",
        )
        .unwrap();
        if let Some(state) = state {
            status.push(serde_json::json!({"node": node, "state": state}));
        }
    }
    std::fs::write(root.join("supervisor.toml"), toml).unwrap();
    std::fs::write(
        root.join("state/supervisor/status.json"),
        serde_json::Value::Array(status).to_string(),
    )
    .unwrap();
    root
}

#[test]
fn cluster_preview_lists_every_blocker_until_the_plan_fits_the_servers() {
    use heimdall_migrate::cluster;
    let base = temp_dir("cluster-preview");
    let (original, _) = copy_world("cluster-preview-world", &two_planet_world());
    let root = fake_heimdall(
        &base,
        &[
            ("earth", Some("idle")),
            ("mars", Some("ready")),
            ("space", None),
        ],
    );
    let target = cluster::Target::discover(&root).unwrap();
    assert_eq!(target.servers.len(), 3);
    assert!(
        target.servers[0]
            .world_dir
            .ends_with("earth/instance/Saves/World")
    );
    assert!(
        target.servers[0]
            .backup_dir
            .ends_with("earth/instance/heimdall/backups")
    );
    let source = cluster::Source::read(&original).unwrap();
    let mut plan: serde_json::Value = serde_json::from_str(&plan_text(&source.world)).unwrap();

    let first = cluster::preview(Some(&target), &source, &plan);
    assert!(!first.ready && first.balanced, "{first:?}");
    let text = first.blockers.join("\n");
    assert!(
        text.contains("\"node-earthlike\" is not one of your servers"),
        "{text}"
    );
    assert!(text.contains("not decided"), "{text}");
    assert!(text.contains("Controller isn't answering"), "{text}");

    for (from, to) in [
        ("node-earthlike", "earth"),
        ("node-mars", "mars"),
        ("node-space", "space"),
    ] {
        assert!(cluster::map_owner(&mut plan, from, to) > 0);
    }
    assert!(
        cluster::decide(
            &mut plan,
            "16",
            &heimdall_migrate::Decision::Assign("nowhere".into())
        )
        .is_err()
    );
    cluster::decide(&mut plan, "16", &heimdall_migrate::Decision::General).unwrap();
    let second = cluster::preview(Some(&target), &source, &plan);
    let text = second.blockers.join("\n");
    assert!(
        !text.contains("not one of your servers") && !text.contains("not decided"),
        "{text}"
    );
    assert!(text.contains("Server mars is running"), "{text}");
    assert!(second.straddlers.iter().all(|s| s.decision.is_some()));
    assert!(second.plan_nodes.iter().all(|n| n.is_server));

    // The imported world may not be one of the servers' own worlds.
    let own = cluster::Source::read(&original).map(|mut s| {
        s.path = target.servers[0].world_dir.clone();
        s
    });
    let third = cluster::preview(Some(&target), &own.unwrap(), &plan);
    assert!(
        third
            .blockers
            .iter()
            .any(|b| b.contains("server earth's own world")),
        "{:?}",
        third.blockers
    );

    // Create refuses while anything blocks, and changes nothing.
    let mut lines = Vec::new();
    let failure =
        cluster::create(&target, &source, &plan, &mut |p| lines.push(p.line())).unwrap_err();
    assert!(failure.message.starts_with("Not ready"), "{failure}");
    assert!(failure.id.is_none() && lines.is_empty());
    assert!(target.servers[0].world_dir.join("previous.txt").is_file());
    assert!(!root.join("migrations").exists());
}

#[test]
fn undo_puts_every_previous_world_and_the_sector_map_back() {
    use heimdall_migrate::cluster;
    let base = temp_dir("cluster-undo");
    let root = fake_heimdall(&base, &[("alpha", Some("exited")), ("beta", None)]);
    let target = cluster::Target::discover(&root).unwrap();
    let id = "20261129-230000";
    let dir = root.join("migrations").join(id);
    let mut nodes = Vec::new();
    for server in &target.servers {
        // As create() leaves it: the previous world set aside, the split one in place.
        let previous = dir.join("previous").join(&server.node).join("World");
        std::fs::create_dir_all(previous.parent().unwrap()).unwrap();
        std::fs::rename(&server.world_dir, &previous).unwrap();
        std::fs::create_dir_all(&server.world_dir).unwrap();
        std::fs::write(server.world_dir.join("split.txt"), "split").unwrap();
        nodes.push(serde_json::json!({"node": server.node, "worldDir": server.world_dir, "previous": previous, "keptGroups": 1, "removedGroups": 2}));
    }
    std::fs::write(&target.sector_plan, "new map").unwrap();
    std::fs::write(dir.join("sector-plan.before.json"), "old map").unwrap();
    std::fs::write(
        dir.join("journal.json"),
        serde_json::json!({"schema": cluster::JOURNAL_SCHEMA, "id": id, "createdUnix": 1, "original": base, "state": "ready", "nodes": nodes, "sectorPlanBefore": dir.join("sector-plan.before.json"), "sectorPlanWritten": true, "createdFactions": [], "identitiesSeeded": 0, "steps": []}).to_string(),
    )
    .unwrap();
    assert_eq!(cluster::last_migration(&target).unwrap().id, id);
    // While it stands, a second migration is refused.
    let (original, _) = copy_world("cluster-undo-world", &two_planet_world());
    let source = cluster::Source::read(&original).unwrap();
    let plan: serde_json::Value = serde_json::from_str(&plan_text(&source.world)).unwrap();
    let blocked = cluster::preview(Some(&target), &source, &plan);
    assert!(
        blocked
            .blockers
            .iter()
            .any(|b| b.contains("already hold migration 20261129-230000")),
        "{:?}",
        blocked.blockers
    );

    let mut steps = Vec::new();
    let outcome = cluster::undo(&target, id, &mut |p| steps.push(p.line())).unwrap();
    assert_eq!(outcome.servers_restored, vec!["alpha", "beta"]);
    assert!(outcome.sector_plan_restored && outcome.warnings.is_empty());
    for server in &target.servers {
        assert_eq!(
            std::fs::read_to_string(server.world_dir.join("previous.txt")).unwrap(),
            server.node
        );
        assert!(
            dir.join("undone")
                .join(&server.node)
                .join("World/split.txt")
                .is_file(),
            "the split world is kept"
        );
    }
    assert_eq!(
        std::fs::read_to_string(&target.sector_plan).unwrap(),
        "old map"
    );
    assert!(steps.last().unwrap().contains("factions"));
    assert!(
        cluster::last_migration(&target).is_none(),
        "undone migrations are not offered again"
    );
    assert!(cluster::undo(&target, id, &mut |_| {}).is_err());
    assert!(!root.join("migrations/active.lock").exists());
}

#[test]
fn departures_list_every_grid_a_server_gave_away_and_undo_takes_them_out() {
    use heimdall_migrate::{cluster, departed};
    let world = read_save_text(CHECKPOINT, &two_planet_world()).unwrap();
    let plan = decided_plan(&world);
    let report = lab::ready_split(&world, &plan.map, &plan.decisions).unwrap();
    let nodes = lab::nodes(&report);
    let base = temp_dir("cluster-departed");
    let named: Vec<(&str, Option<&str>)> = nodes.iter().map(|n| (n.as_str(), None)).collect();
    let root = fake_heimdall(&base, &named);
    let target = cluster::Target::discover(&root).unwrap();
    let id = "20261130-120000";
    let dir = root.join("migrations").join(id);
    std::fs::create_dir_all(&dir).unwrap();

    // An earlier transfer on node-mars stays through the migration and its undo.
    let mars = target.server("node-mars").unwrap();
    std::fs::create_dir_all(&mars.backup_dir).unwrap();
    let transfer = serde_json::json!({"schema": departed::SCHEMA, "grids": {"424242": {"to": "node-space", "source": "transfer", "unixMs": "1"}}});
    std::fs::write(mars.backup_dir.join(departed::FILE), transfer.to_string()).unwrap();

    let keeper: std::collections::BTreeMap<i64, String> = nodes
        .iter()
        .flat_map(|n| {
            lab::node_share(&report, n)
                .keep
                .into_values()
                .flatten()
                .map(move |g| (g, n.clone()))
        })
        .collect();
    let mut journal_nodes = Vec::new();
    for node in &nodes {
        let server = target.server(node).unwrap();
        let share = lab::node_share(&report, node);
        let grids = cluster::departures(&share);
        let kept: std::collections::BTreeSet<i64> =
            share.keep.values().flatten().copied().collect();
        // Every grid this server no longer keeps, none it keeps, each to its keeper.
        assert_eq!(grids.len() + kept.len(), keeper.len(), "{node}");
        for (grid, to) in &grids {
            assert!(!kept.contains(grid), "{node} keeps {grid}");
            assert_eq!(&keeper[grid], to, "{grid}");
            assert_ne!(to, node);
        }
        let edit = departed::record(&server.backup_dir, &grids, id, 7).unwrap();
        // Backup reads the ids as the keys of "grids" (RestoreGuard.ReadDeparted).
        let file = departed::parse(&std::fs::read_to_string(&edit.path).unwrap()).unwrap();
        for (grid, to) in &grids {
            let entry = &file[&grid.to_string()];
            assert_eq!(entry["to"], to.as_str());
            assert_eq!(entry["source"], "migration");
            assert!(entry["unixMs"].is_string());
        }
        if node == "node-mars" {
            assert!(file.contains_key("424242"), "the earlier transfer is kept");
        }
        // As create() leaves it: previous world aside, split one in place.
        let previous = dir.join("previous").join(node).join("World");
        std::fs::create_dir_all(previous.parent().unwrap()).unwrap();
        std::fs::rename(&server.world_dir, &previous).unwrap();
        std::fs::create_dir_all(&server.world_dir).unwrap();
        journal_nodes.push(serde_json::json!({"node": node, "worldDir": server.world_dir, "previous": previous, "keptGroups": share.keep.len(), "removedGroups": share.foreign.len(), "departed": edit}));
    }
    std::fs::write(
        dir.join("journal.json"),
        serde_json::json!({"schema": cluster::JOURNAL_SCHEMA, "id": id, "createdUnix": 1, "original": base, "state": "ready", "nodes": journal_nodes, "sectorPlanWritten": false, "createdFactions": [], "identitiesSeeded": 0, "steps": []}).to_string(),
    )
    .unwrap();

    let outcome = cluster::undo(&target, id, &mut |_| {}).unwrap();
    assert!(outcome.warnings.is_empty(), "{:?}", outcome.warnings);
    let given: usize = nodes
        .iter()
        .map(|n| cluster::departures(&lab::node_share(&report, n)).len())
        .sum();
    assert_eq!(outcome.departed_reverted, given);
    for node in &nodes {
        let path = target.server(node).unwrap().backup_dir.join(departed::FILE);
        if node == "node-mars" {
            let back: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            assert_eq!(
                back["grids"], transfer["grids"],
                "only the transfer is left"
            );
        } else {
            assert!(
                !path.exists(),
                "{node}: the file the migration made is gone"
            );
        }
    }
}

/// L6-07: a space-only world (no planets): seven ships 100 km apart along X,
/// one with more blocks, and a player floating near the middle.
fn space_only_world() -> String {
    let mut objects = String::new();
    for (index, x) in [-300.0, -200.0, -100.0, 0.0, 100.0, 200.0, 300.0]
        .into_iter()
        .enumerate()
    {
        let id = 100 + index as i64;
        let blocks: Vec<Block> = (0..if index == 6 { 4 } else { 1 })
            .map(|b| block(id * 10 + b as i64, [b, 0, 0], None))
            .collect();
        objects.push_str(&grid(
            id,
            &format!("Ship {index}"),
            [x * 1000.0, 5_000.0, -2_000.0],
            false,
            false,
            &blocks,
        ));
    }
    objects.push_str(&character(5001, "Ann", [1_000.0, 5_000.0, -2_000.0]));
    sector(&objects)
}

fn space_only_plan(world: &heimdall_migrate::SaveWorld, servers: &[&str]) -> serde_json::Value {
    let grouping = group_grids(world);
    let options = ProposeOptions {
        servers: servers.iter().map(|s| s.to_string()).collect(),
        ..ProposeOptions::default()
    };
    let proposal = propose(world, &grouping, &options);
    assert!(
        proposal.notes.iter().any(|n| n.contains("no planets")),
        "{:?}",
        proposal.notes
    );
    proposal.plan
}

#[test]
fn a_world_without_planets_gets_a_valid_default_split_between_the_servers() {
    let world = read_save_text(CHECKPOINT, &space_only_world()).unwrap();
    assert!(world.planets.is_empty());
    let grouping = group_grids(&world);
    let plan = space_only_plan(&world, &["alpha", "beta", "gamma"]);

    // One marker body, the root for the host, one box per further server.
    let bodies = plan["universe"]["bodies"].as_array().unwrap();
    assert_eq!(bodies.len(), 1);
    assert!(bodies[0]["name"].as_str().unwrap().contains("marker"));
    assert_eq!(plan["host"]["nodeId"], "alpha");
    let sectors = plan["universe"]["sectors"].as_array().unwrap();
    let owners: Vec<&str> = sectors
        .iter()
        .map(|s| s["owner"].as_str().unwrap())
        .collect();
    assert_eq!(owners, vec!["alpha", "beta", "gamma"]);
    assert_eq!(sectors[1]["kind"], "box");
    assert_eq!(sectors[1]["parent"], sectors[0]["id"]);

    // It compiles, and every ship lands on exactly one server.
    let text = serde_json::to_string(&plan).unwrap();
    let map = heimdall_sector::compile_json(&text, 1)
        .unwrap_or_else(|e| panic!("{e:?}"))
        .map;
    let report = split(&world, &grouping, &map);
    let r = &report.reconciliation;
    assert!(r.balanced, "{r:?}");
    assert_eq!((r.assigned_groups, r.source_groups), (7, 7));
    assert!(report.straddlers.is_empty(), "cuts fall between ships");
    let blocks = |id: &str| {
        report
            .sectors
            .iter()
            .find(|s| s.sector_id == id)
            .map(|s| s.blocks)
            .unwrap_or(0)
    };
    // 10 blocks: the heavy ship at +300 km (4 blocks) gets a server to itself,
    // four 1-block ships go to alpha and two to beta.
    let (a, b, c) = (blocks("space"), blocks("space-2"), blocks("space-3"));
    assert_eq!((a, b, c), (4, 2, 4));
}

#[test]
fn a_world_without_planets_and_no_known_servers_goes_to_one_node() {
    let world = read_save_text(CHECKPOINT, &space_only_world()).unwrap();
    let plan = space_only_plan(&world, &[]);
    let sectors = plan["universe"]["sectors"].as_array().unwrap();
    assert_eq!(sectors.len(), 1);
    assert_eq!(plan["host"]["nodeId"], "node-space");
    let text = serde_json::to_string(&plan).unwrap();
    heimdall_sector::compile_json(&text, 1).unwrap_or_else(|e| panic!("{e:?}"));

    // An empty world still gets a valid plan.
    let empty = read_save_text(CHECKPOINT, &sector("")).unwrap();
    let plan = space_only_plan(&empty, &["alpha", "beta"]);
    let text = serde_json::to_string(&plan).unwrap();
    heimdall_sector::compile_json(&text, 1).unwrap_or_else(|e| panic!("{e:?}"));
}

#[test]
fn a_world_without_planets_reaches_the_server_checks_in_the_cluster_preview() {
    use heimdall_migrate::cluster;
    let base = temp_dir("cluster-space-only");
    let (original, _) = copy_world("cluster-space-only-world", &space_only_world());
    let root = fake_heimdall(&base, &[("alpha", Some("idle")), ("beta", Some("ready"))]);
    let target = cluster::Target::discover(&root).unwrap();
    let source = cluster::Source::read(&original).unwrap();
    let servers: Vec<String> = target.servers.iter().map(|s| s.node.clone()).collect();
    let plan = space_only_plan(
        &source.world,
        &servers.iter().map(String::as_str).collect::<Vec<_>>(),
    );

    let preview = cluster::preview(Some(&target), &source, &plan);
    assert!(preview.balanced, "{preview:?}");
    assert!(
        preview.plan_nodes.iter().all(|n| n.is_server),
        "{preview:?}"
    );
    assert!(preview.straddlers.is_empty());
    let text = preview.blockers.join("\n");
    // Only the servers themselves are in the way now.
    assert!(!text.contains("not one of your servers"), "{text}");
    assert!(!text.to_lowercase().contains("plan"), "{text}");
    assert!(text.contains("Server beta is running"), "{text}");
    assert!(text.contains("Controller isn't answering"), "{text}");
}

#[test]
fn the_default_space_split_never_cuts_through_a_ship() {
    // A long ship (30 blocks, about 75 m) with a small one parked inside its
    // span: the block-balanced cut would fall between their centres and
    // through the long ship. It must move to a gap nothing reaches across.
    let long: Vec<Block> = (0..30)
        .map(|b| block(2000 + b, [b as i32, 0, 0], None))
        .collect();
    let mut objects = String::new();
    objects.push_str(&grid(
        201,
        "Left",
        [-2_000.0, 0.0, 0.0],
        false,
        false,
        &[block(2101, [0, 0, 0], None)],
    ));
    objects.push_str(&grid(202, "Long", [0.0, 0.0, 0.0], false, false, &long));
    objects.push_str(&grid(
        203,
        "Parked",
        [60.0, 20.0, 0.0],
        false,
        false,
        &[block(2301, [0, 0, 0], None)],
    ));
    objects.push_str(&grid(
        204,
        "Right",
        [2_000.0, 0.0, 0.0],
        false,
        false,
        &[block(2401, [0, 0, 0], None)],
    ));
    let world = read_save_text(CHECKPOINT, &sector(&objects)).unwrap();
    let grouping = group_grids(&world);
    assert_eq!(grouping.groups.len(), 4);
    let plan = space_only_plan(&world, &["alpha", "beta"]);
    let map = heimdall_sector::compile_json(&serde_json::to_string(&plan).unwrap(), 1)
        .unwrap_or_else(|e| panic!("{e:?}"))
        .map;
    let report = split(&world, &grouping, &map);
    assert!(report.reconciliation.balanced);
    assert!(report.straddlers.is_empty(), "{:?}", report.straddlers);
    let groups = |id: &str| {
        let mut keys: Vec<i64> = report
            .sectors
            .iter()
            .find(|s| s.sector_id == id)
            .map(|s| s.groups.iter().map(|g| g.key).collect())
            .unwrap_or_default();
        keys.sort();
        keys
    };
    assert_eq!(groups("space"), vec![201, 202, 203]);
    assert_eq!(groups("space-2"), vec![204]);
}

/// L6-08: Green Station's "Combatant mk.1_14" is a projector's blueprint
/// (`<ProjectedGrid>` inside a projector block). Keen shows it as a hologram
/// grid with a new entity ID when the world loads; it is not a world grid.
#[test]
fn a_projectors_blueprint_is_not_a_world_grid_and_an_unknown_census_grid_still_refuses() {
    let projected = r#"<ProjectedGrid>
            <EntityId>777000</EntityId>
            <GridSizeEnum>Small</GridSizeEnum>
            <CubeBlocks>
              <MyObjectBuilder_CubeBlock xsi:type="MyObjectBuilder_CubeBlock"><SubtypeName>X</SubtypeName><EntityId>777001</EntityId><Min x="0" y="0" z="0" /></MyObjectBuilder_CubeBlock>
              <MyObjectBuilder_CubeBlock xsi:type="MyObjectBuilder_CubeBlock"><SubtypeName>X</SubtypeName><EntityId>777002</EntityId><Min x="1" y="0" z="0" /></MyObjectBuilder_CubeBlock>
            </CubeBlocks>
            <DisplayName>Combatant mk.1_14</DisplayName>
          </ProjectedGrid>"#;
    let projector = Block {
        kind: "Projector",
        id: 3002,
        min: [1, 0, 0],
        owner: None,
        extra: projected.to_string(),
    };
    let objects = grid(
        301,
        "Combatant mk.1",
        [0.0, 0.0, 0.0],
        false,
        true,
        &[block(3001, [0, 0, 0], None), projector],
    );
    let world = read_save_text(CHECKPOINT, &sector(&objects)).unwrap();
    let ids: Vec<i64> = world.grids.iter().map(|g| g.entity_id).collect();
    assert_eq!(ids, vec![301], "the blueprint is not a world grid");
    assert_eq!(
        world.grids[0].blocks, 2,
        "the blueprint's blocks are not the grid's"
    );

    // A census without the hologram (Backup skips projections) matches.
    let census = census_receipt(&world, None);
    let check = lab::check_census(&world, "alpha", &census);
    assert!(check.ok, "{check:?}");

    // A census grid that matches nothing in the save still refuses.
    let mut extra = census.clone();
    extra["results"][0]["groups"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({
            "rootEntityId": "96683883180962125",
            "members": [{"entityId": "96683883180962125", "name": "Combatant mk.1_14", "blocks": 2, "static": false}],
            "blocks": 2, "structure": "s-x", "occupied": false
        }));
    let check = lab::check_census(&world, "alpha", &extra);
    assert!(!check.ok);
    assert!(
        check.problems[0].contains("census group 96683883180962125 is not in the source save"),
        "{check:?}"
    );
}
