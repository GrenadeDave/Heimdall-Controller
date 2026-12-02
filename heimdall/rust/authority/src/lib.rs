//! Identity and session scope for the first-party authority model.

use serde::{Deserialize, Serialize};
use std::num::{NonZeroU64, NonZeroU128};

mod transition;

pub use transition::{
    Authority, CleanupExpectation, CleanupReceipt, Hold, Phase, Proposal, SaveReceipt,
    SnapshotError, StagedGrid, TransitionError,
};

#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(try_from = "String")]
pub struct NodeId(String);

impl NodeId {
    pub fn new(value: &str) -> Option<Self> {
        if value.is_empty()
            || value.len() > 64
            || !value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        {
            return None;
        }
        Some(Self(value.to_ascii_lowercase()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for NodeId {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        let node = Self::new(&value).ok_or("invalid node ID")?;
        if node.0 != value {
            return Err("stored node ID must be canonical");
        }
        Ok(node)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub struct ClusterId(pub NonZeroU128);

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub struct LogicalGridId(pub NonZeroU128);

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub struct WorldId(pub NonZeroU128);

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub struct SessionId(pub NonZeroU128);

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub struct AttemptId(pub NonZeroU128);

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub struct GridKey {
    pub cluster: ClusterId,
    pub logical_id: LogicalGridId,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
pub struct OwnerEpoch(pub u64);

impl OwnerEpoch {
    pub fn advance(self) -> Option<Self> {
        self.0.checked_add(1).map(Self)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub struct TransferId {
    pub cluster: ClusterId,
    pub origin: NodeId,
    pub sequence: NonZeroU64,
}

#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub struct AttemptKey {
    pub transfer: TransferId,
    pub attempt: AttemptId,
}

#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub struct Session {
    pub cluster: ClusterId,
    pub node: NodeId,
    pub world: WorldId,
    pub id: SessionId,
}

#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub struct Replica {
    pub session: Session,
    pub local_entity: i64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Owner {
    pub node: NodeId,
    pub epoch: OwnerEpoch,
}
