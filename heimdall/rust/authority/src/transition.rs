use crate::{AttemptKey, GridKey, NodeId, Owner, OwnerEpoch, Replica, Session};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::num::NonZeroU64;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Proposal {
    pub key: AttemptKey,
    pub grid: GridKey,
    pub source: Session,
    pub source_local_entity: i64,
    pub destination: Session,
    pub expected_epoch: OwnerEpoch,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum Phase {
    SourceOwns,
    IntentRecorded,
    SourceFenced,
    DestinationStaged,
    DestinationGranted,
    ActivationStarted,
    DestinationSaved,
    SourceRetired,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum Hold {
    ActivationUncertain,
    SaveUncertain,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct StagedGrid {
    pub payload_digest: [u8; 32],
    pub structural_digest: [u8; 32],
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SaveReceipt {
    pub attempt: AttemptKey,
    pub logical_grid: GridKey,
    pub replica: Replica,
    pub save_generation: NonZeroU64,
    pub grid: StagedGrid,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CleanupReceipt {
    pub attempt: AttemptKey,
    pub logical_grid: GridKey,
    pub removed: Replica,
    pub save_generation: NonZeroU64,
    pub checkpoint_digest: [u8; 32],
}

/// The first cleanup checkpoint the Controller will accept for one attempt.
///
/// It is derived from evidence committed before the source removal: the attempt,
/// the removed source replica, the accepted destination replica and the staged
/// payload/structure digests. A caller cannot pick the accepted value, so a
/// first cleanup carrying an arbitrary digest is refused before the staged
/// bytes are released. This does not observe the source engine itself; the
/// authenticated source-save observation remains a separate live requirement.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CleanupExpectation {
    pub attempt: AttemptKey,
    pub logical_grid: GridKey,
    pub removed: Replica,
    pub checkpoint_digest: [u8; 32],
}

impl CleanupExpectation {
    /// Domain separation for the committed cleanup checkpoint.
    pub const CHECKPOINT_DOMAIN: &'static [u8] = b"heimdall.cleanup.checkpoint.v1";

    /// Derive the accepted checkpoint from committed transfer state.
    ///
    /// `save_generation` is reported evidence on the receipt, not an input: no
    /// peer commits it before the removal, so it cannot be part of the expected
    /// value without inventing it.
    pub fn derive(proposal: &Proposal, staged: &StagedGrid, saved: &SaveReceipt) -> Self {
        let removed = Replica {
            session: proposal.source.clone(),
            local_entity: proposal.source_local_entity,
        };
        let mut hasher = Sha256::new();
        hasher.update(Self::CHECKPOINT_DOMAIN);
        hash_attempt(&mut hasher, &proposal.key);
        hash_replica(&mut hasher, &removed);
        hash_replica(&mut hasher, &saved.replica);
        hasher.update(staged.payload_digest);
        hasher.update(staged.structural_digest);
        Self {
            attempt: proposal.key.clone(),
            logical_grid: proposal.grid,
            removed,
            checkpoint_digest: hasher.finalize().into(),
        }
    }
}

fn hash_attempt(hasher: &mut Sha256, key: &AttemptKey) {
    hasher.update(key.transfer.cluster.0.get().to_be_bytes());
    hash_text(hasher, key.transfer.origin.as_str());
    hasher.update(key.transfer.sequence.get().to_be_bytes());
    hasher.update(key.attempt.0.get().to_be_bytes());
}

fn hash_replica(hasher: &mut Sha256, replica: &Replica) {
    hasher.update(replica.session.cluster.0.get().to_be_bytes());
    hash_text(hasher, replica.session.node.as_str());
    hasher.update(replica.session.world.0.get().to_be_bytes());
    hasher.update(replica.session.id.0.get().to_be_bytes());
    hasher.update(replica.local_entity.to_be_bytes());
}

fn hash_text(hasher: &mut Sha256, value: &str) {
    let bytes = value.as_bytes();
    hasher.update((bytes.len() as u16).to_be_bytes());
    hasher.update(bytes);
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TransitionError {
    ScopeMismatch,
    UnexpectedOwner,
    UnexpectedEpoch,
    AttemptInProgress,
    WrongPhase,
    EpochExhausted,
    Held,
    EvidenceConflict,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Authority {
    grid: GridKey,
    owner: Owner,
    phase: Phase,
    proposal: Option<Proposal>,
    staged: Option<StagedGrid>,
    receipt: Option<SaveReceipt>,
    cleanup: Option<CleanupReceipt>,
    hold: Option<Hold>,
}

#[derive(Debug, Eq, PartialEq)]
pub enum SnapshotError {
    Format,
    Version,
    InvalidState,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredAuthority {
    grid: GridKey,
    owner: Owner,
    phase: Phase,
    proposal: Option<Proposal>,
    staged: Option<StagedGrid>,
    receipt: Option<SaveReceipt>,
    cleanup: Option<CleanupReceipt>,
    hold: Option<Hold>,
}

impl Authority {
    pub fn new(grid: GridKey, owner: Owner) -> Self {
        Self {
            grid,
            owner,
            phase: Phase::SourceOwns,
            proposal: None,
            staged: None,
            receipt: None,
            cleanup: None,
            hold: None,
        }
    }

    pub fn owner(&self) -> &Owner {
        &self.owner
    }

    pub fn grid(&self) -> GridKey {
        self.grid
    }

    pub fn snapshot(&self) -> Result<Vec<u8>, SnapshotError> {
        serde_json::to_vec(&(1u8, self)).map_err(|_| SnapshotError::Format)
    }

    pub fn restore(bytes: &[u8]) -> Result<Self, SnapshotError> {
        if bytes.len() > 8 * 1024 {
            return Err(SnapshotError::Format);
        }
        let (version, state): (u8, StoredAuthority) =
            serde_json::from_slice(bytes).map_err(|_| SnapshotError::Format)?;
        if version != 1 {
            return Err(SnapshotError::Version);
        }
        let state = Self {
            grid: state.grid,
            owner: state.owner,
            phase: state.phase,
            proposal: state.proposal,
            staged: state.staged,
            receipt: state.receipt,
            cleanup: state.cleanup,
            hold: state.hold,
        };
        if state.rebuild().as_ref() == Some(&state) {
            Ok(state)
        } else {
            Err(SnapshotError::InvalidState)
        }
    }

    fn rebuild(&self) -> Option<Self> {
        if self.phase == Phase::SourceOwns {
            return Some(Self::new(self.grid, self.owner.clone()));
        }
        let proposal = self.proposal.as_ref()?;
        let initial = Owner {
            node: proposal.source.node.clone(),
            epoch: proposal.expected_epoch,
        };
        let intent = Self::new(self.grid, initial).begin(proposal).ok()?;
        if self.phase == Phase::IntentRecorded {
            return Some(intent);
        }
        let fenced = intent.source_fenced(proposal, &proposal.source).ok()?;
        if self.phase == Phase::SourceFenced {
            return match self.staged {
                Some(offered) => fenced
                    .source_offered(proposal, &proposal.source, offered)
                    .ok(),
                None => Some(fenced),
            };
        }
        let staged = fenced
            .destination_staged(proposal, &proposal.destination, self.staged?)
            .ok()?;
        if self.phase == Phase::DestinationStaged {
            return Some(staged);
        }
        let grant = staged.grant_destination(proposal).ok()?;
        if self.phase == Phase::DestinationGranted {
            return Some(grant);
        }
        let activation = grant
            .start_activation(proposal, &proposal.destination)
            .ok()??;
        if self.phase == Phase::ActivationStarted {
            return match self.hold {
                Some(reason) => activation
                    .hold_activation(proposal, &proposal.destination, reason)
                    .ok(),
                None => Some(activation),
            };
        }
        let saved = activation
            .accept_saved(proposal, self.receipt.as_ref()?)
            .ok()?;
        if self.phase == Phase::DestinationSaved {
            return Some(saved);
        }
        saved.retire_source(proposal, self.cleanup.as_ref()?).ok()
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    pub fn staged_grid(&self) -> Option<StagedGrid> {
        self.staged
    }

    pub fn proposal(&self) -> Option<&Proposal> {
        self.proposal.as_ref()
    }

    /// The cleanup receipt this authority will accept, derived only from state
    /// that was committed before the source removal. `None` until the
    /// destination save is accepted, because the removal cannot be expected
    /// before the copy is confirmed.
    pub fn cleanup_expectation(&self) -> Option<CleanupExpectation> {
        let proposal = self.proposal.as_ref()?;
        let staged = self.staged?;
        let saved = self.receipt.as_ref()?;
        Some(CleanupExpectation::derive(proposal, &staged, saved))
    }

    pub fn hold(&self) -> Option<Hold> {
        self.hold
    }

    /// Normal writes allowed by the authority model. Engine enforcement is a
    /// separate precondition and an activation grant is scoped to its attempt.
    pub fn writer(&self) -> Option<&NodeId> {
        match self.phase {
            Phase::SourceOwns
            | Phase::IntentRecorded
            | Phase::DestinationSaved
            | Phase::SourceRetired => Some(&self.owner.node),
            Phase::SourceFenced
            | Phase::DestinationStaged
            | Phase::DestinationGranted
            | Phase::ActivationStarted => None,
        }
    }

    pub fn begin(&self, proposal: &Proposal) -> Result<Self, TransitionError> {
        if proposal.grid != self.grid
            || proposal.key.transfer.cluster != self.grid.cluster
            || proposal.source.cluster != self.grid.cluster
            || proposal.destination.cluster != self.grid.cluster
            || proposal.key.transfer.origin != proposal.source.node
            || proposal.source.node == proposal.destination.node
            || proposal.source_local_entity == 0
        {
            return Err(TransitionError::ScopeMismatch);
        }
        if self.proposal.as_ref() == Some(proposal) {
            return Ok(self.clone());
        }
        if !matches!(self.phase, Phase::SourceOwns | Phase::SourceRetired) {
            return Err(TransitionError::AttemptInProgress);
        }
        if proposal.source.node != self.owner.node {
            return Err(TransitionError::UnexpectedOwner);
        }
        if proposal.expected_epoch != self.owner.epoch {
            return Err(TransitionError::UnexpectedEpoch);
        }
        Ok(Self {
            phase: Phase::IntentRecorded,
            proposal: Some(proposal.clone()),
            ..Self::new(self.grid, self.owner.clone())
        })
    }

    /// Record that the independent game-side source fence has been verified.
    pub fn source_fenced(
        &self,
        proposal: &Proposal,
        reporter: &Session,
    ) -> Result<Self, TransitionError> {
        self.advance(
            proposal,
            reporter,
            &proposal.source,
            Phase::IntentRecorded,
            Phase::SourceFenced,
        )
    }

    /// Record that the destination verified staging without writing a grid.
    /// The fenced source offers the exact bytes through the Coordinator (slice
    /// D): the digests are recorded while the phase stays `SourceFenced`. The
    /// destination's later `stage` must name the same digests.
    pub fn source_offered(
        &self,
        proposal: &Proposal,
        reporter: &Session,
        offered: StagedGrid,
    ) -> Result<Self, TransitionError> {
        self.require_proposal(proposal)?;
        if *reporter != proposal.source {
            return Err(TransitionError::ScopeMismatch);
        }
        if self.phase != Phase::SourceFenced {
            return Err(TransitionError::WrongPhase);
        }
        match self.staged {
            Some(existing) if existing == offered => Ok(self.clone()),
            Some(_) => Err(TransitionError::EvidenceConflict),
            None => Ok(Self {
                staged: Some(offered),
                ..self.clone()
            }),
        }
    }

    pub fn destination_staged(
        &self,
        proposal: &Proposal,
        reporter: &Session,
        staged: StagedGrid,
    ) -> Result<Self, TransitionError> {
        let mut next = self.advance(
            proposal,
            reporter,
            &proposal.destination,
            Phase::SourceFenced,
            Phase::DestinationStaged,
        )?;
        if next.staged.is_some_and(|existing| existing != staged) {
            return Err(TransitionError::EvidenceConflict);
        }
        next.staged = Some(staged);
        Ok(next)
    }

    /// This pure result must be persisted by the coordinator before use.
    pub fn grant_destination(&self, proposal: &Proposal) -> Result<Self, TransitionError> {
        self.require_proposal(proposal)?;
        match self.phase {
            Phase::DestinationGranted => Ok(self.clone()),
            Phase::DestinationStaged => {
                let epoch = self
                    .owner
                    .epoch
                    .advance()
                    .ok_or(TransitionError::EpochExhausted)?;
                let owner = Owner {
                    node: proposal.destination.node.clone(),
                    epoch,
                };
                Ok(Self {
                    owner,
                    phase: Phase::DestinationGranted,
                    ..self.clone()
                })
            }
            _ => Err(TransitionError::WrongPhase),
        }
    }

    /// The coordinator must persist this before sending a single spawn attempt.
    /// `None` is an exact replay and carries no permission to spawn.
    pub fn start_activation(
        &self,
        proposal: &Proposal,
        reporter: &Session,
    ) -> Result<Option<Self>, TransitionError> {
        if self.hold.is_some() {
            return Err(TransitionError::Held);
        }
        let next = self.advance(
            proposal,
            reporter,
            &proposal.destination,
            Phase::DestinationGranted,
            Phase::ActivationStarted,
        )?;
        Ok((self.phase != Phase::ActivationStarted).then_some(next))
    }

    pub fn hold_activation(
        &self,
        proposal: &Proposal,
        reporter: &Session,
        reason: Hold,
    ) -> Result<Self, TransitionError> {
        self.require_proposal(proposal)?;
        if reporter != &proposal.destination {
            return Err(TransitionError::ScopeMismatch);
        }
        if self.phase != Phase::ActivationStarted {
            return Err(TransitionError::WrongPhase);
        }
        if self.hold.is_some_and(|previous| previous != reason) {
            return Err(TransitionError::EvidenceConflict);
        }
        Ok(Self {
            hold: Some(reason),
            ..self.clone()
        })
    }

    /// Operator review (slice E): clear an activation hold after the evidence
    /// was checked out of band. The phase is unchanged; the destination may
    /// then acknowledge a durable save as usual.
    pub fn release_hold(&self, proposal: &Proposal) -> Result<Self, TransitionError> {
        self.require_proposal(proposal)?;
        if self.phase != Phase::ActivationStarted || self.hold.is_none() {
            return Err(TransitionError::WrongPhase);
        }
        Ok(Self {
            hold: None,
            ..self.clone()
        })
    }

    /// Operator review (slice E): abandon an attempt **before the grant**. The
    /// source keeps ownership at the same epoch, the proposal and any offered
    /// or staged digests are dropped, and the source may release its fence.
    /// After the grant the destination may already have activated, so an
    /// abandon there is refused: only release or retry apply.
    pub fn abandon(&self, proposal: &Proposal) -> Result<Self, TransitionError> {
        self.require_proposal(proposal)?;
        match self.phase {
            Phase::IntentRecorded | Phase::SourceFenced | Phase::DestinationStaged => {
                Ok(Self::new(self.grid, self.owner.clone()))
            }
            _ => Err(TransitionError::WrongPhase),
        }
    }

    /// Accept an independently verified engine receipt. Missing or conflicting
    /// evidence cannot clear a hold or confer normal write permission.
    pub fn accept_saved(
        &self,
        proposal: &Proposal,
        receipt: &SaveReceipt,
    ) -> Result<Self, TransitionError> {
        self.require_proposal(proposal)?;
        if receipt.attempt != proposal.key
            || receipt.logical_grid != proposal.grid
            || receipt.replica.session != proposal.destination
            || receipt.replica.local_entity == 0
        {
            return Err(TransitionError::ScopeMismatch);
        }
        if self.staged != Some(receipt.grid) {
            return Err(TransitionError::EvidenceConflict);
        }
        if let Some(recorded) = &self.receipt {
            return if recorded == receipt {
                Ok(self.clone())
            } else {
                Err(TransitionError::EvidenceConflict)
            };
        }
        if self.phase != Phase::ActivationStarted {
            return Err(TransitionError::WrongPhase);
        }
        Ok(Self {
            phase: Phase::DestinationSaved,
            receipt: Some(receipt.clone()),
            hold: None,
            ..self.clone()
        })
    }

    /// Called only after source removal and its save are verified by the bridge.
    pub fn retire_source(
        &self,
        proposal: &Proposal,
        cleanup: &CleanupReceipt,
    ) -> Result<Self, TransitionError> {
        if cleanup.attempt != proposal.key
            || cleanup.logical_grid != proposal.grid
            || cleanup.removed.session != proposal.source
            || cleanup.removed.local_entity != proposal.source_local_entity
        {
            return Err(TransitionError::ScopeMismatch);
        }
        let expectation = self
            .cleanup_expectation()
            .ok_or(TransitionError::WrongPhase)?;
        if cleanup.checkpoint_digest != expectation.checkpoint_digest {
            return Err(TransitionError::EvidenceConflict);
        }
        let mut next = self.advance(
            proposal,
            &cleanup.removed.session,
            &proposal.source,
            Phase::DestinationSaved,
            Phase::SourceRetired,
        )?;
        if next
            .cleanup
            .as_ref()
            .is_some_and(|stored| stored != cleanup)
        {
            return Err(TransitionError::EvidenceConflict);
        }
        next.cleanup = Some(cleanup.clone());
        Ok(next)
    }

    /// Retire reported by a **later boot** of the source node in the same
    /// world, after the original source session ended (for example, a reboot
    /// between the destination save and the source cleanup).
    ///
    /// The cleanup receipt still names the original source replica, because
    /// that is the copy that was removed and the committed checkpoint is
    /// derived from it. This pure check only proves that `successor` is a
    /// different session of the same node, world and cluster. It does **not**
    /// prove that `successor` came later: the coordinator must check that
    /// against its own durable enrollment history before persisting the result,
    /// and must never take that ordering from the request.
    pub fn retire_source_by_successor(
        &self,
        proposal: &Proposal,
        cleanup: &CleanupReceipt,
        successor: &Session,
    ) -> Result<Self, TransitionError> {
        let source = &proposal.source;
        if successor.cluster != source.cluster
            || successor.node != source.node
            || successor.world != source.world
            || successor.id == source.id
        {
            return Err(TransitionError::ScopeMismatch);
        }
        self.retire_source(proposal, cleanup)
    }

    /// Save receipt reported by a **later boot** of the destination node in
    /// the same world, after the session that spawned and saved the grid ended
    /// (for example, a crash after the save but before the reply arrived).
    ///
    /// The receipt still names the original destination replica: that session
    /// spawned and saved the copy, and the later boot loaded that same save.
    /// As with the successor retire, the caller only shows that the reporter is
    /// the same node and world under a different session; the store proves the
    /// ordering from its own enrollment history.
    pub fn accept_saved_by_successor(
        &self,
        proposal: &Proposal,
        receipt: &SaveReceipt,
        successor: &Session,
    ) -> Result<Self, TransitionError> {
        let destination = &proposal.destination;
        if successor.cluster != destination.cluster
            || successor.node != destination.node
            || successor.world != destination.world
            || successor.id == destination.id
        {
            return Err(TransitionError::ScopeMismatch);
        }
        self.accept_saved(proposal, receipt)
    }

    fn require_proposal(&self, proposal: &Proposal) -> Result<(), TransitionError> {
        if self.proposal.as_ref() == Some(proposal) {
            Ok(())
        } else {
            Err(TransitionError::ScopeMismatch)
        }
    }

    fn advance(
        &self,
        proposal: &Proposal,
        reporter: &Session,
        expected: &Session,
        from: Phase,
        to: Phase,
    ) -> Result<Self, TransitionError> {
        self.require_proposal(proposal)?;
        if reporter != expected {
            return Err(TransitionError::ScopeMismatch);
        }
        if self.phase == to {
            return Ok(self.clone());
        }
        if self.phase != from {
            return Err(TransitionError::WrongPhase);
        }
        Ok(Self {
            phase: to,
            ..self.clone()
        })
    }
}
