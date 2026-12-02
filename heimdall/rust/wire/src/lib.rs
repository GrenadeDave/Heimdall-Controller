//! Compatibility codec for the legacy C# v1 protocol.
//! A decoded frame carries data only. It grants no authority to act on it.

use std::borrow::Cow;

mod encode;
pub mod handshake;

pub use encode::{EncodeError, encode};

pub const HEADER_SIZE: usize = 12;
pub const MAX_PAYLOAD: usize = 8 * 1024 * 1024;
pub const MAX_GRID_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub enum DecodeError {
    HeaderTruncated,
    BadMagic,
    UnsupportedVersion,
    UnsupportedFlags,
    OversizedPayload,
    FrameLengthMismatch,
    UnknownType,
    TruncatedPayload,
    TrailingBytes,
    InvalidBlockCount,
    OversizedGridBytes,
}

#[derive(Debug, PartialEq)]
pub enum Message<'a> {
    Hello {
        node_id: u8,
        protocol_version: i32,
    },
    Transfer {
        header: TransferHeader,
        body: Transfer<'a>,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub struct TransferHeader {
    pub transfer_id: i64,
    pub from_node: u8,
    pub to_node: u8,
}

#[derive(Debug, PartialEq)]
pub enum Transfer<'a> {
    Prepare(Grid<'a>),
    Accept {
        granted_epoch: i32,
    },
    Reject {
        reason: Option<Cow<'a, str>>,
    },
    Commit {
        checksum: i64,
        epoch: i32,
    },
    Ack {
        ok: bool,
        reason: Option<Cow<'a, str>>,
    },
    Abort {
        reason: Option<Cow<'a, str>>,
    },
}

#[derive(Debug, PartialEq)]
pub struct Grid<'a> {
    pub entity_id: i64,
    pub name: Option<Cow<'a, str>>,
    pub mass: i64,
    pub epoch: i32,
    pub revision: i64,
    pub owner_steam_id: u64,
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub block_count: i32,
    pub payload: Option<GridPayload<'a>>,
}

#[derive(Debug, PartialEq)]
pub struct GridPayload<'a> {
    pub codec: Option<Cow<'a, str>>,
    pub bytes: Option<&'a [u8]>,
}

pub fn decode(frame: &[u8]) -> Result<Message<'_>, DecodeError> {
    let (header, payload) = frame
        .split_at_checked(HEADER_SIZE)
        .ok_or(DecodeError::HeaderTruncated)?;
    if &header[..4] != b"HRMN" {
        return Err(DecodeError::BadMagic);
    }
    if header[4] != 1 {
        return Err(DecodeError::UnsupportedVersion);
    }
    if header[6..8] != [0, 0] {
        return Err(DecodeError::UnsupportedFlags);
    }
    let declared = u32::from_le_bytes(header[8..12].try_into().unwrap()) as usize;
    if declared > MAX_PAYLOAD {
        return Err(DecodeError::OversizedPayload);
    }
    if declared != payload.len() {
        return Err(DecodeError::FrameLengthMismatch);
    }

    let mut reader = Reader(payload);
    let message = match header[5] {
        1 => Message::Hello {
            node_id: reader.u8()?,
            protocol_version: reader.i32()?,
        },
        kind @ 10..=15 => {
            let header = TransferHeader {
                transfer_id: reader.i64()?,
                from_node: reader.u8()?,
                to_node: reader.u8()?,
            };
            let body = match kind {
                10 => Transfer::Prepare(reader.grid()?),
                11 => Transfer::Accept {
                    granted_epoch: reader.i32()?,
                },
                12 => Transfer::Reject {
                    reason: reader.text()?,
                },
                13 => Transfer::Commit {
                    checksum: reader.i64()?,
                    epoch: reader.i32()?,
                },
                14 => Transfer::Ack {
                    ok: reader.u8()? == 1,
                    reason: reader.text()?,
                },
                15 => Transfer::Abort {
                    reason: reader.text()?,
                },
                _ => unreachable!(),
            };
            Message::Transfer { header, body }
        }
        _ => return Err(DecodeError::UnknownType),
    };
    if !reader.0.is_empty() {
        return Err(DecodeError::TrailingBytes);
    }
    Ok(message)
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, count: usize) -> Result<&'a [u8], DecodeError> {
        let (data, rest) = self
            .0
            .split_at_checked(count)
            .ok_or(DecodeError::TruncatedPayload)?;
        self.0 = rest;
        Ok(data)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], DecodeError> {
        Ok(self.take(N)?.try_into().unwrap())
    }

    fn u8(&mut self) -> Result<u8, DecodeError> {
        Ok(self.array::<1>()?[0])
    }

    fn i32(&mut self) -> Result<i32, DecodeError> {
        Ok(i32::from_le_bytes(self.array()?))
    }

    fn i64(&mut self) -> Result<i64, DecodeError> {
        Ok(i64::from_le_bytes(self.array()?))
    }

    fn text(&mut self) -> Result<Option<Cow<'a, str>>, DecodeError> {
        let length = self.i32()?;
        if length < 0 {
            return Ok(None);
        }
        Ok(Some(String::from_utf8_lossy(self.take(length as usize)?)))
    }

    fn grid_bytes(&mut self) -> Result<Option<&'a [u8]>, DecodeError> {
        let length = self.i32()?;
        if length < 0 {
            return Ok(None);
        }
        if length as usize > MAX_GRID_BYTES {
            return Err(DecodeError::OversizedGridBytes);
        }
        Ok(Some(self.take(length as usize)?))
    }

    fn grid(&mut self) -> Result<Grid<'a>, DecodeError> {
        let entity_id = self.i64()?;
        let name = self.text()?;
        let mass = self.i64()?;
        let epoch = self.i32()?;
        let revision = self.i64()?;
        let owner_steam_id = u64::from_le_bytes(self.array()?);
        let x = f64::from_le_bytes(self.array()?);
        let y = f64::from_le_bytes(self.array()?);
        let z = f64::from_le_bytes(self.array()?);
        let block_count = self.i32()?;
        if !(0..=5_000_000).contains(&block_count) {
            return Err(DecodeError::InvalidBlockCount);
        }
        let codec = self.text()?;
        let bytes = self.grid_bytes()?;
        let payload = (codec.is_some() || bytes.is_some()).then_some(GridPayload { codec, bytes });
        Ok(Grid {
            entity_id,
            name,
            mass,
            epoch,
            revision,
            owner_steam_id,
            x,
            y,
            z,
            block_count,
            payload,
        })
    }
}
