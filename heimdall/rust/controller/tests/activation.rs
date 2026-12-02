use heimdall_authority::{
    AttemptId, AttemptKey, Authority, ClusterId, GridKey, Hold, LogicalGridId, NodeId, Owner,
    OwnerEpoch, Phase, Proposal, SessionId, StagedGrid, TransferId, WorldId,
};
use heimdall_controller::activation::{
    ActivationGrant, GRANT_SCHEMA, PAYLOAD_RETAINED, STATE_GRANTED, STATE_REFUSED,
};
use heimdall_controller::{AuthorityStore, Command};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::num::{NonZeroU64, NonZeroU128};
use std::path::{Path, PathBuf};
use std::process::{Child, Command as Process, Stdio};
use std::time::{Duration, SystemTime};

const PAYLOAD: &[u8] = b"opaque fixture payload";
const ATTEMPT_KEY: &str =
    "heimdall-attempt.v1:00000000000000000000000000000001:alpha:1:000000000000000000000000000003e8";

fn id(value: u128) -> NonZeroU128 {
    NonZeroU128::new(value).unwrap()
}

fn staged() -> StagedGrid {
    StagedGrid {
        payload_digest: Sha256::digest(PAYLOAD).into(),
        structural_digest: [4; 32],
    }
}

fn fixture() -> (Proposal, Owner) {
    let cluster = ClusterId(id(1));
    let session = |node, world, generation| heimdall_authority::Session {
        cluster,
        node: NodeId::new(node).unwrap(),
        world: WorldId(id(world)),
        id: SessionId(id(generation)),
    };
    let source = session("alpha", 6, 16);
    let owner = Owner {
        node: source.node.clone(),
        epoch: OwnerEpoch(3),
    };
    let proposal = Proposal {
        key: AttemptKey {
            transfer: TransferId {
                cluster,
                origin: source.node.clone(),
                sequence: NonZeroU64::new(1).unwrap(),
            },
            attempt: AttemptId(id(1000)),
        },
        grid: GridKey {
            cluster,
            logical_id: LogicalGridId(id(u128::MAX)),
        },
        source,
        source_local_entity: 41,
        destination: session("beta", 8, 18),
        expected_epoch: owner.epoch,
    };
    (proposal, owner)
}

fn started() -> (Proposal, Authority) {
    let (proposal, owner) = fixture();
    let started = Authority::new(proposal.grid, owner)
        .begin(&proposal)
        .unwrap()
        .source_fenced(&proposal, &proposal.source)
        .unwrap()
        .destination_staged(&proposal, &proposal.destination, staged())
        .unwrap()
        .grant_destination(&proposal)
        .unwrap()
        .start_activation(&proposal, &proposal.destination)
        .unwrap()
        .unwrap();
    (proposal, started)
}

fn granted(proposal: &Proposal, owner: Owner) -> Authority {
    Authority::new(proposal.grid, owner)
        .begin(proposal)
        .unwrap()
        .source_fenced(proposal, &proposal.source)
        .unwrap()
        .destination_staged(proposal, &proposal.destination, staged())
        .unwrap()
        .grant_destination(proposal)
        .unwrap()
}

#[test]
fn grant_is_derived_from_committed_state_and_refuses_other_states() {
    let (proposal, state) = started();
    let grant = ActivationGrant::derive(
        proposal.grid.cluster,
        proposal.grid.logical_id,
        6,
        Some(&state),
        PAYLOAD_RETAINED,
    );
    assert_eq!(grant.schema, GRANT_SCHEMA);
    assert_eq!(grant.state, STATE_GRANTED);
    assert_eq!(grant.reason, None);
    assert_eq!(grant.revision, "6");
    assert_eq!(grant.phase, Some(Phase::ActivationStarted));
    assert_eq!(grant.owner_node.as_deref(), Some("beta"));
    assert_eq!(grant.owner_epoch.as_deref(), Some("4"));
    assert_eq!(grant.attempt_key.as_deref(), Some(ATTEMPT_KEY));
    assert_eq!(grant.source_node.as_deref(), Some("alpha"));
    assert_eq!(
        grant.source_world.as_deref(),
        Some("00000000000000000000000000000006")
    );
    assert_eq!(
        grant.source_session.as_deref(),
        Some("00000000000000000000000000000010")
    );
    assert_eq!(grant.source_local_entity.as_deref(), Some("41"));
    assert_eq!(grant.destination_node.as_deref(), Some("beta"));
    assert_eq!(
        grant.destination_session.as_deref(),
        Some("00000000000000000000000000000012")
    );
    assert_eq!(
        grant.payload_sha256.as_deref(),
        Some("d96b6b5731059547b108436c132fb1004f6a6433a2e98d8cbf67504d67bcf8f5")
    );
    assert_eq!(
        grant.structural_sha256.as_deref(),
        Some("0404040404040404040404040404040404040404040404040404040404040404")
    );
    assert_eq!(grant.payload_state, PAYLOAD_RETAINED);

    // A grant is not issued before StartActivation commits.
    let (proposal, owner) = fixture();
    let early = granted(&proposal, owner.clone());
    let refused = ActivationGrant::derive(
        proposal.grid.cluster,
        proposal.grid.logical_id,
        5,
        Some(&early),
        PAYLOAD_RETAINED,
    );
    assert_eq!(refused.state, STATE_REFUSED);
    assert_eq!(refused.reason, Some("wrong-phase"));
    assert_eq!(refused.phase, Some(Phase::DestinationGranted));
    assert_eq!(refused.attempt_key.as_deref(), Some(ATTEMPT_KEY));

    // A hold blocks dispatch even at ActivationStarted.
    let (proposal, state) = started();
    let held = state
        .hold_activation(&proposal, &proposal.destination, Hold::SaveUncertain)
        .unwrap();
    let held_grant = ActivationGrant::derive(
        proposal.grid.cluster,
        proposal.grid.logical_id,
        6,
        Some(&held),
        PAYLOAD_RETAINED,
    );
    assert_eq!(held_grant.state, STATE_REFUSED);
    assert_eq!(held_grant.reason, Some("held"));

    // Released or unreadable payload bytes cannot back a grant.
    let (proposal, state) = started();
    for (payload_state, reason) in [
        ("missing", "payload-missing"),
        ("corrupt", "payload-corrupt"),
    ] {
        let refused = ActivationGrant::derive(
            proposal.grid.cluster,
            proposal.grid.logical_id,
            6,
            Some(&state),
            payload_state,
        );
        assert_eq!(refused.state, STATE_REFUSED);
        assert_eq!(refused.reason, Some(reason));
    }

    // An unknown grid is refused, never synthesized.
    let unknown =
        ActivationGrant::derive(ClusterId(id(1)), LogicalGridId(id(7)), 0, None, "unknown");
    assert_eq!(unknown.state, STATE_REFUSED);
    assert_eq!(unknown.reason, Some("unknown-grid"));
    assert_eq!(unknown.phase, None);
    assert_eq!(unknown.attempt_key, None);
}

#[test]
fn grant_matches_the_cross_language_fixture() {
    let (proposal, state) = started();
    let grant = ActivationGrant::derive(
        proposal.grid.cluster,
        proposal.grid.logical_id,
        6,
        Some(&state),
        PAYLOAD_RETAINED,
    );
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../verification/fixtures/activation-grant.fixture.json");
    let fixture: Value = serde_json::from_str(
        &std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("could not read {}: {error}", path.display())),
    )
    .unwrap();
    assert_eq!(serde_json::to_value(&grant).unwrap(), fixture["grant"]);
    let scope = &fixture["scope"];
    assert_eq!(scope["attemptKey"].as_str(), grant.attempt_key.as_deref());
    assert_eq!(
        scope["logicalGridId"].as_str(),
        Some("ffffffffffffffffffffffffffffffff")
    );
    assert_eq!(
        scope["destinationNode"].as_str(),
        grant.destination_node.as_deref()
    );
    assert_eq!(
        scope["payloadSha256"].as_str(),
        grant.payload_sha256.as_deref()
    );
    assert_eq!(
        scope["structuralSha256"].as_str(),
        grant.structural_sha256.as_deref()
    );
    assert_eq!(fixture["schema"], "heimdall.activation-grant.fixture.v1");
}

struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const OPERATOR_TOKEN: &str = "test-operator-token-0123456789abcdef";

fn request(address: SocketAddr, method: &str, path: &str) -> (u16, String) {
    request_as(address, method, path, Some(OPERATOR_TOKEN))
}

/// A busy Controller answers 503 (queue full) or 504 (store deadline). The
/// plugins' contract is to resend the same bytes, which replays: request IDs
/// make writes idempotent, a lost enroll reply re-issues, and reads have no
/// effect. Tests do the same, so a loaded machine slows them, never fails them.
fn request_as(address: SocketAddr, method: &str, path: &str, token: Option<&str>) -> (u16, String) {
    let mut reply = request_as_once(address, method, path, token);
    for backoff in [500, 1000, 2000, 4000] {
        if reply.0 != 503 && reply.0 != 504 {
            break;
        }
        std::thread::sleep(Duration::from_millis(backoff));
        reply = request_as_once(address, method, path, token);
    }
    reply
}

fn request_as_once(
    address: SocketAddr,
    method: &str,
    path: &str,
    token: Option<&str>,
) -> (u16, String) {
    let authorization = token
        .map(|token| format!("Authorization: Bearer {token}\r\n"))
        .unwrap_or_default();
    // Longer than the Controller's 15 s read deadline.
    let deadline = Duration::from_secs(40);
    let mut socket = TcpStream::connect_timeout(&address, deadline).unwrap();
    socket.set_read_timeout(Some(deadline)).unwrap();
    socket.set_write_timeout(Some(deadline)).unwrap();
    write!(
        socket,
        "{method} {path} HTTP/1.1\r\nHost: {address}\r\n{authorization}Connection: close\r\nContent-Length: 0\r\n\r\n"
    )
    .unwrap();
    let mut response = String::new();
    socket.read_to_string(&mut response).unwrap();
    let (header, body) = response.split_once("\r\n\r\n").unwrap();
    let status = header
        .split_ascii_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    (status, body.into())
}

#[test]
fn activation_route_projects_the_committed_store_and_holds_the_payload() {
    let stamp = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "heimdall-activation-{}-{stamp}",
        std::process::id()
    ));
    std::fs::create_dir(&path).unwrap();
    let scratch = Scratch(path);
    let database = scratch.0.join("authority.db");
    let (proposal, owner) = fixture();
    let grid = proposal.grid;
    {
        let mut store = AuthorityStore::open(&database, grid.cluster).unwrap();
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
                .apply(grid, index as i64, id(index as u128 + 1), command)
                .unwrap();
        }
        assert_eq!(
            store.load_payload(&proposal).unwrap().as_deref(),
            Some(PAYLOAD)
        );
    }

    let token_path = scratch.0.join("operator.token");
    std::fs::write(&token_path, OPERATOR_TOKEN).unwrap();
    let executable = env!("CARGO_BIN_EXE_heimdall-controller");
    let cluster_hex = format!("{:032x}", grid.cluster.0);
    let mut child = Running(
        Process::new(executable)
            .args(["serve", "127.0.0.1:0"])
            .arg(&database)
            .arg(&cluster_hex)
            .arg("--operator-token-file")
            .arg(&token_path)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut line = String::new();
    BufReader::new(child.0.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let address: SocketAddr = line
        .trim()
        .strip_prefix("listening=")
        .unwrap()
        .parse()
        .unwrap();

    let route = format!("/v1/authority/{:032x}/activation", grid.logical_id.0);
    let (status, response) = request(address, "GET", &route);
    let grant: Value = serde_json::from_str(&response).unwrap();
    assert_eq!(status, 200);
    assert_eq!(grant["schema"], GRANT_SCHEMA);
    assert_eq!(grant["state"], STATE_GRANTED);
    assert_eq!(grant["reason"], Value::Null);
    assert_eq!(grant["revision"], "6");
    assert_eq!(grant["phase"], "ActivationStarted");
    assert_eq!(grant["ownerNode"], "beta");
    assert_eq!(grant["ownerEpoch"], "4");
    assert_eq!(grant["attemptKey"], ATTEMPT_KEY);
    assert_eq!(grant["payloadState"], PAYLOAD_RETAINED);
    assert_eq!(request(address, "POST", &route).0, 405);
    assert_eq!(request_as(address, "GET", &route, None).0, 401);
    assert_eq!(
        request(
            address,
            "GET",
            "/v1/authority/00000000000000000000000000000099/activation"
        )
        .0,
        404
    );
    assert_eq!(
        request(address, "GET", "/v1/authority/invalid/activation").0,
        400
    );
}
