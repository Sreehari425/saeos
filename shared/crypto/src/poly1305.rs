//! Poly1305. Every message requires a fresh one-time key.
use crate::{Secret, wipe};
const MASK: u64 = (1 << 26) - 1;
fn limbs(bytes: &[u8; 17]) -> [u64; 5] {
    let mut words = [0; 5];
    for bit in 0..130 {
        words[bit / 26] |= u64::from(bytes[bit / 8] >> (bit % 8) & 1) << (bit % 26);
    }
    words
}
pub(crate) struct Poly1305 {
    r: [u64; 5],
    acc: [u64; 5],
    pad: Secret<16>,
    buffer: [u8; 16],
    used: usize,
}
impl Poly1305 {
    pub(crate) fn new(key: &[u8; 32]) -> Self {
        let mut clamp = Secret::new([0; 17]);
        clamp.0[..16].copy_from_slice(&key[..16]);
        for i in [3, 7, 11, 15] {
            clamp.0[i] &= 15;
        }
        for i in [4, 8, 12] {
            clamp.0[i] &= 252;
        }
        Self {
            r: limbs(&clamp.0),
            acc: [0; 5],
            pad: Secret::new(key[16..].try_into().unwrap()),
            buffer: [0; 16],
            used: 0,
        }
    }
    fn block(&mut self, bytes: &[u8]) {
        let mut buffer = Secret::new([0; 17]);
        buffer.0[..bytes.len()].copy_from_slice(bytes);
        buffer.0[bytes.len()] = 1;
        for (word, value) in self.acc.iter_mut().zip(limbs(&buffer.0)) {
            *word += value;
        }
        let mut product = [0u64; 5];
        for i in 0..5 {
            for j in 0..5 {
                let value = self.acc[i] * self.r[j];
                if i + j < 5 {
                    product[i + j] += value;
                } else {
                    product[i + j - 5] += 5 * value;
                }
            }
        }
        for _ in 0..4 {
            for i in 0..4 {
                product[i + 1] += product[i] >> 26;
                product[i] &= MASK;
            }
            product[0] += 5 * (product[4] >> 26);
            product[4] &= MASK;
        }
        self.acc = product;
        wipe(&mut product);
    }
    pub(crate) fn update(&mut self, mut bytes: &[u8]) {
        if self.used != 0 {
            let n = (16 - self.used).min(bytes.len());
            self.buffer[self.used..self.used + n].copy_from_slice(&bytes[..n]);
            self.used += n;
            bytes = &bytes[n..];
            if self.used < 16 {
                return;
            }
            let block = Secret::new(self.buffer);
            self.block(&block.0);
            self.used = 0;
        }
        let (blocks, tail) = bytes.as_chunks::<16>();
        for block in blocks {
            self.block(block);
        }
        self.buffer[..tail.len()].copy_from_slice(tail);
        self.used = tail.len();
    }
    pub(crate) fn pad16(&mut self) {
        if self.used != 0 {
            self.buffer[self.used..].fill(0);
            let block = Secret::new(self.buffer);
            self.block(&block.0);
            self.used = 0;
        }
    }
    pub(crate) fn finish(mut self) -> [u8; 16] {
        if self.used != 0 {
            let block = Secret::new(self.buffer);
            self.block(&block.0[..self.used]);
        }
        let mut difference = [0; 5];
        let mut borrow = 0;
        for (i, (&a, d)) in self.acc.iter().zip(&mut difference).enumerate() {
            let modulus = if i == 0 { MASK - 4 } else { MASK };
            let word = a.wrapping_sub(modulus + borrow);
            *d = word & MASK;
            borrow = word >> 63;
        }
        let keep = core::hint::black_box(0u64.wrapping_sub(borrow));
        for (word, diff) in self.acc.iter_mut().zip(&difference) {
            *word = (*word & keep) | (*diff & !keep);
        }
        let mut output = Secret::new([0u8; 16]);
        for bit in 0..128 {
            output.0[bit / 8] |= ((self.acc[bit / 26] >> (bit % 26) & 1) as u8) << (bit % 8);
        }
        let sum = u128::from_le_bytes(output.0).wrapping_add(u128::from_le_bytes(self.pad.0));
        wipe(&mut difference);
        sum.to_le_bytes()
    }
}
impl Drop for Poly1305 {
    fn drop(&mut self) {
        wipe(&mut self.r);
        wipe(&mut self.acc);
        wipe(&mut self.buffer);
    }
}
pub fn authenticate(key: &[u8; 32], message: &[u8]) -> [u8; 16] {
    let mut mac = Poly1305::new(key);
    mac.update(message);
    mac.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn split_updates_match_rfc7539_mac() {
        let key = [
            0x85, 0xd6, 0xbe, 0x78, 0x57, 0x55, 0x6d, 0x33, 0x7f, 0x44, 0x52, 0xfe, 0x42, 0xd5,
            0x06, 0xa8, 0x01, 0x03, 0x80, 0x8a, 0xfb, 0x0d, 0xb2, 0xfd, 0x4a, 0xbf, 0xf6, 0xaf,
            0x41, 0x49, 0xf5, 0x1b,
        ];
        let message = b"Cryptographic Forum Research Group";
        for split in 0..=message.len() {
            let mut mac = Poly1305::new(&key);
            mac.update(&message[..split]);
            mac.update(&[]);
            mac.update(&message[split..]);
            assert_eq!(
                mac.finish(),
                [
                    0xa8, 0x06, 0x1d, 0xc1, 0x30, 0x51, 0x36, 0xc6, 0xc2, 0x2b, 0x8b, 0xaf, 0x0c,
                    0x01, 0x27, 0xa9
                ]
            );
        }
    }
}
