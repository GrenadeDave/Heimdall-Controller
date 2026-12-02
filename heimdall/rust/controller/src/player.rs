//! L1 slice F2 (foundation): a player's character is a transfer subject like
//! a grid group. Its logical ID is derived from the Steam ID, so every server
//! names the same player the same way:
//! `LogicalGridId = first 128 bits of SHA-256("heimdall-player\n" + steam)`,
//! with the Steam ID in decimal.

use heimdall_authority::LogicalGridId;
use sha2::{Digest, Sha256};
use std::num::NonZeroU128;

/// What an authority row moves (schema v8 `authority.kind`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SubjectKind {
    Grid,
    Player,
    ShipWithPlayers,
}

impl SubjectKind {
    pub fn as_str(self) -> &'static str {
        match self {
            SubjectKind::Grid => "grid",
            SubjectKind::Player => "player",
            SubjectKind::ShipWithPlayers => "ship-with-players",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "grid" => SubjectKind::Grid,
            "player" => SubjectKind::Player,
            "ship-with-players" => SubjectKind::ShipWithPlayers,
            _ => return None,
        })
    }
}

/// The player key of a Steam ID (nonzero). `None` only for the (2^-128)
/// all-zero digest, which the authority cannot name.
pub fn player_key(steam: u64) -> Option<LogicalGridId> {
    let digest = Sha256::digest(format!("heimdall-player\n{steam}").as_bytes());
    let mut first = [0u8; 16];
    first.copy_from_slice(&digest[..16]);
    NonZeroU128::new(u128::from_be_bytes(first)).map(LogicalGridId)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn player_keys_match_the_documented_derivation() {
        // Computed independently: sha256("heimdall-player\n<steam>")[..16].
        assert_eq!(
            format!("{:032x}", player_key(76561198000000101).unwrap().0),
            "3ec40534d5d5a25a98f130637969bbe1"
        );
        assert_eq!(
            format!("{:032x}", player_key(1).unwrap().0),
            "ad7d6fc86e1483918f152dea52f6323f"
        );
        assert_ne!(player_key(2), player_key(1));
    }

    #[test]
    fn kinds_round_trip() {
        for kind in [
            SubjectKind::Grid,
            SubjectKind::Player,
            SubjectKind::ShipWithPlayers,
        ] {
            assert_eq!(SubjectKind::parse(kind.as_str()), Some(kind));
        }
        assert_eq!(SubjectKind::parse("Player"), None);
    }
}
