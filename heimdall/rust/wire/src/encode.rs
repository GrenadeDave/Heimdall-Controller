use crate::{Grid, HEADER_SIZE, MAX_GRID_BYTES, MAX_PAYLOAD, Message, Transfer};

#[derive(Debug, PartialEq, Eq)]
pub enum EncodeError {
    OversizedPayload,
    OversizedGridBytes,
    InvalidBlockCount,
}

pub fn encode(message: &Message<'_>) -> Result<Vec<u8>, EncodeError> {
    let mut writer = Writer(Vec::with_capacity(256));
    writer.0.extend_from_slice(b"HRMN\x01\0\0\0\0\0\0\0");
    let message_type = match message {
        Message::Hello {
            node_id,
            protocol_version,
        } => {
            writer.0.push(*node_id);
            writer.0.extend_from_slice(&protocol_version.to_le_bytes());
            1
        }
        Message::Transfer { header, body } => {
            writer
                .0
                .extend_from_slice(&header.transfer_id.to_le_bytes());
            writer
                .0
                .extend_from_slice(&[header.from_node, header.to_node]);
            match body {
                Transfer::Prepare(grid) => {
                    writer.grid(grid)?;
                    10
                }
                Transfer::Accept { granted_epoch } => {
                    writer.0.extend_from_slice(&granted_epoch.to_le_bytes());
                    11
                }
                Transfer::Reject { reason } => {
                    writer.text(reason.as_deref())?;
                    12
                }
                Transfer::Commit { checksum, epoch } => {
                    writer.0.extend_from_slice(&checksum.to_le_bytes());
                    writer.0.extend_from_slice(&epoch.to_le_bytes());
                    13
                }
                Transfer::Ack { ok, reason } => {
                    writer.0.push(u8::from(*ok));
                    writer.text(reason.as_deref())?;
                    14
                }
                Transfer::Abort { reason } => {
                    writer.text(reason.as_deref())?;
                    15
                }
            }
        }
    };
    let length = writer.0.len() - HEADER_SIZE;
    if length > MAX_PAYLOAD {
        return Err(EncodeError::OversizedPayload);
    }
    writer.0[5] = message_type;
    writer.0[8..HEADER_SIZE].copy_from_slice(&(length as u32).to_le_bytes());
    Ok(writer.0)
}

struct Writer(Vec<u8>);

impl Writer {
    fn text(&mut self, text: Option<&str>) -> Result<(), EncodeError> {
        self.bytes(text.map(str::as_bytes))
    }

    fn bytes(&mut self, bytes: Option<&[u8]>) -> Result<(), EncodeError> {
        let current = self.0.len() - HEADER_SIZE;
        let size = bytes.map_or(0, <[u8]>::len);
        if size > MAX_PAYLOAD.saturating_sub(current + size_of::<i32>()) {
            return Err(EncodeError::OversizedPayload);
        }
        let length = bytes.map_or(-1, |data| data.len() as i32);
        self.0.extend_from_slice(&length.to_le_bytes());
        if let Some(data) = bytes {
            self.0.extend_from_slice(data);
        }
        Ok(())
    }

    fn grid(&mut self, grid: &Grid<'_>) -> Result<(), EncodeError> {
        if !(0..=5_000_000).contains(&grid.block_count) {
            return Err(EncodeError::InvalidBlockCount);
        }
        let bytes = grid.payload.as_ref().and_then(|payload| payload.bytes);
        if bytes.is_some_and(|data| data.len() > MAX_GRID_BYTES) {
            return Err(EncodeError::OversizedGridBytes);
        }
        self.0.extend_from_slice(&grid.entity_id.to_le_bytes());
        self.text(grid.name.as_deref())?;
        self.0.extend_from_slice(&grid.mass.to_le_bytes());
        self.0.extend_from_slice(&grid.epoch.to_le_bytes());
        self.0.extend_from_slice(&grid.revision.to_le_bytes());
        self.0.extend_from_slice(&grid.owner_steam_id.to_le_bytes());
        for coordinate in [grid.x, grid.y, grid.z] {
            self.0.extend_from_slice(&coordinate.to_le_bytes());
        }
        self.0.extend_from_slice(&grid.block_count.to_le_bytes());
        let codec = grid
            .payload
            .as_ref()
            .and_then(|payload| payload.codec.as_deref());
        self.text(codec)?;
        self.bytes(bytes)
    }
}
