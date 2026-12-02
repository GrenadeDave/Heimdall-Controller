//! Split execution on a node's copy, through L2's Backup plugin command file
//! (`HEIMDALL_BACKUP_COMMANDS`, one command list per boot; receipt
//! `receipts/<label>.json`). This module writes each boot's command list and
//! checks each boot's receipt. It never touches a save itself; the lab driver
//! (`verification/Test-MigrateLive.ps1`) stages copies and boots them.
//!
//! Boots per node, in order:
//! 1. `census`: the whole copy, before anything is removed.
//! 2. `capture`: capture + verify-archive for every group owned by another
//!    node. Checked against the **owner node's** census before step 3.
//! 3. `remove`: archive-first `remove` of those archives, then `save`
//!    (SaveEvidence must say durable).
//! 4. `reload`: a fresh boot; `census` must equal this node's share. The
//!    saved world is also recounted offline (`recount`).
//! 5. `restore` (rollback proof): restore every archive at its original
//!    place, then `save`.
//! 6. `final`: `census` must equal the pre-removal census again.

use crate::groups::group_grids;
use crate::save::SaveWorld;
use crate::split::{Decisions, SplitReport, split_with};
use heimdall_sector::CompiledMap;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Census,
    Capture,
    Remove,
    Reload,
    Restore,
    Final,
}

impl Stage {
    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "census" => Self::Census,
            "capture" => Self::Capture,
            "remove" => Self::Remove,
            "reload" => Self::Reload,
            "restore" => Self::Restore,
            "final" => Self::Final,
            _ => return None,
        })
    }
}

/// The node's view of the split: the groups it keeps and the groups it
/// must archive and remove (owned by other nodes).
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeShare {
    pub node: String,
    /// Group key → grid IDs, for groups in sectors this node owns.
    pub keep: BTreeMap<i64, Vec<i64>>,
    /// Group key → (owning node, grid IDs), for every other group.
    pub foreign: BTreeMap<i64, (String, Vec<i64>)>,
}

pub fn node_share(report: &SplitReport, node: &str) -> NodeShare {
    let mut keep = BTreeMap::new();
    let mut foreign = BTreeMap::new();
    for share in &report.sectors {
        for group in &share.groups {
            if share.owner == node {
                keep.insert(group.key, group.grid_ids.clone());
            } else {
                foreign.insert(group.key, (share.owner.clone(), group.grid_ids.clone()));
            }
        }
    }
    NodeShare {
        node: node.into(),
        keep,
        foreign,
    }
}

/// Every owner node named by the split's sectors.
pub fn nodes(report: &SplitReport) -> Vec<String> {
    let set: BTreeSet<String> = report
        .sectors
        .iter()
        .filter(|share| !share.owner.is_empty())
        .map(|share| share.owner.clone())
        .collect();
    set.into_iter().collect()
}

fn safe(text: &str) -> String {
    let mut out: String = text
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    while out.contains("--") {
        out = out.replace("--", "-");
    }
    out.trim_matches('-').chars().take(24).collect()
}

/// Archive ID for a node's removal of a group: `mig-<node>-<key>`, within
/// Backup's `^[a-z0-9][a-z0-9-]{0,63}$`.
pub fn archive_id(node: &str, key: i64) -> String {
    archive_id_tagged("", node, key)
}

/// Archive ID scoped to one migration run (`tag`, at most 12 safe
/// characters), so a second migration into the same vault never collides:
/// `mig-<tag>-<node>-<key>`, still within 64 characters.
pub fn archive_id_tagged(tag: &str, node: &str, key: i64) -> String {
    let tag: String = safe(tag).chars().take(12).collect();
    if tag.is_empty() {
        format!("mig-{}-{key}", safe(node))
    } else {
        format!("mig-{tag}-{}-{key}", safe(node))
    }
}

pub fn restore_request_id(node: &str, key: i64) -> String {
    format!("rb-{}-{key}", safe(node))
}

/// The Backup command list for one boot of one node.
pub fn commands(share: &NodeShare, stage: Stage) -> Value {
    commands_tagged(share, stage, "")
}

/// [`commands`] with archive IDs scoped to one migration run.
pub fn commands_tagged(share: &NodeShare, stage: Stage, tag: &str) -> Value {
    let census = json!({ "op": "census", "linkType": "Physical" });
    let list: Vec<Value> = match stage {
        Stage::Census | Stage::Reload | Stage::Final => vec![census],
        Stage::Capture => share
            .foreign
            .keys()
            .flat_map(|key| {
                let id = archive_id_tagged(tag, &share.node, *key);
                [
                    json!({
                        "op": "capture",
                        "entityId": key.to_string(),
                        "archiveId": id,
                        "linkType": "Physical",
                        "reason": "migration",
                    }),
                    json!({ "op": "verify-archive", "archiveId": id }),
                ]
            })
            .collect(),
        Stage::Remove => {
            // A census first: proof that every foreign group is still whole
            // (as archived) and that no unknown grid exists at removal time.
            let mut list = vec![census];
            list.extend(share.foreign.keys().map(
                    |key| json!({ "op": "remove", "archiveId": archive_id_tagged(tag, &share.node, *key) }),
                ));
            list.push(json!({ "op": "save", "strategy": "async" }));
            list
        }
        Stage::Restore => {
            let mut list: Vec<Value> = share
                .foreign
                .keys()
                .map(|key| {
                    json!({
                        "op": "restore",
                        "archiveId": archive_id_tagged(tag, &share.node, *key),
                        "requestId": restore_request_id(&share.node, *key),
                        "placement": "original",
                    })
                })
                .collect();
            list.push(json!({ "op": "save", "strategy": "async" }));
            list
        }
    };
    json!({ "commands": list })
}

// ------------------------------------------------------------------ receipts

/// One group as Backup's `census` reports it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CensusGroup {
    pub root: i64,
    pub members: BTreeMap<i64, u64>,
    pub structure: String,
}

fn id_of(value: &Value) -> Option<i64> {
    match value {
        Value::String(s) => s.trim().parse().ok(),
        Value::Number(n) => n.as_i64(),
        _ => None,
    }
}

fn results(receipt: &Value) -> Result<&Vec<Value>, String> {
    if let Some(failure) = receipt.get("failure").filter(|f| !f.is_null()) {
        return Err(format!("receipt failure: {failure}"));
    }
    receipt
        .get("results")
        .and_then(Value::as_array)
        .ok_or_else(|| "receipt has no results array".to_string())
}

/// The groups from the first `census` result of a receipt.
pub fn census_groups(receipt: &Value) -> Result<BTreeMap<i64, CensusGroup>, String> {
    let census = results(receipt)?
        .iter()
        .find(|r| r.get("op").and_then(Value::as_str) == Some("census"))
        .ok_or("receipt has no census result")?;
    if census.get("outcome").and_then(Value::as_str) != Some("ok") {
        return Err(format!("census outcome {}", census["outcome"]));
    }
    let mut out = BTreeMap::new();
    for group in census
        .get("groups")
        .and_then(Value::as_array)
        .ok_or("census has no groups")?
    {
        let mut members = BTreeMap::new();
        for member in group
            .get("members")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let id = member
                .get("entityId")
                .and_then(id_of)
                .ok_or("census member without entityId")?;
            members.insert(
                id,
                member.get("blocks").and_then(Value::as_u64).unwrap_or(0),
            );
        }
        let root = members
            .keys()
            .next()
            .copied()
            .or_else(|| group.get("rootEntityId").and_then(id_of))
            .ok_or("census group without members")?;
        out.insert(
            root,
            CensusGroup {
                root,
                members,
                structure: group
                    .get("structure")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
            },
        );
    }
    Ok(out)
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Check {
    pub stage: String,
    pub node: String,
    pub ok: bool,
    pub problems: Vec<String>,
    pub notes: Vec<String>,
}

impl Check {
    fn new(stage: &str, node: &str) -> Self {
        Self {
            stage: stage.into(),
            node: node.into(),
            ..Self::default()
        }
    }

    fn finish(mut self) -> Self {
        self.ok = self.problems.is_empty();
        self
    }
}

/// Step 1: a node's census of its untouched copy must show exactly the
/// source world's groups (same members, same block counts).
pub fn check_census(original: &SaveWorld, node: &str, receipt: &Value) -> Check {
    let mut check = Check::new("census", node);
    let census = match census_groups(receipt) {
        Ok(census) => census,
        Err(error) => {
            check.problems.push(error);
            return check.finish();
        }
    };
    let grouping = group_grids(original);
    for group in &grouping.groups {
        let expected: BTreeMap<i64, u64> = group
            .members
            .iter()
            .map(|i| {
                let grid = &original.grids[*i];
                (grid.entity_id, u64::from(grid.blocks))
            })
            .collect();
        match census.get(&group.key) {
            None => check
                .problems
                .push(format!("group {} is missing from the census", group.key)),
            Some(found) if found.members != expected => check.problems.push(format!(
                "group {}: census members/blocks {:?} differ from the save {:?}",
                group.key, found.members, expected
            )),
            Some(found) if found.structure.is_empty() => check.problems.push(format!(
                "group {}: census has no structure digest",
                group.key
            )),
            Some(_) => {}
        }
    }
    let keys: BTreeSet<i64> = grouping.groups.iter().map(|g| g.key).collect();
    for root in census.keys().filter(|root| !keys.contains(root)) {
        check
            .problems
            .push(format!("census group {root} is not in the source save"));
    }
    check
        .notes
        .push(format!("{} groups match the source save", census.len()));
    check.finish()
}

/// Every node's untouched copy must fingerprint each group identically.
pub fn check_censuses_agree(censuses: &BTreeMap<String, BTreeMap<i64, CensusGroup>>) -> Check {
    let mut check = Check::new("census-agree", "*");
    let mut first: Option<(&String, &BTreeMap<i64, CensusGroup>)> = None;
    for (node, census) in censuses {
        match first {
            None => first = Some((node, census)),
            Some((base_node, base)) => {
                for (root, group) in census {
                    match base.get(root) {
                        Some(other) if other.structure == group.structure => {}
                        Some(_) => check.problems.push(format!(
                            "group {root}: structure differs between {base_node} and {node}"
                        )),
                        None => check
                            .problems
                            .push(format!("group {root}: on {node} but not on {base_node}")),
                    }
                }
                if base.len() != census.len() {
                    check.problems.push(format!(
                        "{base_node} has {} groups, {node} has {}",
                        base.len(),
                        census.len()
                    ));
                }
            }
        }
    }
    check.finish()
}

fn by_op<'a>(results: &'a [Value], op: &str) -> Vec<&'a Value> {
    results
        .iter()
        .filter(|r| r.get("op").and_then(Value::as_str) == Some(op))
        .collect()
}

/// Step 2: every foreign group captured and verified, and each archive's
/// structure digest equal to the owning node's census of that group.
pub fn check_capture(
    share: &NodeShare,
    receipt: &Value,
    owner_census: &BTreeMap<String, BTreeMap<i64, CensusGroup>>,
) -> Check {
    let mut check = Check::new("capture", &share.node);
    let results = match results(receipt) {
        Ok(results) => results,
        Err(error) => {
            check.problems.push(error);
            return check.finish();
        }
    };
    let captures = by_op(results, "capture");
    let verifies = by_op(results, "verify-archive");
    if captures.len() != share.foreign.len() || verifies.len() != share.foreign.len() {
        check.problems.push(format!(
            "expected {} captures and verifies, got {} and {}",
            share.foreign.len(),
            captures.len(),
            verifies.len()
        ));
    }
    for (index, (key, (owner, _))) in share.foreign.iter().enumerate() {
        let Some(capture) = captures.get(index) else {
            break;
        };
        let outcome = capture.get("outcome").and_then(Value::as_str).unwrap_or("");
        if outcome != "captured" {
            check.problems.push(format!(
                "group {key}: capture outcome {outcome} {}",
                capture["reason"]
            ));
            continue;
        }
        let digest = capture
            .pointer("/manifest/structureDigest")
            .and_then(Value::as_str)
            .unwrap_or("");
        let expected = owner_census
            .get(owner)
            .and_then(|census| census.get(key))
            .map(|group| group.structure.as_str());
        match expected {
            None => check
                .problems
                .push(format!("group {key}: no census from owner {owner}")),
            Some(expected) if expected != digest => check.problems.push(format!(
                "group {key}: archive structure {digest} differs from {owner}'s census {expected}"
            )),
            Some(_) => {}
        }
        if let Some(verify) = verifies.get(index) {
            let verified = verify.get("outcome").and_then(Value::as_str) == Some("verified")
                && verify.pointer("/verification/ok").and_then(Value::as_bool) != Some(false);
            if !verified {
                check
                    .problems
                    .push(format!("group {key}: verify-archive {}", verify["outcome"]));
            }
        }
    }
    check.notes.push(format!(
        "{} archives verified and equal to their owners' census",
        share.foreign.len()
    ));
    check.finish()
}

fn check_durable_save(results: &[Value], check: &mut Check) {
    match by_op(results, "save").last() {
        None => check.problems.push("no save result".into()),
        Some(save) => {
            let saved = save.get("saved").and_then(Value::as_bool) == Some(true);
            let verdict = save
                .pointer("/durability/verdict")
                .and_then(Value::as_str)
                .unwrap_or("");
            if !saved || verdict != "durable" {
                check.problems.push(format!(
                    "save outcome {} verdict {verdict}",
                    save["outcome"]
                ));
            } else {
                check.notes.push(format!(
                    "save durable ({} expectations)",
                    save.pointer("/durability/expectations")
                        .map(Value::to_string)
                        .unwrap_or_default()
                ));
            }
        }
    }
}

/// Every grid ID in a census.
fn census_grids(census: &BTreeMap<i64, CensusGroup>) -> BTreeSet<i64> {
    census
        .values()
        .flat_map(|g| g.members.keys().copied())
        .collect()
}

/// Step 3: the census taken just before removal shows every foreign group
/// whole and unchanged since it was archived (`before` is that node's
/// census-and-capture receipt), and no grid that is not in the source (so
/// no piece of a foreign group can stay behind); then every archive
/// removed, then a durable save.
pub fn check_remove(
    share: &NodeShare,
    receipt: &Value,
    before: &BTreeMap<i64, CensusGroup>,
) -> Check {
    let mut check = Check::new("remove", &share.node);
    let results = match results(receipt) {
        Ok(results) => results,
        Err(error) => {
            check.problems.push(error);
            return check.finish();
        }
    };
    match census_groups(receipt) {
        Ok(census) => {
            for (key, (_, grids)) in &share.foreign {
                let ids: Option<Vec<i64>> =
                    census.get(key).map(|g| g.members.keys().copied().collect());
                match (census.get(key), before.get(key)) {
                    (None, _) => check
                        .problems
                        .push(format!("foreign group {key} is missing before removal")),
                    (Some(_), _) if ids.as_ref() != Some(grids) => check.problems.push(format!(
                        "foreign group {key}: grids {ids:?} before removal, expected {grids:?}"
                    )),
                    (Some(now), Some(then)) if now.structure != then.structure => {
                        check.problems.push(format!(
                            "foreign group {key} changed since it was archived; its archive would not restore it as removed"
                        ))
                    }
                    (Some(_), None) => check
                        .problems
                        .push(format!("foreign group {key} has no archived census")),
                    _ => {}
                }
            }
            let known: BTreeSet<i64> = share
                .keep
                .values()
                .chain(share.foreign.values().map(|(_, grids)| grids))
                .flatten()
                .copied()
                .collect();
            let unknown: Vec<i64> = census_grids(&census)
                .into_iter()
                .filter(|id| !known.contains(id))
                .collect();
            if !unknown.is_empty() {
                check.problems.push(format!(
                    "grids not in the source exist at removal time {unknown:?}; a piece of a foreign group could stay behind"
                ));
            }
        }
        Err(error) => check.problems.push(format!("pre-removal census: {error}")),
    }
    let removes = by_op(results, "remove");
    if removes.len() != share.foreign.len() {
        check.problems.push(format!(
            "expected {} removes, got {}",
            share.foreign.len(),
            removes.len()
        ));
    }
    for (remove, key) in removes.iter().zip(share.foreign.keys()) {
        let outcome = remove.get("outcome").and_then(Value::as_str).unwrap_or("");
        if outcome != "removed" {
            check.problems.push(format!(
                "group {key}: remove outcome {outcome} {}",
                remove["reason"]
            ));
        }
    }
    check_durable_save(results, &mut check);
    check.finish()
}

/// Step 4: after a fresh load, no grid of any foreign group is present and
/// every kept group's root grid is. The exact grids and block counts of the
/// saved copy are the offline recount's job (strict); what the census adds
/// is the live load. Simulation after the split may still change kept grids
/// (an unlocked ship falling under gravity breaks into new grids): those
/// changes are reported as notes, not as migration loss. They cannot be a
/// foreign group's pieces, because `check_remove` proved no unknown grid
/// existed when the foreign groups were removed.
pub fn check_reload(share: &NodeShare, receipt: &Value) -> Check {
    let mut check = Check::new("reload", &share.node);
    let census = match census_groups(receipt) {
        Ok(census) => census,
        Err(error) => {
            check.problems.push(error);
            return check.finish();
        }
    };
    let present = census_grids(&census);
    for (key, (owner, grids)) in &share.foreign {
        let left: Vec<i64> = grids
            .iter()
            .copied()
            .filter(|id| present.contains(id))
            .collect();
        if !left.is_empty() {
            check.problems.push(format!(
                "group {key} (owned by {owner}) is still present: grids {left:?}"
            ));
        }
    }
    let mut changed = Vec::new();
    for (key, grids) in &share.keep {
        if !present.contains(key) {
            check.problems.push(format!("kept group {key} is missing"));
            continue;
        }
        let ids: Option<Vec<i64>> = census.get(key).map(|g| g.members.keys().copied().collect());
        if ids.as_ref() != Some(grids) {
            changed.push(*key);
        }
    }
    let known: BTreeSet<i64> = share
        .keep
        .values()
        .chain(share.foreign.values().map(|(_, grids)| grids))
        .flatten()
        .copied()
        .collect();
    let new: Vec<i64> = present
        .iter()
        .copied()
        .filter(|id| !known.contains(id))
        .collect();
    check.notes.push(format!(
        "{} kept groups present, no foreign grid present",
        share.keep.len()
    ));
    if !changed.is_empty() || !new.is_empty() {
        check.notes.push(format!(
            "changed by simulation since the split (not migration): kept groups {changed:?} changed members; {} new grids {new:?}",
            new.len()
        ));
    }
    check.finish()
}

/// Steps 5–6: every removed group restored from its archive and undone
/// without loss or duplicate.
/// * Each restore: outcome `restored`, `structureMatches` (the spawned grids
///   equal the archive, which `check_capture` tied to the owner's census),
///   and a `sourceToRestored` entry for every archived grid.
/// * A durable save.
/// * The final census (a fresh load): every restored grid present under its
///   new ID; no removed source ID present (no duplicate); every kept group's
///   root present.
///
/// Groups whose structure differs from the pre-removal census are reported:
/// as notes when the difference is simulation (the group is present by ID),
/// so a falling ship does not hide or fake a migration result.
pub fn check_rollback(
    share: &NodeShare,
    restore_receipt: &Value,
    final_receipt: &Value,
    before: &BTreeMap<i64, CensusGroup>,
) -> Check {
    let mut check = Check::new("rollback", &share.node);
    // Source group key → restored grid IDs (source grid → new grid).
    let mut restored: BTreeMap<i64, BTreeMap<i64, i64>> = BTreeMap::new();
    match results(restore_receipt) {
        Ok(results) => {
            let restores = by_op(results, "restore");
            if restores.len() != share.foreign.len() {
                check.problems.push(format!(
                    "expected {} restores, got {}",
                    share.foreign.len(),
                    restores.len()
                ));
            }
            for (restore, (key, (_, grids))) in restores.iter().zip(share.foreign.iter()) {
                let outcome = restore.get("outcome").and_then(Value::as_str).unwrap_or("");
                let matches = restore.get("structureMatches").and_then(Value::as_bool);
                if outcome != "restored" || matches != Some(true) {
                    check.problems.push(format!(
                        "group {key}: restore outcome {outcome}, structureMatches {matches:?} {}",
                        restore["reason"]
                    ));
                    continue;
                }
                let map: BTreeMap<i64, i64> = restore
                    .get("sourceToRestored")
                    .and_then(Value::as_object)
                    .into_iter()
                    .flatten()
                    .filter_map(|(from, to)| Some((from.parse().ok()?, id_of(to)?)))
                    .collect();
                let mapped: Vec<i64> = map.keys().copied().collect();
                if &mapped != grids {
                    check.problems.push(format!(
                        "group {key}: restore maps grids {mapped:?}, archived {grids:?}"
                    ));
                }
                restored.insert(*key, map);
            }
            check_durable_save(results, &mut check);
        }
        Err(error) => check.problems.push(error),
    }
    match census_groups(final_receipt) {
        Ok(after) => {
            let present = census_grids(&after);
            let mut drift = Vec::new();
            for (key, map) in &restored {
                let missing: Vec<i64> = map
                    .values()
                    .copied()
                    .filter(|id| !present.contains(id))
                    .collect();
                if !missing.is_empty() {
                    check.problems.push(format!(
                        "group {key}: restored grids {missing:?} are missing after reload"
                    ));
                }
                let doubled: Vec<i64> = map
                    .keys()
                    .copied()
                    .filter(|id| present.contains(id))
                    .collect();
                if !doubled.is_empty() {
                    check.problems.push(format!(
                        "group {key}: removed source grids {doubled:?} are present beside the restored copy"
                    ));
                }
                let root = map.values().min().copied();
                let now = after
                    .values()
                    .find(|g| root.is_some_and(|root| g.members.contains_key(&root)));
                let then = before.get(key);
                if let (Some(now), Some(then)) = (now, then)
                    && now.structure != then.structure
                {
                    drift.push(*key);
                }
            }
            for key in share.keep.keys() {
                if !present.contains(key) {
                    check
                        .problems
                        .push(format!("kept group {key} is missing after rollback"));
                } else if after.get(key).map(|g| &g.structure)
                    != before.get(key).map(|g| &g.structure)
                {
                    drift.push(*key);
                }
            }
            let exact = before.len() - drift.len().min(before.len());
            check.notes.push(format!(
                "{} restored groups present under new IDs, {} kept groups present; {exact} of {} groups structurally identical to before the split",
                restored.len(),
                share.keep.len(),
                before.len()
            ));
            if !drift.is_empty() {
                check.notes.push(format!(
                    "changed by simulation after reload (present by ID, structure differs): {drift:?}"
                ));
            }
        }
        Err(error) => check.problems.push(error),
    }
    check.finish()
}

/// The split a node works from, with the owner's decisions; refuses a plan
/// that is not ready (unbalanced or undecided straddlers).
pub fn ready_split(
    original: &SaveWorld,
    map: &CompiledMap,
    decisions: &Decisions,
) -> Result<SplitReport, String> {
    let report = split_with(original, &group_grids(original), map, decisions);
    if !report.ready_to_execute {
        let mut reasons = Vec::new();
        if !report.reconciliation.balanced {
            reasons.push("the split is not balanced".to_string());
        }
        if !report.undecided_straddlers.is_empty() {
            reasons.push(format!(
                "{} straddler(s) undecided: {:?} (use `heimdall-migrate decide`)",
                report.undecided_straddlers.len(),
                report.undecided_straddlers
            ));
        }
        reasons.extend(report.invalid_decisions.iter().cloned());
        return Err(format!("Refusing to execute: {}.", reasons.join("; ")));
    }
    Ok(report)
}
