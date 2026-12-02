//! Authentication and authorization for the Controller's write and sensitive
//! read routes. See `heimdall/BRIDGE-CHANNEL.md`.
//!
//! Two principals exist and never overlap:
//! - the **operator** (host supervisor / operator console), holding one
//!   credential loaded from a file;
//! - a **node session**, holding a credential the Controller issued at
//!   enrollment and bound to exactly one `{cluster, node, world, session}`.
//!
//! Every check here runs before the authority store is touched.

use crate::authority_store::{Command, NodeEnrollment};
use crate::bridge_wire::{COMMAND_SCHEMA, InvalidField, WireCommand};
use heimdall_authority::{
    CleanupReceipt, ClusterId, GridKey, Hold, NodeId, Owner, Proposal, SaveReceipt, Session,
    SessionId, StagedGrid, WorldId,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::num::NonZeroU128;
use std::sync::Mutex;

/// Largest staged payload accepted on the wire (matches the store's cap).
pub const MAX_PAYLOAD_BYTES: usize = 4 * 1024 * 1024;
/// Shortest operator credential accepted from a file.
pub const MIN_OPERATOR_TOKEN_LEN: usize = 32;
/// Upper bound on concurrently enrolled nodes.
pub const MAX_ENROLLED_NODES: usize = 256;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Principal {
    Operator,
    Node(Session),
}

/// A refused request. `status` is the HTTP status; `code` is the stable
/// machine-readable reason returned in the body.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Refusal {
    pub status: u16,
    pub code: &'static str,
}

impl Refusal {
    pub const UNAUTHENTICATED: Self = Self {
        status: 401,
        code: "unauthenticated",
    };
    pub const OPERATOR_REQUIRED: Self = Self {
        status: 403,
        code: "operator-required",
    };
    pub const NODE_REQUIRED: Self = Self {
        status: 403,
        code: "node-credential-required",
    };
    pub const WRONG_NODE: Self = Self {
        status: 403,
        code: "wrong-node",
    };
    pub const STALE_SESSION: Self = Self {
        status: 409,
        code: "stale-session",
    };
    pub const GRID_MISMATCH: Self = Self {
        status: 400,
        code: "grid-mismatch",
    };
    pub const RECEIPT_SCOPE: Self = Self {
        status: 403,
        code: "receipt-session-mismatch",
    };
    pub const HOST: Self = Self {
        status: 421,
        code: "host-not-allowed",
    };
    pub const ORIGIN: Self = Self {
        status: 403,
        code: "origin-not-allowed",
    };
    pub const FORBIDDEN: Self = Self {
        status: 403,
        code: "forbidden",
    };
}

type Digest32 = [u8; 32];

fn digest(token: &str) -> Digest32 {
    Sha256::digest(token.as_bytes()).into()
}

fn equal(left: &Digest32, right: &Digest32) -> bool {
    left.iter()
        .zip(right.iter())
        .fold(0u8, |acc, (a, b)| acc | (a ^ b))
        == 0
}

struct Binding {
    sequence: i64,
    session: Session,
    credential: Digest32,
    revoked: bool,
}

/// The credential cache and the Host/Origin allowlists. The durable record is
/// the store's `node_enrollments` table; this cache holds each node's newest
/// row and is updated only after that row commits.
pub struct Gate {
    cluster: ClusterId,
    operator: Option<Digest32>,
    nodes: Mutex<Vec<Binding>>,
    hosts: Vec<String>,
    origins: Vec<String>,
}

/// A freshly generated node credential, not yet bound. The plain token is
/// returned to the operator once; only `sha256` is ever stored.
pub struct IssuedCredential {
    pub session: Session,
    pub token: String,
    pub sha256: [u8; 32],
}

impl Gate {
    /// `operator_token` is `None` when no operator credential was configured:
    /// then every operator route and every protected read is refused.
    /// `current` are the newest durable enrollments, loaded at startup.
    pub fn new(
        cluster: ClusterId,
        operator_token: Option<&str>,
        hosts: Vec<String>,
        origins: Vec<String>,
        current: Vec<NodeEnrollment>,
    ) -> Self {
        let gate = Self {
            cluster,
            operator: operator_token.map(digest),
            nodes: Mutex::new(Vec::new()),
            hosts: hosts.into_iter().map(|h| h.to_ascii_lowercase()).collect(),
            origins,
        };
        for enrollment in current {
            let _ = gate.bind(&enrollment);
        }
        gate
    }

    /// The Host header must name this listener. DNS rebinding sends the
    /// attacker's host name, so it is refused before auth even runs.
    pub fn check_host(&self, host: Option<&str>) -> Result<(), Refusal> {
        let host = host.ok_or(Refusal::HOST)?.to_ascii_lowercase();
        if self.hosts.contains(&host) {
            Ok(())
        } else {
            Err(Refusal::HOST)
        }
    }

    /// No Origin is allowed (native clients send none). A present Origin must
    /// be on the explicit allowlist. This is in addition to authentication.
    pub fn check_origin(&self, origin: Option<&str>) -> Result<(), Refusal> {
        match origin {
            None => Ok(()),
            Some(origin) if self.origins.iter().any(|allowed| allowed == origin) => Ok(()),
            Some(_) => Err(Refusal::ORIGIN),
        }
    }

    /// Resolve `Authorization: Bearer <token>` to a principal.
    pub fn authenticate(&self, authorization: Option<&str>) -> Result<Principal, Refusal> {
        let token = authorization
            .and_then(|value| value.strip_prefix("Bearer "))
            .map(str::trim)
            .filter(|token| !token.is_empty())
            .ok_or(Refusal::UNAUTHENTICATED)?;
        let presented = digest(token);
        if self
            .operator
            .as_ref()
            .is_some_and(|operator| equal(operator, &presented))
        {
            return Ok(Principal::Operator);
        }
        let nodes = self.nodes.lock().map_err(|_| Refusal::UNAUTHENTICATED)?;
        // Compare against every entry so timing does not reveal the position.
        let mut found = None;
        for binding in nodes.iter() {
            if equal(&binding.credential, &presented) && !binding.revoked {
                found = Some(binding.session.clone());
            }
        }
        found.map(Principal::Node).ok_or(Refusal::UNAUTHENTICATED)
    }

    /// Generate a credential for a new boot session. Nothing authenticates
    /// with it until the enrollment row commits and [`Gate::bind`] runs.
    pub fn issue(
        &self,
        node: NodeId,
        world: WorldId,
        session: SessionId,
    ) -> Result<IssuedCredential, EnrollError> {
        let mut secret = [0u8; 32];
        fill_random(&mut secret).map_err(|_| EnrollError::Random)?;
        let token: String = secret.iter().map(|byte| format!("{byte:02x}")).collect();
        Ok(IssuedCredential {
            session: Session {
                cluster: self.cluster,
                node,
                world,
                id: session,
            },
            sha256: digest(&token),
            token,
        })
    }

    /// Make a committed enrollment the node's current binding. The previous
    /// binding stops authenticating. An older row (a reordered bind) never
    /// replaces a newer one.
    pub fn bind(&self, enrollment: &NodeEnrollment) -> Result<(), EnrollError> {
        if enrollment.session.cluster != self.cluster {
            return Err(EnrollError::WrongCluster);
        }
        let mut nodes = self.nodes.lock().map_err(|_| EnrollError::Poisoned)?;
        if let Some(existing) = nodes
            .iter_mut()
            .find(|binding| binding.session.node == enrollment.session.node)
        {
            if existing.sequence < enrollment.sequence {
                existing.sequence = enrollment.sequence;
                existing.session = enrollment.session.clone();
                existing.credential = enrollment.credential_sha256;
                existing.revoked = false;
            }
            return Ok(());
        }
        if nodes.len() >= MAX_ENROLLED_NODES {
            return Err(EnrollError::Full);
        }
        nodes.push(Binding {
            sequence: enrollment.sequence,
            session: enrollment.session.clone(),
            credential: enrollment.credential_sha256,
            revoked: false,
        });
        Ok(())
    }

    /// Whether `session` is the node's bound session (its credential was
    /// handed out). An enroll retry for an unbound session may re-issue.
    pub fn has_bound(&self, node: &NodeId, session: SessionId) -> bool {
        self.nodes.lock().is_ok_and(|nodes| {
            nodes
                .iter()
                .any(|binding| binding.session.node == *node && binding.session.id == session)
        })
    }

    /// Bind a re-issued credential. Unlike `bind`, an equal sequence for the
    /// same session replaces the cached credential, so the re-issued one wins
    /// over a late `bind` of the credential it replaced (which `bind` ignores).
    pub fn rebind(&self, enrollment: &NodeEnrollment) -> Result<(), EnrollError> {
        if enrollment.session.cluster != self.cluster {
            return Err(EnrollError::WrongCluster);
        }
        {
            let mut nodes = self.nodes.lock().map_err(|_| EnrollError::Poisoned)?;
            if let Some(existing) = nodes
                .iter_mut()
                .find(|binding| binding.session.node == enrollment.session.node)
            {
                if existing.sequence <= enrollment.sequence && !existing.revoked {
                    existing.sequence = enrollment.sequence;
                    existing.session = enrollment.session.clone();
                    existing.credential = enrollment.credential_sha256;
                }
                return Ok(());
            }
        }
        self.bind(enrollment)
    }

    /// Stop `session` of `node` from authenticating (after its revocation row
    /// committed). The binding keeps its sequence, so a reordered older bind
    /// can never bring an earlier credential back. Returns whether it was the
    /// current binding.
    pub fn revoke(&self, node: &NodeId, session: SessionId) -> bool {
        let Ok(mut nodes) = self.nodes.lock() else {
            return false;
        };
        let Some(binding) = nodes
            .iter_mut()
            .find(|binding| binding.session.node == *node && binding.session.id == session)
        else {
            return false;
        };
        binding.credential = [0u8; 32];
        binding.revoked = true;
        true
    }

    /// The node's current session: its newest binding, if not revoked (F3:
    /// the auto-grant's "reservation is this live session" term, and the
    /// destination a boundary crossing names).
    pub fn current(&self, node: &NodeId) -> Option<Session> {
        let nodes = self.nodes.lock().ok()?;
        nodes
            .iter()
            .find(|binding| binding.session.node == *node && !binding.revoked)
            .map(|binding| binding.session.clone())
    }

    /// Whether `node` could be bound (checked before writing its row).
    pub fn has_room_for(&self, node: &NodeId) -> bool {
        self.nodes.lock().is_ok_and(|nodes| {
            nodes.len() < MAX_ENROLLED_NODES || nodes.iter().any(|b| b.session.node == *node)
        })
    }
}

#[derive(Debug, Eq, PartialEq)]
pub enum EnrollError {
    Random,
    Poisoned,
    Full,
    WrongCluster,
}

/// A decoded transfer command. The wire form is
/// [`crate::bridge_wire::WireCommand`]. Reporter sessions are never part of
/// the body: they come from the authenticated node credential.
#[derive(Debug)]
pub enum TransferCommand {
    Register {
        owner: Owner,
    },
    Propose {
        proposal: Proposal,
    },
    Fence {
        proposal: Proposal,
    },
    Stage {
        proposal: Proposal,
        staged: StagedGrid,
        payload_hex: String,
    },
    Offer {
        proposal: Proposal,
        staged: StagedGrid,
        payload_hex: String,
    },
    Grant {
        proposal: Proposal,
    },
    Activate {
        proposal: Proposal,
    },
    Hold {
        proposal: Proposal,
        reason: Hold,
    },
    Acknowledge {
        proposal: Proposal,
        receipt: SaveReceipt,
    },
    Retire {
        proposal: Proposal,
        receipt: CleanupReceipt,
    },
}

/// `heimdall.transfer-command.v1` request envelope.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct WriteRequest {
    pub schema: String,
    pub request_id: String,
    pub expected_revision: i64,
    pub command: WireCommand,
}

/// A request whose command decoded; not yet authorized.
#[derive(Debug)]
pub struct DecodedWrite {
    pub request_id: String,
    pub expected_revision: i64,
    pub command: TransferCommand,
}

impl WriteRequest {
    /// Check the schema and decode every hex and decimal field.
    pub fn decode(self) -> Result<DecodedWrite, InvalidField> {
        if self.schema != COMMAND_SCHEMA {
            return Err(InvalidField("schema"));
        }
        Ok(DecodedWrite {
            command: self.command.decode()?,
            request_id: self.request_id,
            expected_revision: self.expected_revision,
        })
    }
}

/// A request that passed authentication, authorization and decoding.
#[derive(Debug)]
pub struct AuthorizedWrite {
    pub grid: GridKey,
    pub expected_revision: i64,
    pub request: NonZeroU128,
    pub command: TransferCommand,
    payload: Vec<u8>,
    /// For `retire` sent by a later session of the source node: that
    /// session, taken from the credential. The store checks its history.
    successor: Option<Session>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Role {
    Operator,
    Source,
    Destination,
}

fn require_session(principal: &Principal, expected: &Session) -> Result<(), Refusal> {
    match principal {
        Principal::Operator => Err(Refusal::NODE_REQUIRED),
        Principal::Node(session) if session == expected => Ok(()),
        Principal::Node(session) if session.node == expected.node => Err(Refusal::STALE_SESSION),
        Principal::Node(_) => Err(Refusal::WRONG_NODE),
    }
}

impl TransferCommand {
    fn proposal(&self) -> Option<&Proposal> {
        match self {
            Self::Register { .. } => None,
            Self::Propose { proposal }
            | Self::Fence { proposal }
            | Self::Stage { proposal, .. }
            | Self::Offer { proposal, .. }
            | Self::Grant { proposal }
            | Self::Activate { proposal }
            | Self::Hold { proposal, .. }
            | Self::Acknowledge { proposal, .. }
            | Self::Retire { proposal, .. } => Some(proposal),
        }
    }

    fn role(&self) -> Role {
        match self {
            Self::Register { .. } | Self::Grant { .. } => Role::Operator,
            Self::Propose { .. }
            | Self::Fence { .. }
            | Self::Offer { .. }
            | Self::Retire { .. } => Role::Source,
            Self::Stage { .. }
            | Self::Activate { .. }
            | Self::Hold { .. }
            | Self::Acknowledge { .. } => Role::Destination,
        }
    }
}

/// Decide whether `principal` may issue `request` against `grid`. Pure: no
/// store access, so a refusal cannot change any row.
pub fn authorize(
    principal: &Principal,
    grid: GridKey,
    request: DecodedWrite,
) -> Result<AuthorizedWrite, Refusal> {
    const BAD_REQUEST_ID: Refusal = Refusal {
        status: 400,
        code: "invalid-request-id",
    };
    const PAYLOAD_TOO_LARGE: Refusal = Refusal {
        status: 413,
        code: "payload-too-large",
    };
    const PAYLOAD_ENCODING: Refusal = Refusal {
        status: 400,
        code: "payload-encoding",
    };
    if let Some(proposal) = request.command.proposal()
        && proposal.grid != grid
    {
        return Err(Refusal::GRID_MISMATCH);
    }
    let mut successor = None;
    match (request.command.role(), request.command.proposal()) {
        (Role::Operator, _) => {
            if *principal != Principal::Operator {
                return Err(Refusal::OPERATOR_REQUIRED);
            }
        }
        (Role::Source, Some(proposal)) => match (&request.command, principal) {
            // A rebooted source may retire as a successor session of the same
            // node; the store decides from its enrollment history.
            (TransferCommand::Retire { .. }, Principal::Node(session))
                if session.node == proposal.source.node && *session != proposal.source =>
            {
                successor = Some(session.clone());
            }
            _ => require_session(principal, &proposal.source)?,
        },
        (Role::Destination, Some(proposal)) => match (&request.command, principal) {
            // A restarted destination re-sends its save receipt from its new
            // session; the store decides from its enrollment history.
            (TransferCommand::Acknowledge { .. }, Principal::Node(session))
                if session.node == proposal.destination.node
                    && *session != proposal.destination =>
            {
                successor = Some(session.clone());
            }
            // L1-19: a destination that restarted after the grant activates
            // (or holds) from its new session; the store allows it only after
            // a destination-session-revoked hold of the attempt was retried.
            (
                TransferCommand::Activate { .. } | TransferCommand::Hold { .. },
                Principal::Node(session),
            ) if session.node == proposal.destination.node && *session != proposal.destination => {
                successor = Some(session.clone());
            }
            _ => require_session(principal, &proposal.destination)?,
        },
        (_, None) => return Err(Refusal::FORBIDDEN),
    }
    match &request.command {
        TransferCommand::Acknowledge { proposal, receipt }
            if receipt.replica.session != proposal.destination =>
        {
            return Err(Refusal::RECEIPT_SCOPE);
        }
        TransferCommand::Retire { proposal, receipt }
            if receipt.removed.session != proposal.source =>
        {
            return Err(Refusal::RECEIPT_SCOPE);
        }
        _ => {}
    }
    let request_id = parse_hex_id(&request.request_id).ok_or(BAD_REQUEST_ID)?;
    let payload = match &request.command {
        TransferCommand::Stage { payload_hex, .. } | TransferCommand::Offer { payload_hex, .. } => {
            if payload_hex.len() > MAX_PAYLOAD_BYTES * 2 {
                return Err(PAYLOAD_TOO_LARGE);
            }
            decode_hex(payload_hex).ok_or(PAYLOAD_ENCODING)?
        }
        _ => Vec::new(),
    };
    Ok(AuthorizedWrite {
        grid,
        expected_revision: request.expected_revision,
        request: request_id,
        command: request.command,
        payload,
        successor,
    })
}

impl AuthorizedWrite {
    /// L1-19: the later destination session behind an `activate` or `hold`,
    /// which the store must check against its re-grant record before applying.
    pub fn destination_successor(&self) -> Option<&Session> {
        match self.command {
            TransferCommand::Activate { .. } | TransferCommand::Hold { .. } => {
                self.successor.as_ref()
            }
            _ => None,
        }
    }

    /// The store command. Reporter sessions are the proposal's own sessions,
    /// which `authorize` proved equal to the caller's enrolled session.
    pub fn store_command(&self) -> Command<'_> {
        match &self.command {
            TransferCommand::Register { owner } => Command::Register(owner),
            TransferCommand::Propose { proposal } => Command::Begin(proposal),
            TransferCommand::Fence { proposal } => Command::Fence(proposal, &proposal.source),
            TransferCommand::Stage {
                proposal, staged, ..
            } => Command::Stage(proposal, &proposal.destination, *staged, &self.payload),
            TransferCommand::Offer {
                proposal, staged, ..
            } => Command::Offer(proposal, &proposal.source, *staged, &self.payload),
            TransferCommand::Grant { proposal } => Command::Grant(proposal),
            TransferCommand::Activate { proposal } => {
                Command::StartActivation(proposal, &proposal.destination)
            }
            TransferCommand::Hold { proposal, reason } => {
                Command::Hold(proposal, &proposal.destination, *reason)
            }
            TransferCommand::Acknowledge { proposal, receipt } => match &self.successor {
                Some(successor) => Command::AcceptBySuccessor(proposal, receipt, successor),
                None => Command::Accept(proposal, receipt),
            },
            TransferCommand::Retire { proposal, receipt } => match &self.successor {
                Some(successor) => Command::RetireBySuccessor(proposal, receipt, successor),
                None => Command::Retire(proposal, receipt),
            },
        }
    }
}

/// Who may read an authority row or its activation projection.
pub fn may_read_authority(
    principal: &Principal,
    owner: &NodeId,
    proposal: Option<&Proposal>,
) -> bool {
    match principal {
        Principal::Operator => true,
        // Node-level, not session-level: a source or destination that
        // restarted mid-transfer holds a new session and must still see the
        // phase (to remove, retire or acknowledge as a successor). The row is
        // read-only and carries no grant; the activation grant and the offer
        // stay bound to the exact destination session.
        Principal::Node(session) => {
            session.node == *owner
                || proposal.is_some_and(|proposal| {
                    proposal.source.node == session.node
                        || proposal.destination.node == session.node
                })
        }
    }
}

/// The activation grant is the destination's permission to spawn; only the
/// operator and the destination session itself may read it.
pub fn may_read_activation(principal: &Principal, proposal: Option<&Proposal>) -> bool {
    match principal {
        Principal::Operator => true,
        Principal::Node(session) => {
            proposal.is_some_and(|proposal| proposal.destination == *session)
        }
    }
}

pub fn parse_hex_id(value: &str) -> Option<NonZeroU128> {
    if value.len() != 32 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    NonZeroU128::new(u128::from_str_radix(value, 16).ok()?)
}

fn decode_hex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    let nibble = |byte: u8| match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    };
    text.as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|[high, low]| Some(nibble(*high)? << 4 | nibble(*low)?))
        .collect()
}

/// Fill `buffer` from the operating system's CSPRNG.
#[cfg(windows)]
pub fn fill_random(buffer: &mut [u8]) -> std::io::Result<()> {
    #[link(name = "bcrypt")]
    unsafe extern "system" {
        fn BCryptGenRandom(
            algorithm: *mut core::ffi::c_void,
            buffer: *mut u8,
            length: u32,
            flags: u32,
        ) -> i32;
    }
    const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;
    for chunk in buffer.chunks_mut(u32::MAX as usize) {
        // SAFETY: the pointer and length describe a live, writable slice, and
        // a null algorithm handle is valid with the system-preferred flag.
        let status = unsafe {
            BCryptGenRandom(
                std::ptr::null_mut(),
                chunk.as_mut_ptr(),
                chunk.len() as u32,
                BCRYPT_USE_SYSTEM_PREFERRED_RNG,
            )
        };
        if status != 0 {
            return Err(std::io::Error::other("BCryptGenRandom failed"));
        }
    }
    Ok(())
}

/// Fill `buffer` from the operating system's CSPRNG.
#[cfg(not(windows))]
pub fn fill_random(buffer: &mut [u8]) -> std::io::Result<()> {
    use std::io::Read;
    std::fs::File::open("/dev/urandom")?.read_exact(buffer)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(value: u128) -> NonZeroU128 {
        NonZeroU128::new(value).unwrap()
    }

    fn gate() -> Gate {
        Gate::new(
            ClusterId(id(1)),
            Some("operator-token-operator-token-0000"),
            vec!["127.0.0.1:9".into()],
            vec!["https://console.example".into()],
            Vec::new(),
        )
    }

    fn enroll(gate: &Gate, sequence: i64, generation: u128) -> (Session, String) {
        let issued = gate
            .issue(
                NodeId::new("alpha").unwrap(),
                WorldId(id(6)),
                SessionId(id(generation)),
            )
            .unwrap();
        gate.bind(&NodeEnrollment {
            sequence,
            session: issued.session.clone(),
            credential_sha256: issued.sha256,
            enrolled_at_unix_ms: 0,
        })
        .unwrap();
        (issued.session, issued.token)
    }

    #[test]
    fn hosts_and_origins_are_allowlisted() {
        let gate = gate();
        assert_eq!(gate.check_host(Some("127.0.0.1:9")), Ok(()));
        assert_eq!(gate.check_host(Some("evil.example:9")), Err(Refusal::HOST));
        assert_eq!(gate.check_host(None), Err(Refusal::HOST));
        assert_eq!(gate.check_origin(None), Ok(()));
        assert_eq!(gate.check_origin(Some("https://console.example")), Ok(()));
        assert_eq!(
            gate.check_origin(Some("http://evil.example")),
            Err(Refusal::ORIGIN)
        );
    }

    /// A re-issued credential at the same sequence wins over a late `bind` of
    /// the credential it replaced, in either order.
    #[test]
    fn a_reissued_credential_wins_over_the_one_it_replaced() {
        for late_bind_first in [false, true] {
            let gate = gate();
            let node = NodeId::new("alpha").unwrap();
            let session = SessionId(id(16));
            let lost = gate.issue(node.clone(), WorldId(id(6)), session).unwrap();
            let retry = gate.issue(node.clone(), WorldId(id(6)), session).unwrap();
            assert!(!gate.has_bound(&node, session));
            let enrollment = |issued: &IssuedCredential| NodeEnrollment {
                sequence: 1,
                session: issued.session.clone(),
                credential_sha256: issued.sha256,
                enrolled_at_unix_ms: 0,
            };
            if late_bind_first {
                gate.bind(&enrollment(&lost)).unwrap();
                gate.rebind(&enrollment(&retry)).unwrap();
            } else {
                gate.rebind(&enrollment(&retry)).unwrap();
                gate.bind(&enrollment(&lost)).unwrap();
            }
            assert!(gate.has_bound(&node, session));
            assert_eq!(
                gate.authenticate(Some(&format!("Bearer {}", retry.token))),
                Ok(Principal::Node(retry.session.clone()))
            );
            assert_eq!(
                gate.authenticate(Some(&format!("Bearer {}", lost.token))),
                Err(Refusal::UNAUTHENTICATED)
            );
        }
    }

    #[test]
    fn a_newer_binding_replaces_the_previous_credential_and_an_older_one_does_not() {
        let gate = gate();
        let (first, old) = enroll(&gate, 1, 16);
        assert_eq!(
            gate.authenticate(Some(&format!("Bearer {old}"))),
            Ok(Principal::Node(first))
        );
        let (second, new) = enroll(&gate, 2, 17);
        assert_ne!(old, new);
        assert_eq!(
            gate.authenticate(Some(&format!("Bearer {old}"))),
            Err(Refusal::UNAUTHENTICATED)
        );
        assert_eq!(
            gate.authenticate(Some(&format!("Bearer {new}"))),
            Ok(Principal::Node(second.clone()))
        );
        // A bind that arrives late for an older row is ignored.
        let (_, stale) = enroll(&gate, 1, 18);
        assert_eq!(
            gate.authenticate(Some(&format!("Bearer {stale}"))),
            Err(Refusal::UNAUTHENTICATED)
        );
        assert_eq!(
            gate.authenticate(Some(&format!("Bearer {new}"))),
            Ok(Principal::Node(second))
        );
        assert_eq!(
            gate.authenticate(Some("Bearer operator-token-operator-token-0000")),
            Ok(Principal::Operator)
        );
        assert_eq!(gate.authenticate(None), Err(Refusal::UNAUTHENTICATED));
        assert_eq!(
            gate.authenticate(Some("Basic abc")),
            Err(Refusal::UNAUTHENTICATED)
        );
    }

    #[test]
    fn hex_decoding_is_strict() {
        assert_eq!(decode_hex("00ff10"), Some(vec![0, 255, 16]));
        assert_eq!(decode_hex("0"), None);
        assert_eq!(decode_hex("zz"), None);
        assert_eq!(parse_hex_id("0".repeat(32).as_str()), None);
        assert!(parse_hex_id(&format!("{:032x}", 5)).is_some());
    }
}
