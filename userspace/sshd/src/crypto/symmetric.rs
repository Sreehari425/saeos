//! OpenSSH ChaCha20-Poly1305 packet protection. The encrypted length uses
//! a separate key, and the authenticator covers both ciphertext regions.
use super::{Secret, equal, wipe};

pub const TAG_SIZE: usize = 16;

fn quarter(state: &mut [u32; 16], [a, b, c, d]: [usize; 4]) {
    state[a] = state[a].wrapping_add(state[b]);
    state[d] = (state[d] ^ state[a]).rotate_left(16);
    state[c] = state[c].wrapping_add(state[d]);
    state[b] = (state[b] ^ state[c]).rotate_left(12);
    state[a] = state[a].wrapping_add(state[b]);
    state[d] = (state[d] ^ state[a]).rotate_left(8);
    state[c] = state[c].wrapping_add(state[d]);
    state[b] = (state[b] ^ state[c]).rotate_left(7);
}

pub(super) fn block(key: &[u8; 32], nonce: [u8; 8], counter: u64) -> [u8; 64] {
    let mut state = [0; 16];
    state[..4].copy_from_slice(&[0x61707865, 0x3320646e, 0x79622d32, 0x6b206574]);
    for (word, bytes) in state[4..12].iter_mut().zip(key.as_chunks::<4>().0) {
        *word = u32::from_le_bytes(*bytes);
    }
    state[12] = counter as u32;
    state[13] = (counter >> 32) as u32;
    state[14] = u32::from_le_bytes(nonce[..4].try_into().unwrap());
    state[15] = u32::from_le_bytes(nonce[4..].try_into().unwrap());
    let mut mixed = state;
    for _ in 0..10 {
        for indices in [
            [0, 4, 8, 12],
            [1, 5, 9, 13],
            [2, 6, 10, 14],
            [3, 7, 11, 15],
            [0, 5, 10, 15],
            [1, 6, 11, 12],
            [2, 7, 8, 13],
            [3, 4, 9, 14],
        ] {
            quarter(&mut mixed, indices);
        }
    }
    let mut bytes = [0; 64];
    for ((output, &word), &sum) in bytes
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(&state)
        .zip(&mixed)
    {
        *output = word.wrapping_add(sum).to_le_bytes();
    }
    wipe(&mut state);
    wipe(&mut mixed);
    bytes
}

pub(super) fn poly1305(key: &[u8; 32], message: &[u8]) -> [u8; TAG_SIZE] {
    const MASK: u64 = (1 << 26) - 1;

    fn limbs(bytes: &[u8; 17]) -> [u64; 5] {
        let mut words = [0; 5];
        for bit in 0..130 {
            words[bit / 26] |= u64::from(bytes[bit / 8] >> (bit % 8) & 1) << (bit % 26);
        }
        words
    }

    let mut clamp = Secret([0; 17]);
    clamp.0[..16].copy_from_slice(&key[..16]);
    for i in [3, 7, 11, 15] {
        clamp.0[i] &= 15;
    }
    for i in [4, 8, 12] {
        clamp.0[i] &= 252;
    }
    let mut r = limbs(&clamp.0);
    let mut acc = [0; 5];
    for chunk in message.chunks(16) {
        let mut buffer = [0; 17];
        buffer[..chunk.len()].copy_from_slice(chunk);
        buffer[chunk.len()] = 1;
        for (word, value) in acc.iter_mut().zip(limbs(&buffer)) {
            *word += value;
        }
        let mut product = [0; 5];
        for i in 0..5 {
            for j in 0..5 {
                let value = acc[i] * r[j];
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
        acc = product;
        wipe(&mut product);
    }
    let mut difference = [0; 5];
    let mut borrow = 0;
    for (i, (&a, d)) in acc.iter().zip(&mut difference).enumerate() {
        let modulus = if i == 0 { MASK - 4 } else { MASK };
        let word = a.wrapping_sub(modulus + borrow);
        *d = word & MASK;
        borrow = word >> 63;
    }
    let keep = core::hint::black_box(0u64.wrapping_sub(borrow));
    for (word, diff) in acc.iter_mut().zip(&difference) {
        *word = (*word & keep) | (*diff & !keep);
    }
    let mut output = [0; 16];
    for bit in 0..128 {
        output[bit / 8] |= ((acc[bit / 26] >> (bit % 26) & 1) as u8) << (bit % 8);
    }
    let sum = u128::from_le_bytes(output)
        .wrapping_add(u128::from_le_bytes(key[16..].try_into().unwrap()));
    wipe(&mut r);
    wipe(&mut acc);
    wipe(&mut difference);
    sum.to_le_bytes()
}

pub struct PacketKey(Secret<64>);

impl PacketKey {
    pub fn new(key: Secret<64>) -> Self {
        Self(key)
    }

    fn main_key(&self) -> &[u8; 32] {
        self.0.0[..32].try_into().unwrap()
    }

    pub fn length(&self, sequence: u32, mut bytes: [u8; 4]) -> [u8; 4] {
        let length_key = self.0.0[32..].try_into().unwrap();
        let pad = Secret(block(length_key, u64::from(sequence).to_be_bytes(), 0));
        for (byte, key) in bytes.iter_mut().zip(&pad.0[..4]) {
            *byte ^= key;
        }
        bytes
    }

    fn tag(&self, sequence: u32, ciphertext: &[u8]) -> [u8; TAG_SIZE] {
        let key = Secret(block(self.main_key(), u64::from(sequence).to_be_bytes(), 0));
        poly1305(key.0[..32].try_into().unwrap(), ciphertext)
    }

    fn crypt_body(&self, sequence: u32, body: &mut [u8]) {
        for (index, chunk) in body.chunks_mut(64).enumerate() {
            let pad = Secret(block(
                self.main_key(),
                u64::from(sequence).to_be_bytes(),
                1 + index as u64,
            ));
            for (byte, key) in chunk.iter_mut().zip(&pad.0) {
                *byte ^= key;
            }
        }
    }

    pub fn seal(&self, sequence: u32, packet: &mut [u8]) -> [u8; TAG_SIZE] {
        let length = self.length(sequence, packet[..4].try_into().unwrap());
        packet[..4].copy_from_slice(&length);
        self.crypt_body(sequence, &mut packet[4..]);
        self.tag(sequence, packet)
    }

    pub fn open(&self, sequence: u32, packet: &mut [u8], tag: &[u8]) -> bool {
        if !equal(&self.tag(sequence, packet), tag) {
            return false;
        }
        let length = self.length(sequence, packet[..4].try_into().unwrap());
        packet[..4].copy_from_slice(&length);
        self.crypt_body(sequence, &mut packet[4..]);
        true
    }
}
