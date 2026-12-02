//! Test-side encoder for `heimdall.transfer-command.v1`: Rust authority types
//! to the hex-string wire form a net48 client sends.

#![allow(dead_code)]

use heimdall_authority::{
    CleanupReceipt, Hold, Owner, Proposal, Replica, SaveReceipt, Session, StagedGrid,
};
use serde_json::{Value, json};

pub const SCHEMA: &str = "heimdall.transfer-command.v1";

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub fn id(value: std::num::NonZeroU128) -> String {
    format!("{:032x}", value.get())
}

pub fn session(session: &Session) -> Value {
    json!({
        "node": session.node.as_str(),
        "world": id(session.world.0),
        "session": id(session.id.0),
    })
}

pub fn replica(replica: &Replica) -> Value {
    json!({
        "node": replica.session.node.as_str(),
        "world": id(replica.session.world.0),
        "session": id(replica.session.id.0),
        "localEntity": replica.local_entity.to_string(),
    })
}

pub fn proposal(proposal: &Proposal) -> Value {
    json!({
        "cluster": id(proposal.grid.cluster.0),
        "logicalGrid": id(proposal.grid.logical_id.0),
        "origin": proposal.key.transfer.origin.as_str(),
        "sequence": proposal.key.transfer.sequence.to_string(),
        "attempt": id(proposal.key.attempt.0),
        "source": session(&proposal.source),
        "sourceLocalEntity": proposal.source_local_entity.to_string(),
        "destination": session(&proposal.destination),
        "expectedEpoch": proposal.expected_epoch.0.to_string(),
    })
}

pub fn owner(owner: &Owner) -> Value {
    json!({"node": owner.node.as_str(), "epoch": owner.epoch.0.to_string()})
}

pub fn staged(staged: &StagedGrid) -> Value {
    json!({
        "payloadSha256": hex(&staged.payload_digest),
        "structuralSha256": hex(&staged.structural_digest),
    })
}

pub fn save_receipt(receipt: &SaveReceipt) -> Value {
    json!({
        "replica": replica(&receipt.replica),
        "saveGeneration": receipt.save_generation.to_string(),
        "payloadSha256": hex(&receipt.grid.payload_digest),
        "structuralSha256": hex(&receipt.grid.structural_digest),
    })
}

pub fn cleanup_receipt(receipt: &CleanupReceipt) -> Value {
    json!({
        "removed": replica(&receipt.removed),
        "saveGeneration": receipt.save_generation.to_string(),
        "checkpointSha256": hex(&receipt.checkpoint_digest),
    })
}

pub fn hold(reason: Hold) -> &'static str {
    match reason {
        Hold::ActivationUncertain => "activation-uncertain",
        Hold::SaveUncertain => "save-uncertain",
    }
}

pub fn request(request: u128, expected_revision: i64, command: Value) -> Value {
    json!({
        "schema": SCHEMA,
        "requestId": format!("{request:032x}"),
        "expectedRevision": expected_revision,
        "command": command,
    })
}
