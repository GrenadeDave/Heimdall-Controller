use heimdall_authority::*;
use std::num::{NonZeroU64, NonZeroU128};

fn id(value: u128) -> NonZeroU128 {
    NonZeroU128::new(value).unwrap()
}

fn proposal() -> Proposal {
    let cluster = ClusterId(id(1));
    let session = |name, world, generation| Session {
        cluster,
        node: NodeId::new(name).unwrap(),
        world: WorldId(id(world)),
        id: SessionId(id(generation)),
    };
    let source = session("Alpha", 10, 100);
    Proposal {
        key: AttemptKey {
            transfer: TransferId {
                cluster,
                origin: source.node.clone(),
                sequence: NonZeroU64::new(7).unwrap(),
            },
            attempt: AttemptId(id(1234)),
        },
        grid: GridKey {
            cluster,
            logical_id: LogicalGridId(id(900)),
        },
        source,
        source_local_entity: 42,
        destination: session("Beta", 20, 200),
        expected_epoch: OwnerEpoch(5),
    }
}

fn authority(proposal: &Proposal) -> Authority {
    Authority::new(
        proposal.grid,
        Owner {
            node: proposal.source.node.clone(),
            epoch: proposal.expected_epoch,
        },
    )
}

fn staged_grid() -> StagedGrid {
    StagedGrid {
        payload_digest: [1; 32],
        structural_digest: [2; 32],
    }
}

#[test]
fn keys_distinguish_equal_sequences_on_different_origins_and_replicas() {
    let request = proposal();
    let mut other = request.key.clone();
    other.transfer.origin = request.destination.node.clone();
    assert_ne!(request.key, other);
    assert_eq!(request.source.node.as_str(), "alpha");
    assert_eq!(NodeId::new("ALPHA").unwrap(), request.source.node);
    assert!(NodeId::new("invalid node").is_none());
    assert_ne!(
        Replica {
            session: request.source.clone(),
            local_entity: 11
        },
        Replica {
            session: request.destination.clone(),
            local_entity: 11
        }
    );
}

#[test]
fn fences_before_grant_and_advances_owner_exactly_once() {
    let request = proposal();
    let start = authority(&request);
    assert_eq!(start.phase(), Phase::SourceOwns);
    assert_eq!(start.writer(), Some(&request.source.node));
    let pending = start.begin(&request).unwrap();
    assert_eq!(pending.writer(), Some(&request.source.node));
    assert_eq!(
        pending.grant_destination(&request),
        Err(TransitionError::WrongPhase)
    );
    let fenced = pending.source_fenced(&request, &request.source).unwrap();
    assert_eq!(fenced.writer(), None);
    let staged = fenced
        .destination_staged(&request, &request.destination, staged_grid())
        .unwrap();
    assert_eq!(staged.writer(), None);
    let granted = staged.grant_destination(&request).unwrap();
    assert_eq!(
        granted.owner(),
        &Owner {
            node: request.destination.node.clone(),
            epoch: OwnerEpoch(6)
        }
    );
    assert_eq!(granted.phase(), Phase::DestinationGranted);
    assert_eq!(granted.writer(), None);
    assert_eq!(granted.grant_destination(&request).unwrap(), granted);
    assert_eq!(granted.begin(&request).unwrap(), granted);
}

#[test]
fn refuses_stale_epochs_foreign_worlds_and_overlapping_attempts() {
    let request = proposal();
    let start = authority(&request);
    let mut stale = request.clone();
    stale.expected_epoch = OwnerEpoch(4);
    assert_eq!(start.begin(&stale), Err(TransitionError::UnexpectedEpoch));
    stale.expected_epoch = OwnerEpoch(6);
    assert_eq!(start.begin(&stale), Err(TransitionError::UnexpectedEpoch));

    let pending = start.begin(&request).unwrap();
    let mut other = request.clone();
    other.key.attempt = AttemptId(id(5678));
    assert_eq!(
        pending.begin(&other),
        Err(TransitionError::AttemptInProgress)
    );
    let mut wrong_session = request.source.clone();
    wrong_session.id = SessionId(id(101));
    assert_eq!(
        pending.source_fenced(&request, &wrong_session),
        Err(TransitionError::ScopeMismatch)
    );
    let fenced = pending.source_fenced(&request, &request.source).unwrap();
    let mut wrong_world = request.destination.clone();
    wrong_world.world = WorldId(id(21));
    assert_eq!(
        fenced.destination_staged(&request, &wrong_world, staged_grid()),
        Err(TransitionError::ScopeMismatch)
    );
    assert_eq!(fenced.writer(), None);
}

#[test]
fn a_lost_save_response_holds_the_grid_until_exact_evidence_arrives() {
    let request = proposal();
    let granted = authority(&request)
        .begin(&request)
        .unwrap()
        .source_fenced(&request, &request.source)
        .unwrap()
        .destination_staged(&request, &request.destination, staged_grid())
        .unwrap()
        .grant_destination(&request)
        .unwrap();
    let started = granted
        .start_activation(&request, &request.destination)
        .unwrap()
        .unwrap();
    assert_eq!(
        started
            .start_activation(&request, &request.destination)
            .unwrap(),
        None
    );

    let held = started
        .hold_activation(&request, &request.destination, Hold::SaveUncertain)
        .unwrap();
    assert_eq!(held.hold(), Some(Hold::SaveUncertain));
    assert_eq!(held.owner(), granted.owner());
    assert_eq!(held.writer(), None);
    assert_eq!(
        held.start_activation(&request, &request.destination),
        Err(TransitionError::Held)
    );
    let mut cleanup = CleanupReceipt {
        attempt: request.key.clone(),
        logical_grid: request.grid,
        removed: Replica {
            session: request.source.clone(),
            local_entity: request.source_local_entity,
        },
        save_generation: NonZeroU64::new(11).unwrap(),
        checkpoint_digest: [55; 32],
    };
    assert_eq!(
        held.retire_source(&request, &cleanup),
        Err(TransitionError::WrongPhase)
    );

    let receipt = SaveReceipt {
        attempt: request.key.clone(),
        logical_grid: request.grid,
        replica: Replica {
            session: request.destination.clone(),
            local_entity: 123,
        },
        save_generation: NonZeroU64::new(1).unwrap(),
        grid: staged_grid(),
    };
    assert_eq!(held.hold(), Some(Hold::SaveUncertain));
    assert_eq!(held.writer(), None);

    let mut wrong_session = receipt.clone();
    wrong_session.replica.session = request.source.clone();
    assert_eq!(
        held.accept_saved(&request, &wrong_session),
        Err(TransitionError::ScopeMismatch)
    );
    assert_eq!(held.hold(), Some(Hold::SaveUncertain));
    assert_eq!(held.writer(), None);

    let mut wrong_attempt = receipt.clone();
    wrong_attempt.attempt.attempt = AttemptId(id(5678));
    assert_eq!(
        held.accept_saved(&request, &wrong_attempt),
        Err(TransitionError::ScopeMismatch)
    );
    assert_eq!(held.hold(), Some(Hold::SaveUncertain));
    assert_eq!(held.writer(), None);

    let mut wrong_structure = receipt.clone();
    wrong_structure.grid.structural_digest[0] ^= 1;
    assert_eq!(
        held.accept_saved(&request, &wrong_structure),
        Err(TransitionError::EvidenceConflict)
    );
    assert_eq!(held.hold(), Some(Hold::SaveUncertain));
    assert_eq!(held.writer(), None);

    let saved = held.accept_saved(&request, &receipt).unwrap();
    assert_eq!(saved.hold(), None);
    assert_eq!(saved.writer(), Some(&request.destination.node));
    assert_eq!(saved.accept_saved(&request, &receipt).unwrap(), saved);

    // The accepted first-cleanup checkpoint is derived from committed state, not
    // chosen by the cleanup caller.
    let expectation = saved.cleanup_expectation().unwrap();
    assert_eq!(expectation.attempt, request.key);
    assert_eq!(expectation.logical_grid, request.grid);
    assert_eq!(expectation.removed, cleanup.removed);
    cleanup.checkpoint_digest = expectation.checkpoint_digest;

    let mut arbitrary = cleanup.clone();
    arbitrary.checkpoint_digest = [55; 32];
    assert_eq!(
        saved.retire_source(&request, &arbitrary),
        Err(TransitionError::EvidenceConflict)
    );
    assert_eq!(saved.phase(), Phase::DestinationSaved);
    assert_eq!(saved.staged_grid(), Some(staged_grid()));

    let mut foreign = request.clone();
    foreign.key.attempt = AttemptId(id(5678));
    let mut foreign_receipt = receipt.clone();
    foreign_receipt.attempt = foreign.key.clone();
    let mut foreign_cleanup = cleanup.clone();
    foreign_cleanup.checkpoint_digest =
        CleanupExpectation::derive(&foreign, &staged_grid(), &foreign_receipt).checkpoint_digest;
    assert_eq!(
        saved.retire_source(&request, &foreign_cleanup),
        Err(TransitionError::EvidenceConflict)
    );
    assert_eq!(saved.phase(), Phase::DestinationSaved);
    assert_eq!(saved.staged_grid(), Some(staged_grid()));

    let mut wrong = cleanup.clone();
    wrong.removed.local_entity += 1;
    assert_eq!(
        saved.retire_source(&request, &wrong),
        Err(TransitionError::ScopeMismatch)
    );
    assert_eq!(saved.phase(), Phase::DestinationSaved);
    assert_eq!(saved.writer(), Some(&request.destination.node));
    assert_eq!(saved.staged_grid(), Some(staged_grid()));

    let mut wrong_attempt = cleanup.clone();
    wrong_attempt.attempt.attempt = AttemptId(id(5678));
    assert_eq!(
        saved.retire_source(&request, &wrong_attempt),
        Err(TransitionError::ScopeMismatch)
    );
    assert_eq!(saved.phase(), Phase::DestinationSaved);
    assert_eq!(saved.writer(), Some(&request.destination.node));
    assert_eq!(saved.staged_grid(), Some(staged_grid()));

    let mut wrong_session = cleanup.clone();
    wrong_session.removed.session.id = SessionId(id(101));
    assert_eq!(
        saved.retire_source(&request, &wrong_session),
        Err(TransitionError::ScopeMismatch)
    );
    assert_eq!(saved.phase(), Phase::DestinationSaved);
    assert_eq!(saved.writer(), Some(&request.destination.node));
    assert_eq!(saved.staged_grid(), Some(staged_grid()));

    let retired = saved.retire_source(&request, &cleanup).unwrap();
    assert_eq!(retired.retire_source(&request, &cleanup).unwrap(), retired);
    let mut conflict = cleanup.clone();
    conflict.checkpoint_digest[0] ^= 1;
    assert_eq!(
        retired.retire_source(&request, &conflict),
        Err(TransitionError::EvidenceConflict)
    );
    assert_eq!(retired.phase(), Phase::SourceRetired);
    assert_eq!(retired.writer(), Some(&request.destination.node));

    let mut returning = request.clone();
    returning.source = request.destination.clone();
    returning.source_local_entity = receipt.replica.local_entity;
    returning.destination = request.source.clone();
    returning.expected_epoch = OwnerEpoch(6);
    returning.key.transfer.origin = returning.source.node.clone();
    returning.key.attempt = AttemptId(id(9012));
    assert_eq!(
        saved.begin(&returning),
        Err(TransitionError::AttemptInProgress)
    );
    let return_intent = retired.begin(&returning).unwrap();
    assert_eq!(return_intent.writer(), Some(&returning.source.node));
    assert_eq!(
        return_intent.accept_saved(&request, &receipt),
        Err(TransitionError::ScopeMismatch)
    );
    let returned_grant = return_intent
        .source_fenced(&returning, &returning.source)
        .unwrap()
        .destination_staged(&returning, &returning.destination, staged_grid())
        .unwrap()
        .grant_destination(&returning)
        .unwrap();
    assert_eq!(
        returned_grant.owner(),
        &Owner {
            node: request.source.node.clone(),
            epoch: OwnerEpoch(7)
        }
    );

    // Complete the return at the newer epoch, then deliver the first trip's
    // save receipt. It must be rejected without changing the current writer.
    let return_activation = returned_grant
        .start_activation(&returning, &returning.destination)
        .unwrap()
        .unwrap();
    let return_receipt = SaveReceipt {
        attempt: returning.key.clone(),
        logical_grid: returning.grid,
        replica: Replica {
            session: returning.destination.clone(),
            local_entity: 321,
        },
        save_generation: NonZeroU64::new(2).unwrap(),
        grid: staged_grid(),
    };
    let returned_saved = return_activation
        .accept_saved(&returning, &return_receipt)
        .unwrap();
    assert_eq!(returned_saved.owner().epoch, OwnerEpoch(7));
    assert_eq!(returned_saved.writer(), Some(&request.source.node));
    assert_eq!(
        returned_saved.accept_saved(&returning, &receipt),
        Err(TransitionError::ScopeMismatch)
    );
    assert_eq!(returned_saved.phase(), Phase::DestinationSaved);
    assert_eq!(returned_saved.writer(), Some(&request.source.node));
}
