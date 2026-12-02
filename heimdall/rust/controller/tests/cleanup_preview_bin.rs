//! The `cleanup_preview` binary the L2 live harness uses: same evaluator as the
//! Controller route, and the two-pass archive-first gate it relies on.

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;

const NOW: &str = "1760100001000";

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../verification/fixtures")
        .join(name)
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("heimdall-preview-bin-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

fn run(observation: &Path, policy: &Path) -> (bool, Value, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_cleanup_preview"))
        .arg(observation)
        .arg(policy)
        .args(["--now", NOW])
        .output()
        .expect("binary runs");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    (
        output.status.success(),
        serde_json::from_str::<Value>(&stdout)
            .map(|envelope| envelope["preview"].clone())
            .unwrap_or(Value::Null),
        stderr,
    )
}

fn candidate<'a>(preview: &'a Value, subject: &str) -> &'a Value {
    preview["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|candidate| candidate["subjectId"] == subject)
        .expect("subject evaluated")
}

#[test]
fn matches_the_f19_route_counts() {
    let (ok, preview, stderr) = run(
        &fixture("cleanup-observation.f19.v1.json"),
        &fixture("cleanup-policy.f19-grids.v1.json"),
    );
    assert!(ok, "{stderr}");
    let counts = &preview["counts"];
    assert_eq!(counts["evaluated"], 7);
    assert_eq!(counts["matched"], 1);
    assert_eq!(counts["excluded"], 5);
    assert_eq!(counts["held"], 1);
    assert_eq!(preview["dryRun"], true);
}

#[test]
fn archive_first_gate_holds_then_releases_only_a_matching_verified_archive() {
    let mut policy: Value = serde_json::from_str(
        &std::fs::read_to_string(fixture("cleanup-policy.f19-grids.v1.json")).unwrap(),
    )
    .unwrap();
    policy["archiveBeforeRemoval"] = Value::Bool(true);
    let policy_path = scratch("policy.json");
    std::fs::write(&policy_path, policy.to_string()).unwrap();

    let text = std::fs::read_to_string(fixture("cleanup-observation.f19.v1.json")).unwrap();
    let mut observation: Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).unwrap();
    let manifest = "a".repeat(64);
    for group in observation["snapshot"]["gridGroups"]
        .as_array_mut()
        .unwrap()
    {
        if group["id"] == "group-f19-eligible" {
            group["manifestSha256"] = Value::String(manifest.clone());
        }
    }

    // L2-24: the fixture's eligible group is NPC-owned. Under archive-first it is still
    // removed, without an archive (only player grids are backed up).
    let npc = scratch("npc.json");
    std::fs::write(&npc, observation.to_string()).unwrap();
    let (ok, preview, stderr) = run(&npc, &policy_path);
    assert!(ok, "{stderr}");
    let npc_group = candidate(&preview, "group-f19-eligible");
    assert_eq!(npc_group["action"], "remove");
    assert_eq!(npc_group["reasons"][1]["code"], "not-a-player-grid");

    // Make it a player grid for the archive-first gate.
    for group in observation["snapshot"]["gridGroups"]
        .as_array_mut()
        .unwrap()
    {
        if group["id"] == "group-f19-eligible" {
            for member in group["members"].as_array_mut().unwrap() {
                member["owner"] = serde_json::json!({
                    "kind": "player", "id": "76561198000000019", "source": "engine.BigOwners"
                });
            }
        }
    }

    // Pass 1: no archive yet. The otherwise eligible group is held, not removed.
    let pass1 = scratch("pass1.json");
    std::fs::write(&pass1, observation.to_string()).unwrap();
    let (ok, preview, stderr) = run(&pass1, &policy_path);
    assert!(ok, "{stderr}");
    let held = candidate(&preview, "group-f19-eligible");
    assert_eq!(held["action"], "held");
    assert_eq!(held["reasons"][0]["code"], "archive-required");

    // An archive with a different manifest still holds.
    observation["snapshot"]["archives"] = serde_json::json!([{
        "subjectId": "group-f19-eligible", "archiveId": "cl-test-1",
        "manifestSha256": "b".repeat(64), "verified": true, "archivedAtUnixMs": 1760100000500u64
    }]);
    let mismatch = scratch("mismatch.json");
    std::fs::write(&mismatch, observation.to_string()).unwrap();
    let (_, preview, _) = run(&mismatch, &policy_path);
    assert_eq!(
        candidate(&preview, "group-f19-eligible")["reasons"][0]["code"],
        "archive-mismatch"
    );

    // Pass 2: a verified archive with the group's manifest releases it.
    observation["snapshot"]["archives"][0]["manifestSha256"] = Value::String(manifest);
    let pass2 = scratch("pass2.json");
    std::fs::write(&pass2, observation.to_string()).unwrap();
    let (ok, preview, stderr) = run(&pass2, &policy_path);
    assert!(ok, "{stderr}");
    let released = candidate(&preview, "group-f19-eligible");
    assert_eq!(released["action"], "archive-before-removal");
    assert_eq!(released["archiveId"], "cl-test-1");
    // Nothing else was released by the archive.
    let releases = preview["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|candidate| candidate["action"] == "archive-before-removal")
        .count();
    assert_eq!(releases, 1);
}

#[test]
fn refuses_bad_input() {
    let bad = scratch("bad.json");
    std::fs::write(&bad, "{ not json").unwrap();
    let (ok, _, stderr) = run(&bad, &fixture("cleanup-policy.f19-grids.v1.json"));
    assert!(!ok);
    assert!(stderr.contains("cleanup-observation-invalid"), "{stderr}");
}
