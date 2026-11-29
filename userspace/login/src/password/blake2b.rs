//! Unkeyed BLAKE2b with variable digest length, as specified in RFC 7693.

use super::secret::{SecretArray, wipe};

const BLOCK_BYTES: usize = 128;

const IV: [u64; 8] = [
    0x6a09_e667_f3bc_c908,
    0xbb67_ae85_84ca_a73b,
    0x3c6e_f372_fe94_f82b,
    0xa54f_f53a_5f1d_36f1,
    0x510e_527f_ade6_82d1,
    0x9b05_688c_2b3e_6c1f,
    0x1f83_d9ab_fb41_bd6b,
    0x5be0_cd19_137e_2179,
];

const SCHEDULES: [[usize; 16]; 10] = [
    [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
    [14, 10, 4, 8, 9, 15, 13, 6, 1, 12, 0, 2, 11, 7, 5, 3],
    [11, 8, 12, 0, 5, 2, 15, 13, 10, 14, 3, 6, 7, 1, 9, 4],
    [7, 9, 3, 1, 13, 12, 11, 14, 2, 6, 5, 10, 4, 0, 15, 8],
    [9, 0, 5, 7, 2, 4, 10, 15, 14, 1, 11, 12, 6, 8, 3, 13],
    [2, 12, 6, 10, 0, 11, 8, 3, 4, 13, 7, 5, 15, 14, 1, 9],
    [12, 5, 1, 15, 14, 13, 4, 10, 0, 7, 6, 3, 9, 2, 8, 11],
    [13, 11, 7, 14, 12, 1, 3, 9, 5, 0, 15, 4, 8, 6, 2, 10],
    [6, 15, 14, 9, 11, 3, 0, 8, 12, 2, 13, 7, 1, 4, 10, 5],
    [10, 2, 8, 4, 7, 6, 1, 5, 15, 11, 9, 14, 3, 12, 13, 0],
];

pub(super) struct Blake2b {
    chain: [u64; 8],
    block: [u8; BLOCK_BYTES],
    buffered: usize,
    compressed: u128,
    digest_len: usize,
}

impl Blake2b {
    pub(super) fn new(digest_len: usize) -> Self {
        debug_assert!((1..=64).contains(&digest_len));
        let mut chain = IV;
        // Parameter block for an unkeyed, sequential hash.
        chain[0] ^= 0x0101_0000 | digest_len as u64;
        Self {
            chain,
            block: [0; BLOCK_BYTES],
            buffered: 0,
            compressed: 0,
            digest_len,
        }
    }

    pub(super) fn update(&mut self, mut input: &[u8]) {
        while !input.is_empty() {
            // A full block can still be the final block. Hold it until more
            // input arrives, so its last-block flag is set correctly.
            if self.buffered == BLOCK_BYTES {
                self.compress(false);
                self.buffered = 0;
            }
            let take = input.len().min(BLOCK_BYTES - self.buffered);
            self.block[self.buffered..self.buffered + take].copy_from_slice(&input[..take]);
            self.buffered += take;
            input = &input[take..];
        }
    }

    pub(super) fn finish(&mut self, output: &mut [u8]) {
        debug_assert_eq!(output.len(), self.digest_len);
        self.block[self.buffered..].fill(0);
        self.compress(true);
        let mut bytes = SecretArray([0; 8]);
        for (chunk, &word) in output.chunks_mut(8).zip(&self.chain) {
            bytes.0 = word.to_le_bytes();
            chunk.copy_from_slice(&bytes.0[..chunk.len()]);
        }
    }

    fn compress(&mut self, last: bool) {
        self.compressed += self.buffered as u128;
        let mut message = SecretArray([0; 16]);
        for (word, bytes) in message.0.iter_mut().zip(self.block.as_chunks::<8>().0) {
            *word = u64::from_le_bytes(*bytes);
        }

        let mut state = SecretArray([0; 16]);
        state.0[..8].copy_from_slice(&self.chain);
        state.0[8..].copy_from_slice(&IV);
        state.0[12] ^= self.compressed as u64;
        state.0[13] ^= (self.compressed >> 64) as u64;
        if last {
            state.0[14] = !state.0[14];
        }

        for schedule in SCHEDULES.iter().cycle().take(12) {
            let message = |i| message.0[schedule[i]];
            let state = &mut state.0;
            mix(state, [0, 4, 8, 12], message(0), message(1));
            mix(state, [1, 5, 9, 13], message(2), message(3));
            mix(state, [2, 6, 10, 14], message(4), message(5));
            mix(state, [3, 7, 11, 15], message(6), message(7));
            mix(state, [0, 5, 10, 15], message(8), message(9));
            mix(state, [1, 6, 11, 12], message(10), message(11));
            mix(state, [2, 7, 8, 13], message(12), message(13));
            mix(state, [3, 4, 9, 14], message(14), message(15));
        }

        let (low, high) = state.0.split_at(8);
        for ((word, low), high) in self.chain.iter_mut().zip(low).zip(high) {
            *word ^= low ^ high;
        }
    }
}

impl Drop for Blake2b {
    fn drop(&mut self) {
        wipe(&mut self.block);
        wipe(&mut self.chain);
    }
}

#[inline]
fn mix(state: &mut [u64; 16], [a, b, c, d]: [usize; 4], x: u64, y: u64) {
    state[a] = state[a].wrapping_add(state[b]).wrapping_add(x);
    state[d] = (state[d] ^ state[a]).rotate_right(32);
    state[c] = state[c].wrapping_add(state[d]);
    state[b] = (state[b] ^ state[c]).rotate_right(24);
    state[a] = state[a].wrapping_add(state[b]).wrapping_add(y);
    state[d] = (state[d] ^ state[a]).rotate_right(16);
    state[c] = state[c].wrapping_add(state[d]);
    state[b] = (state[b] ^ state[c]).rotate_right(63);
}
