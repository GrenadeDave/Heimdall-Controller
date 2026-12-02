//! Policy and reply correlation for the first-party read-only bridge handshake.
//! The eventual transport supplies an authenticated connection and fresh token.

use std::collections::HashMap;
use std::num::NonZeroU128;
use std::time::{Duration, Instant};

pub const READ_HEALTH: u16 = 1;
pub const READ_TELEMETRY: u16 = 2;
pub const READ_GRID_STRUCTURE: u16 = 4;
const KNOWN_READS: u16 = READ_HEALTH | READ_TELEMETRY | READ_GRID_STRUCTURE;
const MAX_IN_FLIGHT: usize = 32;
const MAX_REQUEST_AGE: Duration = Duration::from_secs(10);

#[derive(Debug, Eq, PartialEq)]
pub struct Scope<'a> {
    pub cluster: NonZeroU128,
    pub node: &'a str,
    pub instance: NonZeroU128,
    pub world: NonZeroU128,
    pub generation: NonZeroU128,
}

#[derive(Debug)]
pub struct Offer<'a> {
    pub scope: Scope<'a>,
    pub oldest_version: u8,
    pub newest_version: u8,
    pub engine_fingerprint: [u8; 32],
    pub offered_reads: u16,
}

#[derive(Debug, Eq, PartialEq)]
pub enum Refusal {
    InvalidOffer,
    ScopeMismatch,
    StaleGeneration,
    IncompatibleVersion,
    NoCommonCapabilities,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Session {
    connection: NonZeroU128,
    generation: NonZeroU128,
    version: u8,
    reads: u16,
    approved_engine: bool,
}

impl Session {
    pub fn version(self) -> u8 {
        self.version
    }

    pub fn permitted_reads(self) -> u16 {
        self.reads
    }

    pub fn approved_engine(self) -> bool {
        self.approved_engine
    }
}

pub fn negotiate(
    expected: &Offer<'_>,
    peer: &Offer<'_>,
    connection: NonZeroU128,
) -> Result<Session, Refusal> {
    if [expected, peer].into_iter().any(|offer| {
        offer.oldest_version == 0
            || offer.oldest_version > offer.newest_version
            || offer.offered_reads & !KNOWN_READS != 0
            || offer.engine_fingerprint == [0; 32]
            || !valid_node(offer.scope.node)
    }) {
        return Err(Refusal::InvalidOffer);
    }

    let local = &expected.scope;
    let remote = &peer.scope;
    if local.cluster != remote.cluster
        || local.node != remote.node
        || local.instance != remote.instance
        || local.world != remote.world
    {
        return Err(Refusal::ScopeMismatch);
    }
    if local.generation != remote.generation {
        return Err(Refusal::StaleGeneration);
    }
    let newest = expected.newest_version.min(peer.newest_version);
    if newest < expected.oldest_version.max(peer.oldest_version) {
        return Err(Refusal::IncompatibleVersion);
    }
    let approved_engine = expected.engine_fingerprint == peer.engine_fingerprint;
    let mut reads = expected.offered_reads & peer.offered_reads;
    if !approved_engine {
        reads &= READ_HEALTH;
    }
    if reads == 0 {
        return Err(Refusal::NoCommonCapabilities);
    }
    Ok(Session {
        connection,
        generation: local.generation,
        version: newest,
        reads,
        approved_engine,
    })
}

fn valid_node(node: &str) -> bool {
    !node.is_empty()
        && node.len() <= 64
        && node.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_')
        })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Request {
    pub connection: NonZeroU128,
    pub generation: NonZeroU128,
    pub sequence: u64,
}

#[derive(Debug, Eq, PartialEq)]
pub enum CorrelationError {
    Backpressure,
    InvalidDeadline,
    SequenceExhausted,
    StaleSession,
    UnknownRequest,
    Expired,
}

pub struct Correlator {
    session: Session,
    sequence: u64,
    pending: HashMap<u64, Instant>,
}

impl Correlator {
    pub fn new(session: Session) -> Self {
        Self {
            session,
            sequence: 0,
            pending: HashMap::with_capacity(MAX_IN_FLIGHT),
        }
    }

    pub fn send(&mut self, now: Instant, age: Duration) -> Result<Request, CorrelationError> {
        if age.is_zero() || age > MAX_REQUEST_AGE {
            return Err(CorrelationError::InvalidDeadline);
        }
        self.pending.retain(|_, deadline| *deadline > now);
        if self.pending.len() == MAX_IN_FLIGHT {
            return Err(CorrelationError::Backpressure);
        }
        self.sequence = self
            .sequence
            .checked_add(1)
            .ok_or(CorrelationError::SequenceExhausted)?;
        let deadline = now
            .checked_add(age)
            .ok_or(CorrelationError::InvalidDeadline)?;
        self.pending.insert(self.sequence, deadline);
        Ok(Request {
            connection: self.session.connection,
            generation: self.session.generation,
            sequence: self.sequence,
        })
    }

    pub fn receive(&mut self, reply: Request, now: Instant) -> Result<(), CorrelationError> {
        if reply.connection != self.session.connection
            || reply.generation != self.session.generation
        {
            return Err(CorrelationError::StaleSession);
        }
        let deadline = self
            .pending
            .remove(&reply.sequence)
            .ok_or(CorrelationError::UnknownRequest)?;
        if now >= deadline {
            return Err(CorrelationError::Expired);
        }
        Ok(())
    }
}
