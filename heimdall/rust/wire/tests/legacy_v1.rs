use heimdall_wire::{DecodeError, EncodeError, MAX_GRID_BYTES, Message, Transfer, decode, encode};
use serde_json::{Value, json};

fn corpus() -> Value {
    serde_json::from_str(include_str!("../../fixtures/legacy-wire-v1.json")).unwrap()
}

fn frame(case: &Value) -> Vec<u8> {
    let hex = case["hex"].as_str().unwrap();
    assert_eq!(hex.len() % 2, 0);
    (0..hex.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).unwrap())
        .collect()
}

#[test]
fn matches_all_csharp_message_fields() {
    let corpus = corpus();
    let valid = corpus["valid"].as_array().unwrap();
    assert_eq!(valid.len(), 7);
    for case in valid {
        let frame = frame(case);
        let message = decode(&frame).unwrap();
        assert_eq!(encode(&message).unwrap(), frame, "{}", case["name"]);
        let (message_type, fields) = match message {
            Message::Hello {
                node_id,
                protocol_version,
            } => (
                "Hello",
                json!({"NodeId": node_id, "ProtocolVersion": protocol_version}),
            ),
            Message::Transfer { header, body } => {
                let (message_type, mut fields) = match body {
                    Transfer::Prepare(grid) => {
                        let payload = grid.payload.unwrap();
                        let bytes = payload.bytes.unwrap();
                        assert_eq!(bytes.as_ptr(), frame[frame.len() - bytes.len()..].as_ptr());
                        let hex = bytes
                            .iter()
                            .map(|byte| format!("{byte:02x}"))
                            .collect::<String>();
                        (
                            "TransferPrepare",
                            json!({"Grid": {
                                "EntityId": grid.entity_id.to_string(), "Name": grid.name.as_deref(),
                                "Mass": grid.mass.to_string(), "Epoch": grid.epoch, "Revision": grid.revision.to_string(),
                                "OwnerSteamId": grid.owner_steam_id.to_string(), "X": grid.x, "Y": grid.y, "Z": grid.z,
                                "BlockCount": grid.block_count, "Payload": {"Codec": payload.codec.as_deref(), "Bytes": hex}
                            }}),
                        )
                    }
                    Transfer::Accept { granted_epoch } => {
                        ("TransferAccept", json!({"GrantedEpoch": granted_epoch}))
                    }
                    Transfer::Reject { reason } => {
                        ("TransferReject", json!({"Reason": reason.as_deref()}))
                    }
                    Transfer::Commit { checksum, epoch } => (
                        "TransferCommit",
                        json!({"Checksum": checksum.to_string(), "Epoch": epoch}),
                    ),
                    Transfer::Ack { ok, reason } => (
                        "TransferAck",
                        json!({"Ok": ok, "Reason": reason.as_deref()}),
                    ),
                    Transfer::Abort { reason } => {
                        ("TransferAbort", json!({"Reason": reason.as_deref()}))
                    }
                };
                fields["TransferId"] = json!(header.transfer_id.to_string());
                fields["FromNode"] = json!(header.from_node);
                fields["ToNode"] = json!(header.to_node);
                (message_type, fields)
            }
        };
        assert_eq!(message_type, case["type"], "{}", case["name"]);
        assert_eq!(fields, case["fields"], "{}", case["name"]);
    }
}

#[test]
fn rejects_csharp_negative_fixtures() {
    let corpus = corpus();
    let rejected = corpus["rejected"].as_array().unwrap();
    assert_eq!(rejected.len(), 7);
    for case in rejected {
        let expected = match case["name"].as_str().unwrap() {
            "truncated" => DecodeError::FrameLengthMismatch,
            "magic" => DecodeError::BadMagic,
            "version" => DecodeError::UnsupportedVersion,
            "type" => DecodeError::UnknownType,
            "flags" => DecodeError::UnsupportedFlags,
            "oversize" => DecodeError::OversizedPayload,
            "trailing" => DecodeError::TrailingBytes,
            name => panic!("unverified fixture {name}"),
        };
        assert_eq!(decode(&frame(case)), Err(expected), "{}", case["name"]);
    }
}

#[test]
fn applies_grid_limits_before_encoding() {
    let corpus = corpus();
    let case = corpus["valid"]
        .as_array()
        .unwrap()
        .iter()
        .find(|case| case["name"] == "prepare")
        .unwrap();
    let frame = frame(case);
    let Message::Transfer {
        header,
        body: Transfer::Prepare(mut grid),
    } = decode(&frame).unwrap()
    else {
        panic!("C# prepare fixture decoded as another message type");
    };
    grid.block_count = 5_000_001;
    let mut message = Message::Transfer {
        header,
        body: Transfer::Prepare(grid),
    };
    assert_eq!(encode(&message), Err(EncodeError::InvalidBlockCount));

    let oversized = vec![0; MAX_GRID_BYTES + 1];
    if let Message::Transfer {
        body: Transfer::Prepare(grid),
        ..
    } = &mut message
    {
        grid.block_count = 1;
        grid.payload.as_mut().unwrap().bytes = Some(&oversized);
    }
    assert_eq!(encode(&message), Err(EncodeError::OversizedGridBytes));
}
