//! The cross-language contract for `heimdall.transfer-command.v1`.
//!
//! `verification/fixtures/transfer-command.fixture.json` holds the scalar
//! inputs, one full request per command kind, and invalid cases. Rust checks
//! that each request is exactly what its encoder produces from the inputs and
//! that it decodes to the expected store command; the C# suite
//! (`verification/Test-BridgeClient.ps1`) builds the same requests from the
//! same inputs. Set `HEIMDALL_WRITE_FIXTURES=1` to regenerate the file.

mod common;

use heimdall_authority::{
    AttemptId, AttemptKey, CleanupExpectation, CleanupReceipt, ClusterId, GridKey, Hold,
    LogicalGridId, NodeId, Owner, OwnerEpoch, Proposal, Replica, SaveReceipt, Session, SessionId,
    StagedGrid, TransferId, WorldId,
};
use heimdall_controller::Command;
use heimdall_controller::bridge::{self, Principal, WriteRequest};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::num::{NonZeroU64, NonZeroU128};
use std::path::PathBuf;

const PAYLOAD: &[u8] = b"cross-language payload";

fn id(value: u128) -> NonZeroU128 {
    NonZeroU128::new(value).unwrap()
}

fn session(node: &str, world: u128, generation: u128) -> Session {
    Session {
        cluster: ClusterId(id(0x0123_4567_89ab_cdef_0123_4567_89ab_cdef)),
        node: NodeId::new(node).unwrap(),
        world: WorldId(id(world)),
        id: SessionId(id(generation)),
    }
}

/// 128-bit values above 2^64 so a client that truncates IDs to 64 bits fails.
fn proposal() -> Proposal {
    let cluster = ClusterId(id(0x0123_4567_89ab_cdef_0123_4567_89ab_cdef));
    Proposal {
        key: AttemptKey {
            transfer: TransferId {
                cluster,
                origin: NodeId::new("alpha").unwrap(),
                sequence: NonZeroU64::new(u64::MAX - 1).unwrap(),
            },
            attempt: AttemptId(id(0xfedc_ba98_7654_3210_fedc_ba98_7654_3210)),
        },
        grid: GridKey {
            cluster,
            logical_id: LogicalGridId(id(0xffff_ffff_ffff_ffff_0000_0000_0000_0021)),
        },
        source: session("alpha", 0xaaaa_0000_0000_0000_0000_0000_0000_0006, 0x10),
        source_local_entity: -9_007_199_254_740_993,
        destination: session("beta", 0xbbbb_0000_0000_0000_0000_0000_0000_0008, 0x12),
        expected_epoch: OwnerEpoch(u64::MAX - 2),
    }
}

fn owner() -> Owner {
    Owner {
        node: NodeId::new("alpha").unwrap(),
        epoch: OwnerEpoch(u64::MAX - 2),
    }
}

fn staged() -> StagedGrid {
    StagedGrid {
        payload_digest: Sha256::digest(PAYLOAD).into(),
        structural_digest: Sha256::digest(b"structure").into(),
    }
}

fn save_receipt() -> SaveReceipt {
    let proposal = proposal();
    SaveReceipt {
        attempt: proposal.key.clone(),
        logical_grid: proposal.grid,
        replica: Replica {
            session: proposal.destination.clone(),
            local_entity: 144_115_188_075_855_873,
        },
        save_generation: NonZeroU64::new(3).unwrap(),
        grid: staged(),
    }
}

fn cleanup_receipt() -> CleanupReceipt {
    let proposal = proposal();
    let expected = CleanupExpectation::derive(&proposal, &staged(), &save_receipt());
    CleanupReceipt {
        attempt: proposal.key.clone(),
        logical_grid: proposal.grid,
        removed: expected.removed,
        save_generation: NonZeroU64::new(4).unwrap(),
        checkpoint_digest: expected.checkpoint_digest,
    }
}

fn commands() -> Vec<(&'static str, u128, i64, Value)> {
    let wire = common::proposal(&proposal());
    vec![
        (
            "register",
            1,
            0,
            json!({"register": {"owner": common::owner(&owner())}}),
        ),
        ("propose", 2, 1, json!({"propose": {"proposal": wire}})),
        ("fence", 3, 2, json!({"fence": {"proposal": wire}})),
        (
            "stage",
            4,
            3,
            json!({"stage": {
                "proposal": wire,
                "staged": common::staged(&staged()),
                "payloadHex": common::hex(PAYLOAD),
            }}),
        ),
        ("grant", 5, 4, json!({"grant": {"proposal": wire}})),
        ("activate", 6, 5, json!({"activate": {"proposal": wire}})),
        (
            "hold",
            7,
            6,
            json!({"hold": {"proposal": wire, "reason": common::hold(Hold::ActivationUncertain)}}),
        ),
        (
            "acknowledge",
            8,
            6,
            json!({"acknowledge": {
                "proposal": wire,
                "receipt": common::save_receipt(&save_receipt()),
            }}),
        ),
        (
            "retire",
            9,
            7,
            json!({"retire": {
                "proposal": wire,
                "receipt": common::cleanup_receipt(&cleanup_receipt()),
            }}),
        ),
    ]
}

fn fixture() -> Value {
    let proposal = proposal();
    let save = save_receipt();
    let cleanup = cleanup_receipt();
    let mut requests = serde_json::Map::new();
    for (kind, request, revision, command) in commands() {
        requests.insert(kind.into(), common::request(request, revision, command));
    }
    let mut wrong_hex = common::request(
        3,
        2,
        json!({"fence": {"proposal": common::proposal(&proposal)}}),
    );
    wrong_hex["command"]["fence"]["proposal"]["attempt"] = json!("fedcba98");
    let mut number_id = wrong_hex.clone();
    number_id["command"]["fence"]["proposal"]["attempt"] =
        json!(common::proposal(&proposal)["attempt"]);
    number_id["command"]["fence"]["proposal"]["cluster"] = json!(12345);
    let mut upper_node = common::request(
        3,
        2,
        json!({"fence": {"proposal": common::proposal(&proposal)}}),
    );
    upper_node["command"]["fence"]["proposal"]["origin"] = json!("Alpha");
    let mut wrong_schema = common::request(
        3,
        2,
        json!({"fence": {"proposal": common::proposal(&proposal)}}),
    );
    wrong_schema["schema"] = json!("heimdall.transfer-command.v0");
    let mut short_digest = requests["stage"].clone();
    short_digest["command"]["stage"]["staged"]["payloadSha256"] = json!("00");
    json!({
        "schema": "heimdall.transfer-command.fixture.v1",
        "inputs": {
            "cluster": common::id(proposal.grid.cluster.0),
            "logicalGrid": common::id(proposal.grid.logical_id.0),
            "origin": proposal.key.transfer.origin.as_str(),
            "sequence": proposal.key.transfer.sequence.to_string(),
            "attempt": common::id(proposal.key.attempt.0),
            "source": common::session(&proposal.source),
            "sourceLocalEntity": proposal.source_local_entity.to_string(),
            "destination": common::session(&proposal.destination),
            "expectedEpoch": proposal.expected_epoch.0.to_string(),
            "ownerNode": owner().node.as_str(),
            "ownerEpoch": owner().epoch.0.to_string(),
            "payloadHex": common::hex(PAYLOAD),
            "payloadSha256": common::hex(&staged().payload_digest),
            "structuralSha256": common::hex(&staged().structural_digest),
            "holdReason": common::hold(Hold::ActivationUncertain),
            "saveReplica": common::replica(&save.replica),
            "saveGeneration": save.save_generation.to_string(),
            "removedReplica": common::replica(&cleanup.removed),
            "cleanupGeneration": cleanup.save_generation.to_string(),
            "checkpointSha256": common::hex(&cleanup.checkpoint_digest),
        },
        "requests": requests,
        "invalid": [
            {"name": "short-hex-id", "request": wrong_hex, "error": "invalid-field", "field": "proposal.attempt"},
            {"name": "json-number-id", "request": number_id, "error": "invalid-command"},
            {"name": "uppercase-node", "request": upper_node, "error": "invalid-field", "field": "proposal.origin"},
            {"name": "wrong-schema", "request": wrong_schema, "error": "invalid-field", "field": "schema"},
            {"name": "short-digest", "request": short_digest, "error": "invalid-field", "field": "staged.payloadSha256"},
        ],
    })
}

fn fixture_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../verification/fixtures/transfer-command.fixture.json")
}

#[test]
fn the_fixture_is_what_the_encoder_produces() {
    let generated = fixture();
    if std::env::var_os("HEIMDALL_WRITE_FIXTURES").is_some() {
        let mut text = serde_json::to_string_pretty(&generated).unwrap();
        text.push('\n');
        std::fs::write(fixture_path(), text).unwrap();
    }
    let stored: Value =
        serde_json::from_str(&std::fs::read_to_string(fixture_path()).unwrap()).unwrap();
    assert_eq!(stored, generated, "fixture drifted from the Rust encoder");
}

#[test]
fn every_fixture_request_decodes_to_the_expected_store_command() {
    let stored: Value =
        serde_json::from_str(&std::fs::read_to_string(fixture_path()).unwrap()).unwrap();
    let proposal = proposal();
    let owner = owner();
    let save = save_receipt();
    let cleanup = cleanup_receipt();
    let expected: Vec<(&str, Principal, Command<'_>)> = vec![
        ("register", Principal::Operator, Command::Register(&owner)),
        (
            "propose",
            Principal::Node(proposal.source.clone()),
            Command::Begin(&proposal),
        ),
        (
            "fence",
            Principal::Node(proposal.source.clone()),
            Command::Fence(&proposal, &proposal.source),
        ),
        (
            "stage",
            Principal::Node(proposal.destination.clone()),
            Command::Stage(&proposal, &proposal.destination, staged(), PAYLOAD),
        ),
        ("grant", Principal::Operator, Command::Grant(&proposal)),
        (
            "activate",
            Principal::Node(proposal.destination.clone()),
            Command::StartActivation(&proposal, &proposal.destination),
        ),
        (
            "hold",
            Principal::Node(proposal.destination.clone()),
            Command::Hold(&proposal, &proposal.destination, Hold::ActivationUncertain),
        ),
        (
            "acknowledge",
            Principal::Node(proposal.destination.clone()),
            Command::Accept(&proposal, &save),
        ),
        (
            "retire",
            Principal::Node(proposal.source.clone()),
            Command::Retire(&proposal, &cleanup),
        ),
    ];
    for (kind, principal, command) in expected {
        let request: WriteRequest =
            serde_json::from_value(stored["requests"][kind].clone()).unwrap();
        let decoded = request
            .decode()
            .unwrap_or_else(|error| panic!("{kind}: {error:?}"));
        let write = bridge::authorize(&principal, proposal.grid, decoded)
            .unwrap_or_else(|refusal| panic!("{kind}: {refusal:?}"));
        // serde_json::Value cannot hold 128-bit numbers above 2^64; compare
        // the exact serialized bytes the store records instead.
        assert_eq!(
            serde_json::to_string(&write.store_command()).unwrap(),
            serde_json::to_string(&command).unwrap(),
            "{kind}"
        );
    }

    // The store persists and reloads identifiers above 2^64 unchanged.
    let directory = std::env::temp_dir().join(format!(
        "heimdall-wire-store-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir(&directory).unwrap();
    {
        let mut store = heimdall_controller::AuthorityStore::open(
            &directory.join("a.db"),
            proposal.grid.cluster,
        )
        .unwrap();
        for (index, (kind, principal)) in [
            ("register", Principal::Operator),
            ("propose", Principal::Node(proposal.source.clone())),
        ]
        .into_iter()
        .enumerate()
        {
            let request: WriteRequest =
                serde_json::from_value(stored["requests"][kind].clone()).unwrap();
            let write =
                bridge::authorize(&principal, proposal.grid, request.decode().unwrap()).unwrap();
            let decision = store
                .apply(
                    write.grid,
                    index as i64,
                    write.request,
                    write.store_command(),
                )
                .unwrap();
            assert_eq!(decision.revision, index as i64 + 1);
        }
        let (_, authority) = store.load(proposal.grid).unwrap().unwrap();
        assert_eq!(authority.proposal(), Some(&proposal));
    }
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn invalid_fixture_requests_are_refused_with_the_named_field() {
    let stored: Value =
        serde_json::from_str(&std::fs::read_to_string(fixture_path()).unwrap()).unwrap();
    for case in stored["invalid"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let parsed: Result<WriteRequest, _> = serde_json::from_value(case["request"].clone());
        match case["error"].as_str().unwrap() {
            "invalid-command" => assert!(parsed.is_err(), "{name}"),
            "invalid-field" => {
                let error = parsed
                    .unwrap_or_else(|error| panic!("{name}: {error}"))
                    .decode()
                    .expect_err(name);
                assert_eq!(Some(error.0), case["field"].as_str(), "{name}");
            }
            other => panic!("unknown expectation {other}"),
        }
    }
}
