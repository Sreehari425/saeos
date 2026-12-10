//! SHA-512, FIPS 180-4 sections 5 and 6.4.

use super::wipe;

const INITIAL: [u64; 8] = [
    0x6a09e667f3bcc908,
    0xbb67ae8584caa73b,
    0x3c6ef372fe94f82b,
    0xa54ff53a5f1d36f1,
    0x510e527fade682d1,
    0x9b05688c2b3e6c1f,
    0x1f83d9abfb41bd6b,
    0x5be0cd19137e2179,
];
const ROUND: [u64; 80] = [
    0x428a2f98d728ae22,
    0x7137449123ef65cd,
    0xb5c0fbcfec4d3b2f,
    0xe9b5dba58189dbbc,
    0x3956c25bf348b538,
    0x59f111f1b605d019,
    0x923f82a4af194f9b,
    0xab1c5ed5da6d8118,
    0xd807aa98a3030242,
    0x12835b0145706fbe,
    0x243185be4ee4b28c,
    0x550c7dc3d5ffb4e2,
    0x72be5d74f27b896f,
    0x80deb1fe3b1696b1,
    0x9bdc06a725c71235,
    0xc19bf174cf692694,
    0xe49b69c19ef14ad2,
    0xefbe4786384f25e3,
    0x0fc19dc68b8cd5b5,
    0x240ca1cc77ac9c65,
    0x2de92c6f592b0275,
    0x4a7484aa6ea6e483,
    0x5cb0a9dcbd41fbd4,
    0x76f988da831153b5,
    0x983e5152ee66dfab,
    0xa831c66d2db43210,
    0xb00327c898fb213f,
    0xbf597fc7beef0ee4,
    0xc6e00bf33da88fc2,
    0xd5a79147930aa725,
    0x06ca6351e003826f,
    0x142929670a0e6e70,
    0x27b70a8546d22ffc,
    0x2e1b21385c26c926,
    0x4d2c6dfc5ac42aed,
    0x53380d139d95b3df,
    0x650a73548baf63de,
    0x766a0abb3c77b2a8,
    0x81c2c92e47edaee6,
    0x92722c851482353b,
    0xa2bfe8a14cf10364,
    0xa81a664bbc423001,
    0xc24b8b70d0f89791,
    0xc76c51a30654be30,
    0xd192e819d6ef5218,
    0xd69906245565a910,
    0xf40e35855771202a,
    0x106aa07032bbd1b8,
    0x19a4c116b8d2d0c8,
    0x1e376c085141ab53,
    0x2748774cdf8eeb99,
    0x34b0bcb5e19b48a8,
    0x391c0cb3c5c95a63,
    0x4ed8aa4ae3418acb,
    0x5b9cca4f7763e373,
    0x682e6ff3d6b2b8a3,
    0x748f82ee5defb2fc,
    0x78a5636f43172f60,
    0x84c87814a1f0ab72,
    0x8cc702081a6439ec,
    0x90befffa23631e28,
    0xa4506cebde82bde9,
    0xbef9a3f7b2c67915,
    0xc67178f2e372532b,
    0xca273eceea26619c,
    0xd186b8c721c0c207,
    0xeada7dd6cde0eb1e,
    0xf57d4f7fee6ed178,
    0x06f067aa72176fba,
    0x0a637dc5a2c898a6,
    0x113f9804bef90dae,
    0x1b710b35131c471b,
    0x28db77f523047d84,
    0x32caab7b40c72493,
    0x3c9ebe0a15c9bebc,
    0x431d67c49c100d4c,
    0x4cc5d4becb3e42b6,
    0x597f299cfc657e2a,
    0x5fcb6fab3ad6faec,
    0x6c44198c4a475817,
];

/// Streaming SHA-512. Owned state is wiped on drop.
pub struct Sha512 {
    state: [u64; 8],
    buffer: [u8; 128],
    used: usize,
    length: u128,
}
impl Default for Sha512 {
    fn default() -> Self {
        Self::new()
    }
}
impl Sha512 {
    pub fn new() -> Self {
        Self {
            state: INITIAL,
            buffer: [0; 128],
            used: 0,
            length: 0,
        }
    }
    pub fn try_update(&mut self, mut part: &[u8]) -> Result<(), crate::sha256::MessageTooLong> {
        let length = self
            .length
            .checked_add(part.len() as u128)
            .ok_or(crate::sha256::MessageTooLong)?;
        if length > u128::MAX / 8 {
            return Err(crate::sha256::MessageTooLong);
        }
        self.length = length;
        while !part.is_empty() {
            let count = (128 - self.used).min(part.len());
            self.buffer[self.used..self.used + count].copy_from_slice(&part[..count]);
            self.used += count;
            part = &part[count..];
            if self.used == 128 {
                compress(&mut self.state, &self.buffer);
                self.used = 0;
            }
        }
        Ok(())
    }
    pub fn update(&mut self, part: &[u8]) {
        self.try_update(part).expect("SHA-512 message too long");
    }
    pub fn finish(mut self) -> [u8; 64] {
        self.buffer[self.used] = 0x80;
        self.buffer[self.used + 1..].fill(0);
        if self.used >= 112 {
            compress(&mut self.state, &self.buffer);
            self.buffer.fill(0);
        }
        self.buffer[112..].copy_from_slice(&(self.length * 8).to_be_bytes());
        compress(&mut self.state, &self.buffer);
        let mut result = [0; 64];
        for (output, word) in result.as_chunks_mut::<8>().0.iter_mut().zip(self.state) {
            *output = word.to_be_bytes();
        }
        result
    }
}
impl Drop for Sha512 {
    fn drop(&mut self) {
        wipe(&mut self.state);
        wipe(&mut self.buffer);
    }
}
pub fn hash(parts: &[&[u8]]) -> [u8; 64] {
    let mut hash = Sha512::new();
    for part in parts {
        hash.update(part);
    }
    hash.finish()
}

fn compress(state: &mut [u64; 8], block: &[u8; 128]) {
    let mut words = [0u64; 80];
    for (word, chunk) in words.iter_mut().zip(block.as_chunks::<8>().0) {
        *word = u64::from_be_bytes(*chunk);
    }
    for i in 16..80 {
        let x = words[i - 15];
        let y = words[i - 2];
        let s0 = x.rotate_right(1) ^ x.rotate_right(8) ^ (x >> 7);
        let s1 = y.rotate_right(19) ^ y.rotate_right(61) ^ (y >> 6);
        words[i] = words[i - 16]
            .wrapping_add(s0)
            .wrapping_add(words[i - 7])
            .wrapping_add(s1);
    }
    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
    for (&k, &w) in ROUND.iter().zip(&words) {
        let e_sum = e.rotate_right(14) ^ e.rotate_right(18) ^ e.rotate_right(41);
        let a_sum = a.rotate_right(28) ^ a.rotate_right(34) ^ a.rotate_right(39);
        let t1 = h
            .wrapping_add(e_sum)
            .wrapping_add((e & f) ^ (!e & g))
            .wrapping_add(k)
            .wrapping_add(w);
        let t2 = a_sum.wrapping_add((a & b) ^ (a & c) ^ (b & c));
        h = g;
        g = f;
        f = e;
        e = d.wrapping_add(t1);
        d = c;
        c = b;
        b = a;
        a = t1.wrapping_add(t2);
    }
    for (word, addition) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
        *word = word.wrapping_add(addition);
    }
    wipe(&mut words);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn length_limit_rejects_without_mutation() {
        let mut hash = Sha512::new();
        hash.update(b"buffered secret");
        hash.length = u128::MAX / 8;
        let (state, buffer, used) = (hash.state, hash.buffer, hash.used);
        assert_eq!(hash.try_update(&[1]), Err(crate::sha256::MessageTooLong));
        assert_eq!((hash.state, hash.buffer, hash.used), (state, buffer, used));
        assert_eq!(hash.length, u128::MAX / 8);
        assert_eq!(hash.try_update(&[]), Ok(()));
    }
}
