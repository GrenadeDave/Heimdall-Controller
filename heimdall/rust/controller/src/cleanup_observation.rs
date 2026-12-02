//! Versioned read-only cleanup observation.
//!
//! The C# bridge writes one observation for one node. This module validates the
//! envelope and feeds its `snapshot` into the F17 `CleanupPolicy::evaluate`
//! evaluator. Nothing here mutates the snapshot, the policy or game state.
//!
//! `snapshot` keeps the exact F17 shape so the evaluator is unchanged. The
//! envelope adds the source session, provider status, cost and the explicit list
//! of observations the bridge could not make.

use crate::cleanup::{
    CLEANUP_SCHEMA_VERSION, CleanupCounts, CleanupPolicy, CleanupPreview, CleanupSnapshot,
    SignalHold,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const CLEANUP_OBSERVATION_CONTRACT: &str = "heimdall.cleanup.observation";
pub const CLEANUP_PREVIEW_CONTRACT: &str = "heimdall.cleanup.preview";
pub const CLEANUP_OBSERVATION_SCHEMA_VERSION: u32 = 1;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanupObservation {
    pub contract: String,
    pub schema_version: u32,
    pub source: ObservationSource,
    pub cluster_id: String,
    pub fresh_for_ms: u64,
    pub snapshot: CleanupSnapshot,
    pub providers: Vec<ProtectionProviderStatus>,
    pub cost: ObservationCost,
    pub unverified: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ObservationSource {
    pub node_id: String,
    pub session_id: String,
    pub world_path: String,
    pub world_id: Option<String>,
    pub engine: String,
    pub plugin: String,
    pub thread_id: u32,
    pub thread_name: String,
    pub elapsed_play_time_ms: u64,
    pub simulation_frame: u64,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProviderState {
    Available,
    Unavailable,
    Stale,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProtectionProviderStatus {
    pub id: String,
    pub state: ProviderState,
    pub observed_at_unix_ms: Option<u64>,
    pub detail: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ObservationCost {
    pub grids_read: u64,
    pub blocks_read: u64,
    pub floating_items_read: u64,
    pub players_read: u64,
    pub zones_read: u64,
    pub elapsed_ms: u64,
    pub limits: ObservationLimits,
    pub truncated: bool,
    pub engine_reads: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ObservationLimits {
    pub max_grids: u64,
    pub max_blocks: u64,
    pub max_floating_items: u64,
    pub max_players: u64,
}

/// The dashboard-facing projection. It keeps the complete F17 preview rather
/// than flattening it, so a client can render counts, signal holds and every
/// candidate reason without a second request.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanupObservationPreview {
    pub contract: &'static str,
    pub schema_version: u32,
    pub source: ObservationSource,
    pub snapshot_age_ms: u64,
    pub snapshot_stale: bool,
    pub providers: Vec<ProtectionProviderStatus>,
    pub cost: ObservationCost,
    pub unverified: Vec<String>,
    pub preview: CleanupPreview,
}

impl CleanupObservation {
    pub fn validate(&self) -> Result<(), String> {
        if self.contract != CLEANUP_OBSERVATION_CONTRACT {
            return Err(format!(
                "contract must be {CLEANUP_OBSERVATION_CONTRACT}, got {}",
                self.contract
            ));
        }
        if self.schema_version != CLEANUP_OBSERVATION_SCHEMA_VERSION {
            return Err(format!(
                "schemaVersion must be {CLEANUP_OBSERVATION_SCHEMA_VERSION}"
            ));
        }
        if self.snapshot.schema_version != CLEANUP_SCHEMA_VERSION {
            return Err(format!(
                "snapshot.schemaVersion must be {CLEANUP_SCHEMA_VERSION}"
            ));
        }
        if self.cluster_id.trim().is_empty() || self.snapshot.cluster_id.trim().is_empty() {
            return Err("cluster id must not be empty".into());
        }
        if self.cluster_id != self.snapshot.cluster_id {
            return Err("envelope and snapshot cluster ids differ".into());
        }
        if self.source.node_id.trim().is_empty() {
            return Err("source.nodeId must not be empty".into());
        }
        if self.source.session_id.trim().is_empty() {
            return Err("source.sessionId must not be empty".into());
        }
        if self.source.thread_id == 0 {
            return Err("source.threadId must not be zero".into());
        }
        if self.snapshot.captured_at_unix_ms == 0 {
            return Err("snapshot.capturedAtUnixMs must not be zero".into());
        }
        if self.fresh_for_ms == 0 {
            return Err("freshForMs must be greater than zero".into());
        }
        if self.cost.limits.max_grids == 0
            || self.cost.limits.max_blocks == 0
            || self.cost.limits.max_floating_items == 0
            || self.cost.limits.max_players == 0
        {
            return Err("observation limits must all be greater than zero".into());
        }
        if self.cost.grids_read > self.cost.limits.max_grids
            || self.cost.blocks_read > self.cost.limits.max_blocks
            || self.cost.floating_items_read > self.cost.limits.max_floating_items
            || self.cost.players_read > self.cost.limits.max_players
        {
            return Err("observation cost exceeds its declared limits".into());
        }

        let mut signal_ids = BTreeSet::new();
        for signal in &self.snapshot.signals {
            if signal.id.trim().is_empty() {
                return Err("a signal id is empty".into());
            }
            if !signal_ids.insert(signal.id.as_str()) {
                return Err(format!("duplicate signal id {}", signal.id));
            }
            if signal
                .observed_at_unix_ms
                .is_some_and(|observed| observed > self.snapshot.captured_at_unix_ms)
            {
                return Err(format!("signal {} is newer than the snapshot", signal.id));
            }
            if signal.stale_after_ms == Some(0) {
                return Err(format!("signal {} has a zero stale bound", signal.id));
            }
        }

        let mut provider_ids = BTreeSet::new();
        for provider in &self.providers {
            if provider.id.trim().is_empty() {
                return Err("a provider id is empty".into());
            }
            if !provider_ids.insert(provider.id.as_str()) {
                return Err(format!("duplicate provider id {}", provider.id));
            }
        }

        let mut zone_ids = BTreeSet::new();
        for zone in &self.snapshot.zones {
            if zone.id.trim().is_empty() {
                return Err("a zone id is empty".into());
            }
            if !zone_ids.insert(zone.id.as_str()) {
                return Err(format!("duplicate zone id {}", zone.id));
            }
            if !zone.center.iter().all(|value| value.is_finite()) || !zone.radius_m.is_finite() {
                return Err(format!("zone {} has a non-finite geometry", zone.id));
            }
            if zone.radius_m <= 0.0 {
                return Err(format!("zone {} has a non-positive radius", zone.id));
            }
        }

        let mut group_ids = BTreeSet::new();
        let mut member_ids = BTreeSet::new();
        for group in &self.snapshot.grid_groups {
            if group.id.trim().is_empty() {
                return Err("a grid group id is empty".into());
            }
            if !group_ids.insert(group.id.as_str()) {
                return Err(format!("duplicate grid group id {}", group.id));
            }
            if group.members.is_empty() {
                return Err(format!("grid group {} has no members", group.id));
            }
            for member in &group.members {
                if member.grid_id.trim().is_empty() {
                    return Err(format!("grid group {} has an empty member id", group.id));
                }
                if !member_ids.insert(member.grid_id.as_str()) {
                    return Err(format!(
                        "grid {} appears in more than one group or twice",
                        member.grid_id
                    ));
                }
                if !member.position.iter().all(|value| value.is_finite()) {
                    return Err(format!("grid {} has a non-finite position", member.grid_id));
                }
            }
        }

        let mut item_ids = BTreeSet::new();
        for item in &self.snapshot.floating_items {
            if item.id.trim().is_empty() {
                return Err("a floating item id is empty".into());
            }
            if !item_ids.insert(item.id.as_str()) {
                return Err(format!("duplicate floating item id {}", item.id));
            }
            if !item.position.iter().all(|value| value.is_finite()) {
                return Err(format!(
                    "floating item {} has a non-finite position",
                    item.id
                ));
            }
        }

        let mut player_ids = BTreeSet::new();
        for player in &self.snapshot.players {
            if player.id.trim().is_empty() {
                return Err("a player id is empty".into());
            }
            if !player_ids.insert(player.id.as_str()) {
                return Err(format!("duplicate player id {}", player.id));
            }
            if !player.position.iter().all(|value| value.is_finite()) {
                return Err(format!("player {} has a non-finite position", player.id));
            }
        }

        Ok(())
    }

    pub fn snapshot_age_ms(&self, evaluated_at_unix_ms: u64) -> u64 {
        evaluated_at_unix_ms.saturating_sub(self.snapshot.captured_at_unix_ms)
    }

    pub fn preview(
        &self,
        policy: &CleanupPolicy,
        evaluated_at_unix_ms: u64,
        claims: &BTreeMap<String, String>,
    ) -> CleanupObservationPreview {
        let snapshot_age_ms = self.snapshot_age_ms(evaluated_at_unix_ms);
        CleanupObservationPreview {
            contract: CLEANUP_PREVIEW_CONTRACT,
            schema_version: CLEANUP_OBSERVATION_SCHEMA_VERSION,
            source: self.source.clone(),
            snapshot_age_ms,
            snapshot_stale: snapshot_age_ms > self.fresh_for_ms,
            providers: self.providers.clone(),
            cost: self.cost.clone(),
            unverified: self.unverified.clone(),
            preview: policy.evaluate(&self.snapshot, evaluated_at_unix_ms, claims),
        }
    }
}

/// A small, explicit projection used by tests and by callers that want only the
/// dashboard counts without the full candidate list.
pub fn preview_counts(preview: &CleanupPreview) -> CleanupCounts {
    preview.counts.clone()
}

/// A hold summary is kept visible even when every candidate is held, so a
/// client does not have to scan candidates to find the missing signal.
pub fn signal_holds(preview: &CleanupPreview) -> &[SignalHold] {
    &preview.signal_holds
}
