//! Q2: a source that rebooted between the destination save and the source
//! cleanup retires from its new session. This is accepted only when the
//! Controller's own durable enrollment history shows that session was
//! operator-enrolled later than the proposal's source session, for the same
//! node and world. Every other case is refused, and every row of every table
//! is left byte-for-byte unchanged.

use heimdall_authority::{
    AttemptId, AttemptKey, CleanupExpectation, CleanupReceipt, ClusterId, GridKey, LogicalGridId,
    NodeId, Owner, OwnerEpoch, Phase, Proposal, Replica, SaveReceipt, Session, SessionId,
    StagedGrid, TransferId, TransitionError, WorldId,
};
use heimdall_controller::{AuthorityStore, Command, StoreError};
use rusqlite::{Connection, OpenFlags};
use sha2::{Digest, Sha256};
use std::num::{NonZeroU64, NonZeroU128};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

const PAYLOAD: &[u8] = b"succession payload";

fn id(value: u128) -> NonZeroU128 {
    NonZeroU128::new(value).unwrap()
}

fn session(node: &str, world: u128, generation: u128) -> Session {
    Session {
        cluster: ClusterId(id(1)),
        node: NodeId::new(node).unwrap(),
        world: WorldId(id(world)),
        id: SessionId(id(generation)),
    }
}

fn proposal() -> Proposal {
    Proposal {
        key: AttemptKey {
            transfer: TransferId {
                cluster: ClusterId(id(1)),
                origin: NodeId::new("alpha").unwrap(),
                sequence: NonZeroU64::new(1).unwrap(),
            },
            attempt: AttemptId(id(77)),
        },
        grid: GridKey {
            cluster: ClusterId(id(1)),
            logical_id: LogicalGridId(id(0x31)),
        },
        source: session("alpha", 6, 0x10),
        source_local_entity: 41,
        destination: session("beta", 8, 0x12),
        expected_epoch: OwnerEpoch(1),
    }
}

fn staged() -> StagedGrid {
    StagedGrid {
        payload_digest: Sha256::digest(PAYLOAD).into(),
        structural_digest: [4; 32],
    }
}

fn saved() -> SaveReceipt {
    let proposal = proposal();
    SaveReceipt {
        attempt: proposal.key.clone(),
        logical_grid: proposal.grid,
        replica: Replica {
            session: proposal.destination.clone(),
            local_entity: 900,
        },
        save_generation: NonZeroU64::new(1).unwrap(),
        grid: staged(),
    }
}

fn cleanup() -> CleanupReceipt {
    let proposal = proposal();
    let expected = CleanupExpectation::derive(&proposal, &staged(), &saved());
    CleanupReceipt {
        attempt: proposal.key.clone(),
        logical_grid: proposal.grid,
        removed: expected.removed,
        save_generation: NonZeroU64::new(2).unwrap(),
        checkpoint_digest: expected.checkpoint_digest,
    }
}

struct Lab(PathBuf);

impl Drop for Lab {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Lab {
    fn new(label: &str) -> Self {
        let stamp = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "heimdall-succession-{label}-{}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn database(&self) -> PathBuf {
        self.0.join("authority.db")
    }
}

fn store_rows(database: &Path) -> Vec<(String, Vec<String>)> {
    let connection =
        Connection::open_with_flags(database, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let tables: Vec<String> = connection
        .prepare(
            "SELECT name FROM sqlite_schema WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
        )
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    tables
        .into_iter()
        .map(|table| {
            let mut statement = connection
                .prepare(&format!("SELECT * FROM \"{table}\" ORDER BY rowid"))
                .unwrap();
            let columns = statement.column_count();
            let rows = statement
                .query_map([], |row| {
                    let values: Vec<rusqlite::types::Value> = (0..columns)
                        .map(|index| row.get(index))
                        .collect::<Result<_, _>>()?;
                    Ok(format!("{values:?}"))
                })
                .unwrap()
                .map(Result::unwrap)
                .collect();
            (table, rows)
        })
        .collect()
}

/// Drive the transfer to DestinationSaved (revision 7) with the given
/// enrollment history recorded first, in order.
fn saved_store(lab: &Lab, history: &[Session]) -> AuthorityStore {
    let proposal = proposal();
    let mut store = AuthorityStore::open(&lab.database(), ClusterId(id(1))).unwrap();
    for (index, enrolled) in history.iter().enumerate() {
        store
            .record_enrollment(enrolled, [index as u8 + 1; 32], 1_000 + index as u64)
            .unwrap();
    }
    let owner = Owner {
        node: NodeId::new("alpha").unwrap(),
        epoch: OwnerEpoch(1),
    };
    let receipt = saved();
    for (index, command) in [
        Command::Register(&owner),
        Command::Begin(&proposal),
        Command::Fence(&proposal, &proposal.source),
        Command::Stage(&proposal, &proposal.destination, staged(), PAYLOAD),
        Command::Grant(&proposal),
        Command::StartActivation(&proposal, &proposal.destination),
        Command::Accept(&proposal, &receipt),
    ]
    .into_iter()
    .enumerate()
    {
        store
            .apply(proposal.grid, index as i64, id(index as u128 + 1), command)
            .unwrap();
    }
    store
}

fn retire_as(
    store: &mut AuthorityStore,
    request: u128,
    successor: &Session,
) -> Result<i64, StoreError> {
    let proposal = proposal();
    let receipt = cleanup();
    store
        .apply(
            proposal.grid,
            7,
            id(request),
            Command::RetireBySuccessor(&proposal, &receipt, successor),
        )
        .map(|decision| decision.revision)
}

#[test]
fn a_later_enrolled_session_of_the_same_node_and_world_retires_the_source() {
    let lab = Lab::new("accept");
    // History: alpha s09 (older), alpha s10 (the proposal's source), beta,
    // alpha s11 (the rebooted source, later), alpha in another world.
    let mut store = saved_store(
        &lab,
        &[
            session("alpha", 6, 0x09),
            session("alpha", 6, 0x10),
            session("beta", 8, 0x12),
            session("alpha", 6, 0x11),
            session("alpha", 7, 0x13),
        ],
    );
    let before = store_rows(&lab.database());
    let refused = |result: Result<i64, StoreError>, expected: &str| {
        let detail = format!("{result:?}");
        assert!(detail.contains(expected), "{detail}");
    };

    // An older session of the same node and world.
    refused(
        retire_as(&mut store, 100, &session("alpha", 6, 0x09)),
        "SuccessionUnproven",
    );
    // A different node.
    refused(
        retire_as(&mut store, 101, &session("beta", 8, 0x12)),
        &format!("{:?}", TransitionError::ScopeMismatch),
    );
    // The same node in a different world, even though it was enrolled later.
    refused(
        retire_as(&mut store, 102, &session("alpha", 7, 0x13)),
        &format!("{:?}", TransitionError::ScopeMismatch),
    );
    // A session the Controller never enrolled.
    refused(
        retire_as(&mut store, 103, &session("alpha", 6, 0x14)),
        "SuccessionUnproven",
    );
    // The source session itself is not a successor (it uses plain Retire).
    refused(
        retire_as(&mut store, 104, &session("alpha", 6, 0x10)),
        &format!("{:?}", TransitionError::ScopeMismatch),
    );
    // A receipt that claims the successor was the removed copy is a forged
    // removal: the committed expectation names the original source replica.
    let forged = {
        let mut receipt = cleanup();
        receipt.removed.session = session("alpha", 6, 0x11);
        receipt
    };
    let proposal = proposal();
    let successor = session("alpha", 6, 0x11);
    assert!(
        store
            .apply(
                proposal.grid,
                7,
                id(105),
                Command::RetireBySuccessor(&proposal, &forged, &successor),
            )
            .is_err()
    );

    assert_eq!(
        store_rows(&lab.database()),
        before,
        "a refused successor retire changed the store"
    );

    // Positive control: the later-enrolled session of the same node and world.
    assert_eq!(retire_as(&mut store, 106, &successor).unwrap(), 8);
    let (_, authority) = store.load(proposal.grid).unwrap().unwrap();
    assert_eq!(authority.phase(), Phase::SourceRetired);
    assert_eq!(authority.writer().map(NodeId::as_str), Some("beta"));
    assert_eq!(store.load_payload(&proposal).unwrap(), None);
    // The exact replay returns the recorded decision.
    let replay = store
        .apply(
            proposal.grid,
            7,
            id(106),
            Command::RetireBySuccessor(&proposal, &cleanup(), &successor),
        )
        .unwrap();
    assert!(replay.replayed_request);
    assert_eq!(replay.revision, 8);
}

#[test]
fn a_forged_history_cannot_prove_succession() {
    let lab = Lab::new("forged");
    // The Controller never enrolled the proposal's source session; only the
    // claimed successor is in the history. A successor of a session this
    // Controller never saw proves nothing.
    let mut store = saved_store(&lab, &[session("beta", 8, 0x12), session("alpha", 6, 0x11)]);
    let before = store_rows(&lab.database());
    let result = retire_as(&mut store, 200, &session("alpha", 6, 0x11));
    assert!(
        matches!(result, Err(StoreError::SuccessionUnproven)),
        "{result:?}"
    );
    assert_eq!(store_rows(&lab.database()), before);

    // An empty history proves nothing either.
    let empty = Lab::new("empty");
    let mut store = saved_store(&empty, &[]);
    let before = store_rows(&empty.database());
    let result = retire_as(&mut store, 201, &session("alpha", 6, 0x11));
    assert!(
        matches!(result, Err(StoreError::SuccessionUnproven)),
        "{result:?}"
    );
    assert_eq!(store_rows(&empty.database()), before);
}

/// Drive the transfer to ActivationStarted (revision 6).
fn activated_store(lab: &Lab, history: &[Session]) -> AuthorityStore {
    let proposal = proposal();
    let mut store = AuthorityStore::open(&lab.database(), ClusterId(id(1))).unwrap();
    for (index, enrolled) in history.iter().enumerate() {
        store
            .record_enrollment(enrolled, [index as u8 + 1; 32], 1_000 + index as u64)
            .unwrap();
    }
    let owner = Owner {
        node: NodeId::new("alpha").unwrap(),
        epoch: OwnerEpoch(1),
    };
    for (index, command) in [
        Command::Register(&owner),
        Command::Begin(&proposal),
        Command::Fence(&proposal, &proposal.source),
        Command::Stage(&proposal, &proposal.destination, staged(), PAYLOAD),
        Command::Grant(&proposal),
        Command::StartActivation(&proposal, &proposal.destination),
    ]
    .into_iter()
    .enumerate()
    {
        store
            .apply(proposal.grid, index as i64, id(index as u128 + 1), command)
            .unwrap();
    }
    store
}

fn accept_as(
    store: &mut AuthorityStore,
    request: u128,
    successor: &Session,
) -> Result<i64, StoreError> {
    let proposal = proposal();
    let receipt = saved();
    store
        .apply(
            proposal.grid,
            6,
            id(request),
            Command::AcceptBySuccessor(&proposal, &receipt, successor),
        )
        .map(|decision| decision.revision)
}

#[test]
fn a_restarted_destination_acknowledges_from_its_later_enrolled_session() {
    let lab = Lab::new("accept-successor");
    // History: beta s11 (older), alpha (source), beta s12 (the proposal's
    // destination), beta s15 (the restarted destination, later), beta in
    // another world.
    let mut store = activated_store(
        &lab,
        &[
            session("beta", 8, 0x11),
            session("alpha", 6, 0x10),
            session("beta", 8, 0x12),
            session("beta", 8, 0x15),
            session("beta", 9, 0x16),
        ],
    );
    let before = store_rows(&lab.database());
    let refused = |result: Result<i64, StoreError>, expected: &str| {
        let detail = format!("{result:?}");
        assert!(detail.contains(expected), "{detail}");
    };
    let scope = format!("{:?}", TransitionError::ScopeMismatch);

    // An older session of the destination node.
    refused(
        accept_as(&mut store, 300, &session("beta", 8, 0x11)),
        "SuccessionUnproven",
    );
    // A different node (the source).
    refused(
        accept_as(&mut store, 301, &session("alpha", 6, 0x10)),
        &scope,
    );
    // The same node in another world, enrolled later.
    refused(
        accept_as(&mut store, 302, &session("beta", 9, 0x16)),
        &scope,
    );
    // Never enrolled.
    refused(
        accept_as(&mut store, 303, &session("beta", 8, 0x17)),
        "SuccessionUnproven",
    );
    // The destination session itself is not its own successor.
    refused(
        accept_as(&mut store, 304, &session("beta", 8, 0x12)),
        &scope,
    );
    // A receipt naming the successor as the saved copy is forged: the
    // destination session spawned and saved it.
    let forged = {
        let mut receipt = saved();
        receipt.replica.session = session("beta", 8, 0x15);
        receipt
    };
    let proposal = proposal();
    let successor = session("beta", 8, 0x15);
    assert!(
        store
            .apply(
                proposal.grid,
                6,
                id(305),
                Command::AcceptBySuccessor(&proposal, &forged, &successor),
            )
            .is_err()
    );
    assert_eq!(
        store_rows(&lab.database()),
        before,
        "a refused successor acknowledge changed the store"
    );

    // Positive control.
    assert_eq!(accept_as(&mut store, 306, &successor).unwrap(), 7);
    let (_, authority) = store.load(proposal.grid).unwrap().unwrap();
    assert_eq!(authority.phase(), Phase::DestinationSaved);
    assert_eq!(authority.writer().map(NodeId::as_str), Some("beta"));
}

#[test]
fn a_forged_history_cannot_prove_a_destination_successor() {
    let lab = Lab::new("accept-forged");
    let mut store = activated_store(&lab, &[session("alpha", 6, 0x10), session("beta", 8, 0x15)]);
    let before = store_rows(&lab.database());
    let result = accept_as(&mut store, 400, &session("beta", 8, 0x15));
    assert!(
        matches!(result, Err(StoreError::SuccessionUnproven)),
        "{result:?}"
    );
    assert_eq!(store_rows(&lab.database()), before);
}

/// The acceptance case at the store: the original destination's acknowledge
/// committed but its reply was lost; after a restart the new session re-sends
/// the identical request. It must replay, not conflict and not apply twice.
/// The same holds for a source retire re-sent after a reboot.
#[test]
fn a_request_re_sent_by_a_successor_replays_the_original_decision() {
    let lab = Lab::new("successor-replay");
    let mut store = activated_store(
        &lab,
        &[
            session("alpha", 6, 0x10),
            session("beta", 8, 0x12),
            session("beta", 8, 0x15),
            session("alpha", 6, 0x11),
        ],
    );
    let proposal = proposal();
    let receipt = saved();
    let first = store
        .apply(
            proposal.grid,
            6,
            id(500),
            Command::Accept(&proposal, &receipt),
        )
        .unwrap();
    assert_eq!(first.revision, 7);
    let after_accept = store_rows(&lab.database());
    let replay = store
        .apply(
            proposal.grid,
            6,
            id(500),
            Command::AcceptBySuccessor(&proposal, &receipt, &session("beta", 8, 0x15)),
        )
        .unwrap();
    assert!(replay.replayed_request, "{replay:?}");
    assert_eq!(replay.revision, 7);
    assert_eq!(store_rows(&lab.database()), after_accept);

    let cleanup = cleanup();
    let retired = store
        .apply(
            proposal.grid,
            7,
            id(501),
            Command::Retire(&proposal, &cleanup),
        )
        .unwrap();
    assert_eq!(retired.revision, 8);
    let after_retire = store_rows(&lab.database());
    let replay = store
        .apply(
            proposal.grid,
            7,
            id(501),
            Command::RetireBySuccessor(&proposal, &cleanup, &session("alpha", 6, 0x11)),
        )
        .unwrap();
    assert!(replay.replayed_request, "{replay:?}");
    assert_eq!(replay.revision, 8);
    assert_eq!(store_rows(&lab.database()), after_retire);
}
