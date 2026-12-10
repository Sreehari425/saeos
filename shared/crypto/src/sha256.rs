//! Streaming SHA-256 as specified in FIPS 180-4, sections 5 and 6.2.

use super::wipe;

pub(super) const BLOCK_SIZE: usize = 64;

const INITIAL: [u32; 8] = [
    0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
];

const ROUND: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

pub struct Sha256 {
    state: [u32; 8],
    block: [u8; BLOCK_SIZE],
    used: usize,
    bytes: u64,
}

impl Sha256 {
    pub fn new() -> Self {
        Self {
            state: INITIAL,
            block: [0; BLOCK_SIZE],
            used: 0,
            bytes: 0,
        }
    }

    /// Panics if the SHA-256 bit-length field would overflow. Use
    /// `try_update` when hashing an unbounded external stream.
    pub fn update(&mut self, input: &[u8]) {
        self.try_update(input).expect("SHA-256 message too long");
    }

    /// Reject an oversized message before changing the hash state.
    pub fn try_update(&mut self, mut input: &[u8]) -> Result<(), MessageTooLong> {
        let bytes = self
            .bytes
            .checked_add(input.len() as u64)
            .ok_or(MessageTooLong)?;
        if bytes > u64::MAX / 8 {
            return Err(MessageTooLong);
        }
        self.bytes = bytes;
        if self.used != 0 {
            let count = (BLOCK_SIZE - self.used).min(input.len());
            self.block[self.used..self.used + count].copy_from_slice(&input[..count]);
            self.used += count;
            if self.used < BLOCK_SIZE {
                return Ok(());
            }
            compress(&mut self.state, &self.block);
            input = &input[count..];
        }
        let (blocks, remaining) = input.as_chunks::<BLOCK_SIZE>();
        for block in blocks {
            compress(&mut self.state, block);
        }
        self.block[..remaining.len()].copy_from_slice(remaining);
        self.used = remaining.len();
        Ok(())
    }

    pub fn finish(mut self) -> [u8; 32] {
        self.block[self.used] = 0x80;
        self.block[self.used + 1..].fill(0);
        if self.used >= BLOCK_SIZE - 8 {
            compress(&mut self.state, &self.block);
            self.block.fill(0);
        }
        self.block[BLOCK_SIZE - 8..].copy_from_slice(&(8 * self.bytes).to_be_bytes());
        compress(&mut self.state, &self.block);

        let mut digest = [0; 32];
        for (chunk, word) in digest.as_chunks_mut::<4>().0.iter_mut().zip(&self.state) {
            *chunk = word.to_be_bytes();
        }
        digest
    }
}

impl Drop for Sha256 {
    fn drop(&mut self) {
        wipe(&mut self.state);
        wipe(&mut self.block);
    }
}

fn compress(state: &mut [u32; 8], block: &[u8; BLOCK_SIZE]) {
    let mut words = [0u32; 64];
    for (word, chunk) in words.iter_mut().zip(block.as_chunks::<4>().0) {
        *word = u32::from_be_bytes(*chunk);
    }
    for i in 16..words.len() {
        let x = words[i - 15];
        let y = words[i - 2];
        let sigma0 = x.rotate_right(7) ^ x.rotate_right(18) ^ (x >> 3);
        let sigma1 = y.rotate_right(17) ^ y.rotate_right(19) ^ (y >> 10);
        words[i] = words[i - 16]
            .wrapping_add(sigma0)
            .wrapping_add(words[i - 7])
            .wrapping_add(sigma1);
    }

    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
    for (&constant, &word) in ROUND.iter().zip(&words) {
        let sum1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let choice = (e & f) ^ (!e & g);
        let first = h
            .wrapping_add(sum1)
            .wrapping_add(choice)
            .wrapping_add(constant)
            .wrapping_add(word);
        let sum0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let majority = (a & b) ^ (a & c) ^ (b & c);
        let second = sum0.wrapping_add(majority);

        h = g;
        g = f;
        f = e;
        e = d.wrapping_add(first);
        d = c;
        c = b;
        b = a;
        a = first.wrapping_add(second);
    }
    for (stored, word) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
        *stored = stored.wrapping_add(word);
    }
    wipe(&mut words);
}

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct MessageTooLong;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn length_limit_rejects_without_mutation() {
        let mut hash = Sha256::new();
        hash.update(b"buffered secret");
        hash.bytes = u64::MAX / 8;
        let (state, block, used) = (hash.state, hash.block, hash.used);
        assert_eq!(hash.try_update(&[0]), Err(MessageTooLong));
        assert_eq!(hash.bytes, u64::MAX / 8);
        assert_eq!(hash.state, state);
        assert_eq!(hash.block, block);
        assert_eq!(hash.used, used);
        assert_eq!(hash.try_update(&[]), Ok(()));
    }
}
