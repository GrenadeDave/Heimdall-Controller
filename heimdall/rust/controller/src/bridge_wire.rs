//! The C#-friendly wire form of transfer commands
//! (`heimdall.transfer-command.v1`).
//!
//! Every identifier is a lowercase or uppercase hex string (32 digits for 128-bit IDs,
//! 64 for SHA-256 digests) and every 64-bit counter is a decimal string, so
//! a net48 client never has to emit or parse a 128-bit JSON number. Save and
//! cleanup receipts carry no attempt or logical grid of their own: both are
//! taken from the proposal, which removes a whole class of mismatches.
//!
//! The cross-language contract is `verification/fixtures/transfer-command.fixture.json`.

use crate::bridge::{TransferCommand, parse_hex_id};
use heimdall_authority::{
    AttemptId, AttemptKey, CleanupReceipt, ClusterId, GridKey, Hold, LogicalGridId, NodeId, Owner,
    OwnerEpoch, Proposal, Replica, SaveReceipt, Session, SessionId, StagedGrid, TransferId,
    WorldId,
};
use serde::Deserialize;
use std::num::NonZeroU64;

pub const COMMAND_SCHEMA: &str = "heimdall.transfer-command.v1";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct WireSession {
    pub node: String,
    pub world: String,
    pub session: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct WireReplica {
    pub node: String,
    pub world: String,
    pub session: String,
    pub local_entity: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct WireProposal {
    pub cluster: String,
    pub logical_grid: String,
    pub origin: String,
    pub sequence: String,
    pub attempt: String,
    pub source: WireSession,
    pub source_local_entity: String,
    pub destination: WireSession,
    pub expected_epoch: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct WireOwner {
    pub node: String,
    pub epoch: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct WireStaged {
    pub payload_sha256: String,
    pub structural_sha256: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct WireSaveReceipt {
    pub replica: WireReplica,
    pub save_generation: String,
    pub payload_sha256: String,
    pub structural_sha256: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct WireCleanupReceipt {
    pub removed: WireReplica,
    pub save_generation: String,
    pub checkpoint_sha256: String,
}

/// Externally tagged: `{"fence": {"proposal": {...}}}`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub enum WireCommand {
    Register {
        owner: WireOwner,
    },
    Propose {
        proposal: WireProposal,
    },
    Fence {
        proposal: WireProposal,
    },
    Stage {
        proposal: WireProposal,
        staged: WireStaged,
        #[serde(rename = "payloadHex")]
        payload_hex: String,
    },
    Offer {
        proposal: WireProposal,
        staged: WireStaged,
        #[serde(rename = "payloadHex")]
        payload_hex: String,
    },
    Grant {
        proposal: WireProposal,
    },
    Activate {
        proposal: WireProposal,
    },
    Hold {
        proposal: WireProposal,
        reason: String,
    },
    Acknowledge {
        proposal: WireProposal,
        receipt: WireSaveReceipt,
    },
    Retire {
        proposal: WireProposal,
        receipt: WireCleanupReceipt,
    },
}

/// The field that failed to decode, for the refusal body.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InvalidField(pub &'static str);

type Decoded<T> = Result<T, InvalidField>;

fn hex_id(value: &str, field: &'static str) -> Decoded<std::num::NonZeroU128> {
    parse_hex_id(value).ok_or(InvalidField(field))
}

fn digest(value: &str, field: &'static str) -> Decoded<[u8; 32]> {
    // ASCII-only first, so the byte slicing below is on character boundaries.
    if value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(InvalidField(field));
    }
    let mut out = [0u8; 32];
    for (index, slot) in out.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&value[index * 2..index * 2 + 2], 16)
            .map_err(|_| InvalidField(field))?;
    }
    Ok(out)
}

fn unsigned(value: &str, field: &'static str) -> Decoded<u64> {
    if value.is_empty() || value.len() > 20 || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(InvalidField(field));
    }
    value.parse().map_err(|_| InvalidField(field))
}

fn nonzero(value: &str, field: &'static str) -> Decoded<NonZeroU64> {
    NonZeroU64::new(unsigned(value, field)?).ok_or(InvalidField(field))
}

fn signed(value: &str, field: &'static str) -> Decoded<i64> {
    let digits = value.strip_prefix('-').unwrap_or(value);
    if digits.is_empty() || digits.len() > 19 || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(InvalidField(field));
    }
    value.parse().map_err(|_| InvalidField(field))
}

fn node(value: &str, field: &'static str) -> Decoded<NodeId> {
    NodeId::new(value)
        .filter(|node| node.as_str() == value)
        .ok_or(InvalidField(field))
}

fn session(cluster: ClusterId, wire: &WireSession, field: &'static str) -> Decoded<Session> {
    Ok(Session {
        cluster,
        node: node(&wire.node, field)?,
        world: WorldId(hex_id(&wire.world, field)?),
        id: SessionId(hex_id(&wire.session, field)?),
    })
}

fn replica(cluster: ClusterId, wire: &WireReplica, field: &'static str) -> Decoded<Replica> {
    Ok(Replica {
        session: Session {
            cluster,
            node: node(&wire.node, field)?,
            world: WorldId(hex_id(&wire.world, field)?),
            id: SessionId(hex_id(&wire.session, field)?),
        },
        local_entity: signed(&wire.local_entity, field)?,
    })
}

impl WireProposal {
    pub fn decode(&self) -> Decoded<Proposal> {
        let cluster = ClusterId(hex_id(&self.cluster, "proposal.cluster")?);
        Ok(Proposal {
            key: AttemptKey {
                transfer: TransferId {
                    cluster,
                    origin: node(&self.origin, "proposal.origin")?,
                    sequence: nonzero(&self.sequence, "proposal.sequence")?,
                },
                attempt: AttemptId(hex_id(&self.attempt, "proposal.attempt")?),
            },
            grid: GridKey {
                cluster,
                logical_id: LogicalGridId(hex_id(&self.logical_grid, "proposal.logicalGrid")?),
            },
            source: session(cluster, &self.source, "proposal.source")?,
            source_local_entity: signed(&self.source_local_entity, "proposal.sourceLocalEntity")?,
            destination: session(cluster, &self.destination, "proposal.destination")?,
            expected_epoch: OwnerEpoch(unsigned(&self.expected_epoch, "proposal.expectedEpoch")?),
        })
    }
}

impl WireCommand {
    /// Decode into the typed command. Identity checks against the caller and
    /// the route happen afterwards, in `bridge::authorize`.
    pub fn decode(&self) -> Decoded<TransferCommand> {
        Ok(match self {
            Self::Register { owner } => TransferCommand::Register {
                owner: Owner {
                    node: node(&owner.node, "owner.node")?,
                    epoch: OwnerEpoch(unsigned(&owner.epoch, "owner.epoch")?),
                },
            },
            Self::Propose { proposal } => TransferCommand::Propose {
                proposal: proposal.decode()?,
            },
            Self::Fence { proposal } => TransferCommand::Fence {
                proposal: proposal.decode()?,
            },
            Self::Stage {
                proposal,
                staged,
                payload_hex,
            } => TransferCommand::Stage {
                proposal: proposal.decode()?,
                staged: StagedGrid {
                    payload_digest: digest(&staged.payload_sha256, "staged.payloadSha256")?,
                    structural_digest: digest(
                        &staged.structural_sha256,
                        "staged.structuralSha256",
                    )?,
                },
                payload_hex: payload_hex.clone(),
            },
            Self::Offer {
                proposal,
                staged,
                payload_hex,
            } => TransferCommand::Offer {
                proposal: proposal.decode()?,
                staged: StagedGrid {
                    payload_digest: digest(&staged.payload_sha256, "staged.payloadSha256")?,
                    structural_digest: digest(
                        &staged.structural_sha256,
                        "staged.structuralSha256",
                    )?,
                },
                payload_hex: payload_hex.clone(),
            },
            Self::Grant { proposal } => TransferCommand::Grant {
                proposal: proposal.decode()?,
            },
            Self::Activate { proposal } => TransferCommand::Activate {
                proposal: proposal.decode()?,
            },
            Self::Hold { proposal, reason } => TransferCommand::Hold {
                proposal: proposal.decode()?,
                reason: match reason.as_str() {
                    "activation-uncertain" => Hold::ActivationUncertain,
                    "save-uncertain" => Hold::SaveUncertain,
                    _ => return Err(InvalidField("reason")),
                },
            },
            Self::Acknowledge { proposal, receipt } => {
                let proposal = proposal.decode()?;
                let cluster = proposal.grid.cluster;
                let receipt = SaveReceipt {
                    attempt: proposal.key.clone(),
                    logical_grid: proposal.grid,
                    replica: replica(cluster, &receipt.replica, "receipt.replica")?,
                    save_generation: nonzero(&receipt.save_generation, "receipt.saveGeneration")?,
                    grid: StagedGrid {
                        payload_digest: digest(&receipt.payload_sha256, "receipt.payloadSha256")?,
                        structural_digest: digest(
                            &receipt.structural_sha256,
                            "receipt.structuralSha256",
                        )?,
                    },
                };
                TransferCommand::Acknowledge { proposal, receipt }
            }
            Self::Retire { proposal, receipt } => {
                let proposal = proposal.decode()?;
                let cluster = proposal.grid.cluster;
                let receipt = CleanupReceipt {
                    attempt: proposal.key.clone(),
                    logical_grid: proposal.grid,
                    removed: replica(cluster, &receipt.removed, "receipt.removed")?,
                    save_generation: nonzero(&receipt.save_generation, "receipt.saveGeneration")?,
                    checkpoint_digest: digest(
                        &receipt.checkpoint_sha256,
                        "receipt.checkpointSha256",
                    )?,
                };
                TransferCommand::Retire { proposal, receipt }
            }
        })
    }
}

fn hex_text(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn wire_session(session: &Session) -> serde_json::Value {
    serde_json::json!({
        "node": session.node.as_str(),
        "world": format!("{:032x}", session.world.0.get()),
        "session": format!("{:032x}", session.id.0.get()),
    })
}

/// The proposal in the wire form a net48 client parses
/// (`TransferWire.ProposalFromWire`).
pub fn proposal_to_wire(proposal: &Proposal) -> serde_json::Value {
    serde_json::json!({
        "cluster": format!("{:032x}", proposal.grid.cluster.0.get()),
        "logicalGrid": format!("{:032x}", proposal.grid.logical_id.0.get()),
        "origin": proposal.key.transfer.origin.as_str(),
        "sequence": proposal.key.transfer.sequence.to_string(),
        "attempt": format!("{:032x}", proposal.key.attempt.0.get()),
        "source": wire_session(&proposal.source),
        "sourceLocalEntity": proposal.source_local_entity.to_string(),
        "destination": wire_session(&proposal.destination),
        "expectedEpoch": proposal.expected_epoch.0.to_string(),
    })
}

/// Schema of `GET /v1/authority/{id}/offer`.
pub const OFFER_SCHEMA: &str = "heimdall.transfer-offer.v1";

/// The offer body: the committed proposal, the committed digests and the
/// exact bytes, hex encoded like `stage`.
pub fn offer_to_wire(
    revision: i64,
    phase: &str,
    proposal: &Proposal,
    staged: &StagedGrid,
    payload: &[u8],
) -> serde_json::Value {
    serde_json::json!({
        "schema": OFFER_SCHEMA,
        "revision": revision.to_string(),
        "phase": phase,
        "proposal": proposal_to_wire(proposal),
        "payloadSha256": hex_text(&staged.payload_digest),
        "structuralSha256": hex_text(&staged.structural_digest),
        "payloadHex": hex_text(payload),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scalars_are_strict() {
        assert_eq!(unsigned("12", "f"), Ok(12));
        assert!(unsigned("+12", "f").is_err());
        assert!(unsigned("", "f").is_err());
        assert!(unsigned("18446744073709551616", "f").is_err());
        assert_eq!(signed("-41", "f"), Ok(-41));
        assert!(signed("--1", "f").is_err());
        assert!(nonzero("0", "f").is_err());
        assert!(digest(&"g".repeat(64), "f").is_err());
        assert!(digest(&"a".repeat(63), "f").is_err());
        assert_eq!(digest(&"0a".repeat(32), "f"), Ok([10; 32]));
        assert!(node("Alpha", "f").is_err());
    }
}
