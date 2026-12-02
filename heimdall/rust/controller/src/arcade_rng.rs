//! L8 A2: the arcade's random numbers (heimdall/docs/ARCADE-DESIGN.md §4.1).
//!
//! - The generator is ChaCha20 (RFC 8439 block function), written here and
//!   checked against the RFC's own test vector.
//! - Each round's seed is `HMAC-SHA256(epoch_secret, round_id)`. The epoch
//!   secret is 32 random bytes per cluster day, kept in `arcade.db`.
//! - Before play, a round shows `commit = SHA-256(seed)`. After settlement its
//!   receipt reveals the seed, so anyone can re-derive the shuffle. The day's
//!   secret is revealed once the day is over.
//! - Nothing here takes a seed or an outcome from a client or a node.

use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

/// A ChaCha20 keystream used as a random number generator (nonce 0).
/// `Clone` (a game state is copied to look ahead), never `Debug` (no key in logs).
#[derive(Clone)]
pub struct ChaCha {
    key: [u32; 8],
    counter: u32,
    block: [u32; 16],
    used: usize,
}

const CONSTANTS: [u32; 4] = [0x6170_7865, 0x3320_646e, 0x7962_2d32, 0x6b20_6574];

fn quarter(state: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
    state[a] = state[a].wrapping_add(state[b]);
    state[d] = (state[d] ^ state[a]).rotate_left(16);
    state[c] = state[c].wrapping_add(state[d]);
    state[b] = (state[b] ^ state[c]).rotate_left(12);
    state[a] = state[a].wrapping_add(state[b]);
    state[d] = (state[d] ^ state[a]).rotate_left(8);
    state[c] = state[c].wrapping_add(state[d]);
    state[b] = (state[b] ^ state[c]).rotate_left(7);
}

/// The RFC 8439 §2.3 block function.
pub fn chacha20_block(key: &[u32; 8], counter: u32, nonce: &[u32; 3]) -> [u32; 16] {
    let mut input = [0u32; 16];
    input[..4].copy_from_slice(&CONSTANTS);
    input[4..12].copy_from_slice(key);
    input[12] = counter;
    input[13..16].copy_from_slice(nonce);
    let mut state = input;
    for _ in 0..10 {
        quarter(&mut state, 0, 4, 8, 12);
        quarter(&mut state, 1, 5, 9, 13);
        quarter(&mut state, 2, 6, 10, 14);
        quarter(&mut state, 3, 7, 11, 15);
        quarter(&mut state, 0, 5, 10, 15);
        quarter(&mut state, 1, 6, 11, 12);
        quarter(&mut state, 2, 7, 8, 13);
        quarter(&mut state, 3, 4, 9, 14);
    }
    for (word, original) in state.iter_mut().zip(input) {
        *word = word.wrapping_add(original);
    }
    state
}

impl ChaCha {
    pub fn from_seed(seed: &[u8; 32]) -> Self {
        let mut key = [0u32; 8];
        for (word, bytes) in key.iter_mut().zip(seed.as_chunks::<4>().0) {
            *word = u32::from_le_bytes(*bytes);
        }
        ChaCha {
            key,
            counter: 0,
            block: [0; 16],
            used: 16,
        }
    }

    pub fn next_u32(&mut self) -> u32 {
        if self.used == 16 {
            self.block = chacha20_block(&self.key, self.counter, &[0, 0, 0]);
            self.counter = self.counter.wrapping_add(1);
            self.used = 0;
        }
        let value = self.block[self.used];
        self.used += 1;
        value
    }

    /// A uniform number in `0..bound` (rejection sampling, no modulo bias).
    pub fn below(&mut self, bound: u32) -> u32 {
        assert!(bound > 0);
        let zone = u32::MAX - (u32::MAX % bound);
        loop {
            let value = self.next_u32();
            if value < zone {
                return value % bound;
            }
        }
    }

    /// Fisher–Yates, last index first.
    pub fn shuffle<T>(&mut self, items: &mut [T]) {
        for i in (1..items.len()).rev() {
            let j = self.below(u32::try_from(i + 1).unwrap_or(u32::MAX)) as usize;
            items.swap(i, j);
        }
    }
}

/// `HMAC-SHA256(epoch_secret, round_id)`.
pub fn round_seed(epoch_secret: &[u8], round_id: &str) -> [u8; 32] {
    let mut mac = Hmac::<Sha256>::new_from_slice(epoch_secret).expect("HMAC takes any key length");
    mac.update(round_id.as_bytes());
    mac.finalize().into_bytes().into()
}

/// The commitment shown before play: `SHA-256(seed)`, hex.
pub fn commit(seed: &[u8; 32]) -> String {
    hex(&Sha256::digest(seed))
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub fn unhex32(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0u8; 32];
    for (index, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[index * 2..index * 2 + 2], 16).ok()?;
    }
    Some(out)
}

/// 32 bytes from the operating system's generator.
pub fn fresh_secret() -> std::io::Result<[u8; 32]> {
    let mut secret = [0u8; 32];
    getrandom::fill(&mut secret).map_err(|error| std::io::Error::other(error.to_string()))?;
    Ok(secret)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_block_function_matches_rfc_8439_section_2_3_2() {
        // Key 00..1f, block counter 1, nonce 00:00:00:09:00:00:00:4a:00:00:00:00.
        let mut key = [0u32; 8];
        for (index, word) in key.iter_mut().enumerate() {
            let base = (index * 4) as u8;
            *word = u32::from_le_bytes([base, base + 1, base + 2, base + 3]);
        }
        let nonce = [0x0900_0000, 0x4a00_0000, 0];
        let block = chacha20_block(&key, 1, &nonce);
        let expected: [u32; 16] = [
            0xe4e7_f110,
            0x1559_3bd1,
            0x1fdd_0f50,
            0xc471_20a3,
            0xc7f4_d1c7,
            0x0368_c033,
            0x9aaa_2204,
            0x4e6c_d4c3,
            0x4664_82d2,
            0x09aa_9f07,
            0x05d7_c214,
            0xa202_8bd9,
            0xd19c_12b5,
            0xb94e_16de,
            0xe883_d0cb,
            0x4e3c_50a2,
        ];
        assert_eq!(block, expected);
    }

    #[test]
    fn seeds_are_keyed_committed_and_reproducible() {
        let secret = [7u8; 32];
        let seed = round_seed(&secret, "round-1");
        assert_eq!(seed, round_seed(&secret, "round-1"));
        assert_ne!(seed, round_seed(&secret, "round-2"));
        assert_ne!(seed, round_seed(&[8u8; 32], "round-1"));
        assert_eq!(commit(&seed).len(), 64);
        assert_eq!(unhex32(&hex(&seed)), Some(seed));
        let mut a = ChaCha::from_seed(&seed);
        let mut b = ChaCha::from_seed(&seed);
        let first: Vec<u32> = (0..40).map(|_| a.next_u32()).collect();
        let second: Vec<u32> = (0..40).map(|_| b.next_u32()).collect();
        assert_eq!(first, second);
    }

    #[test]
    fn below_is_uniform_enough_and_shuffle_is_a_permutation() {
        let mut rng = ChaCha::from_seed(&[1u8; 32]);
        let mut counts = [0u32; 6];
        for _ in 0..60_000 {
            counts[rng.below(6) as usize] += 1;
        }
        for count in counts {
            assert!((9_400..10_600).contains(&count), "{counts:?}");
        }
        let mut deck: Vec<u32> = (0..52).collect();
        rng.shuffle(&mut deck);
        let mut sorted = deck.clone();
        sorted.sort_unstable();
        assert_eq!(sorted, (0..52).collect::<Vec<_>>());
        assert_ne!(deck, (0..52).collect::<Vec<_>>());
    }
}
