//! Read-only activation grant derived from committed authority state.
//!
//! The destination guard must not spawn from an envelope alone. It reads this
//! projection, matches it against its own attempt and destination scope, and
//! only then asks the engine to create a grid. Nothing here authorizes a write:
//! the grant is a projection of a committed `ActivationStarted` row and the
//! payload bytes the Controller still holds.

use heimdall_authority::{Authority, ClusterId, LogicalGridId, Phase};
use serde::Serialize;

/// Wire schema the C# destination guard validates before dispatch.
pub const GRANT_SCHEMA: &str = "heimdall.activation-grant.v1";

/// Canonical attempt identifier shared with the supervisor and the guard.
pub const ATTEMPT_SCHEMA: &str = "heimdall-attempt.v1";

pub const STATE_GRANTED: &str = "granted";
pub const STATE_REFUSED: &str = "refused";

pub const PAYLOAD_RETAINED: &str = "retained";

pub const REASON_UNKNOWN_GRID: &str = "unknown-grid";
pub const REASON_MISSING_PROPOSAL: &str = "missing-proposal";
pub const REASON_HELD: &str = "held";
pub const REASON_WRONG_PHASE: &str = "wrong-phase";
pub const REASON_PAYLOAD_MISSING: &str = "payload-missing";
pub const REASON_PAYLOAD_CORRUPT: &str = "payload-corrupt";

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivationGrant {
    pub schema: &'static str,
    pub state: &'static str,
    pub reason: Option<&'static str>,
    pub cluster_id: String,
    pub logical_grid_id: String,
    pub revision: String,
    pub phase: Option<Phase>,
    pub owner_node: Option<String>,
    pub owner_epoch: Option<String>,
    pub attempt_key: Option<String>,
    pub source_node: Option<String>,
    pub source_world: Option<String>,
    pub source_session: Option<String>,
    pub source_local_entity: Option<String>,
    pub destination_node: Option<String>,
    pub destination_world: Option<String>,
    pub destination_session: Option<String>,
    pub payload_sha256: Option<String>,
    pub structural_sha256: Option<String>,
    pub payload_state: &'static str,
}

impl ActivationGrant {
    pub fn derive(
        cluster: ClusterId,
        logical: LogicalGridId,
        revision: i64,
        authority: Option<&Authority>,
        payload_state: &'static str,
    ) -> Self {
        let mut grant = Self {
            schema: GRANT_SCHEMA,
            state: STATE_REFUSED,
            reason: Some(REASON_UNKNOWN_GRID),
            cluster_id: hex_u128(cluster.0.get()),
            logical_grid_id: hex_u128(logical.0.get()),
            revision: revision.to_string(),
            phase: None,
            owner_node: None,
            owner_epoch: None,
            attempt_key: None,
            source_node: None,
            source_world: None,
            source_session: None,
            source_local_entity: None,
            destination_node: None,
            destination_world: None,
            destination_session: None,
            payload_sha256: None,
            structural_sha256: None,
            payload_state,
        };
        let Some(authority) = authority else {
            return grant;
        };
        grant.phase = Some(authority.phase());
        grant.owner_node = Some(authority.owner().node.as_str().to_owned());
        grant.owner_epoch = Some(authority.owner().epoch.0.to_string());
        grant.reason = Some(REASON_MISSING_PROPOSAL);
        let Some(proposal) = authority.proposal() else {
            return grant;
        };
        grant.attempt_key = Some(attempt_key(
            cluster,
            proposal.key.transfer.origin.as_str(),
            proposal.key.transfer.sequence.get(),
            proposal.key.attempt.0.get(),
        ));
        grant.source_node = Some(proposal.source.node.as_str().to_owned());
        grant.source_world = Some(hex_u128(proposal.source.world.0.get()));
        grant.source_session = Some(hex_u128(proposal.source.id.0.get()));
        grant.source_local_entity = Some(proposal.source_local_entity.to_string());
        grant.destination_node = Some(proposal.destination.node.as_str().to_owned());
        grant.destination_world = Some(hex_u128(proposal.destination.world.0.get()));
        grant.destination_session = Some(hex_u128(proposal.destination.id.0.get()));
        if let Some(staged) = authority.staged_grid() {
            grant.payload_sha256 = Some(hex_bytes(&staged.payload_digest));
            grant.structural_sha256 = Some(hex_bytes(&staged.structural_digest));
        }
        if payload_state != PAYLOAD_RETAINED {
            grant.reason = Some(if payload_state == "missing" {
                REASON_PAYLOAD_MISSING
            } else {
                REASON_PAYLOAD_CORRUPT
            });
            return grant;
        }
        if authority.hold().is_some() {
            grant.reason = Some(REASON_HELD);
            return grant;
        }
        if authority.phase() != Phase::ActivationStarted {
            grant.reason = Some(REASON_WRONG_PHASE);
            return grant;
        }
        grant.state = STATE_GRANTED;
        grant.reason = None;
        grant
    }
}

/// The canonical attempt identifier `heimdall-attempt.v1:<cluster>:<origin>:<sequence>:<attempt>`.
pub fn attempt_key(cluster: ClusterId, origin: &str, sequence: u64, attempt: u128) -> String {
    format!(
        "{ATTEMPT_SCHEMA}:{}:{origin}:{sequence}:{}",
        hex_u128(cluster.0.get()),
        hex_u128(attempt)
    )
}

pub fn hex_u128(value: u128) -> String {
    format!("{value:032x}")
}

pub fn hex_bytes(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        text.push_str(&format!("{byte:02x}"));
    }
    text
}
