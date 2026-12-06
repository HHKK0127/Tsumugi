// SPDX-License-Identifier: MIT OR Apache-2.0
//! Minimal ULID generator (no extra dependency).
//!
//! 26 Crockford-base32 characters: a 48-bit millisecond timestamp followed by
//! 80 bits of process-local randomness. The randomness is a splitmix64 mix of
//! the clock, a per-process seed, and a counter, which is enough to keep batch
//! ids distinct without pulling in `rand`.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = x;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// A fresh ULID.
pub fn new_ulid() -> String {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = u64::from(std::process::id());
    let seed = splitmix64(ms ^ pid.rotate_left(17) ^ counter.rotate_left(41));
    let hi = splitmix64(seed);
    let lo = splitmix64(seed ^ counter.wrapping_mul(0x9E37_79B9_7F4A_7C15));

    let mut bytes = [0u8; 16];
    bytes[..6].copy_from_slice(&ms.to_be_bytes()[2..]);
    bytes[6..14].copy_from_slice(&hi.to_be_bytes());
    bytes[14..].copy_from_slice(&lo.to_be_bytes()[6..]);
    encode(&bytes)
}

fn encode(bytes: &[u8; 16]) -> String {
    let mut out = [0u8; 26];
    for (i, slot) in out.iter_mut().enumerate() {
        let mut value = 0u8;
        for bit in 0..5 {
            let src = i * 5 + bit;
            let one = if src < 128 {
                (bytes[src / 8] >> (7 - src % 8)) & 1
            } else {
                0
            };
            value = (value << 1) | one;
        }
        *slot = ALPHABET[value as usize];
    }
    String::from_utf8(out.to_vec()).expect("base32 is ascii")
}
