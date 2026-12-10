//! AES-128-GCM (SP 800-38D). Arithmetic S-box, fixed-iteration GHASH;
//! no secret-dependent lookup tables or source-level branches.
use super::{Error, Nonce, Tag};
use crate::{Secret, equal};
fn xtime(a: u8) -> u8 {
    (a << 1) ^ (0x1b & 0u8.wrapping_sub(a >> 7))
}
fn multiply(mut a: u8, mut b: u8) -> u8 {
    let mut product = 0;
    for _ in 0..8 {
        product ^= a & 0u8.wrapping_sub(b & 1);
        a = xtime(a);
        b >>= 1;
    }
    product
}
fn sbox(a: u8) -> u8 {
    let x2 = multiply(a, a);
    let x4 = multiply(x2, x2);
    let x8 = multiply(x4, x4);
    let x16 = multiply(x8, x8);
    let x32 = multiply(x16, x16);
    let x64 = multiply(x32, x32);
    let x128 = multiply(x64, x64);
    let inv = multiply(
        multiply(
            multiply(multiply(multiply(multiply(x2, x4), x8), x16), x32),
            x64,
        ),
        x128,
    );
    inv ^ inv.rotate_left(1) ^ inv.rotate_left(2) ^ inv.rotate_left(3) ^ inv.rotate_left(4) ^ 0x63
}
struct Aes128 {
    rounds: Secret<176>,
}
impl Aes128 {
    fn new(key: &[u8; 16]) -> Self {
        let mut rounds = Secret::new([0; 176]);
        rounds.0[..16].copy_from_slice(key);
        let mut rcon = 1;
        for round in 1..=10 {
            let prev = (round - 1) * 16;
            let start = round * 16;
            let mut temp = Secret::new([
                sbox(rounds.0[prev + 13]) ^ rcon,
                sbox(rounds.0[prev + 14]),
                sbox(rounds.0[prev + 15]),
                sbox(rounds.0[prev + 12]),
            ]);
            for word in 0..4 {
                for byte in 0..4 {
                    rounds.0[start + word * 4 + byte] =
                        rounds.0[prev + word * 4 + byte] ^ temp.0[byte];
                    temp.0[byte] = rounds.0[start + word * 4 + byte];
                }
            }
            rcon = xtime(rcon);
        }
        Self { rounds }
    }
    fn encrypt(&self, input: &[u8; 16]) -> [u8; 16] {
        let mut state = Secret::new(*input);
        for (s, k) in state.0.iter_mut().zip(&self.rounds.0[..16]) {
            *s ^= k;
        }
        for round in 1..=10 {
            let mut next = Secret::new([0; 16]);
            for col in 0..4 {
                for row in 0..4 {
                    next.0[4 * col + row] = sbox(state.0[4 * ((col + row) % 4) + row]);
                }
            }
            if round != 10 {
                for col in next.0.as_chunks_mut::<4>().0 {
                    let [a, b, c, d] = *col;
                    let t = a ^ b ^ c ^ d;
                    *col = [
                        a ^ t ^ xtime(a ^ b),
                        b ^ t ^ xtime(b ^ c),
                        c ^ t ^ xtime(c ^ d),
                        d ^ t ^ xtime(d ^ a),
                    ];
                }
            }
            for (s, k) in next
                .0
                .iter_mut()
                .zip(&self.rounds.0[round * 16..round * 16 + 16])
            {
                *s ^= k;
            }
            state.0 = next.0;
        }
        state.0
    }
}
fn gmul(x: u128, mut v: u128) -> u128 {
    let mut z = 0;
    for bit in 0..128 {
        z ^= v & 0u128.wrapping_sub((x >> (127 - bit)) & 1);
        v = (v >> 1) ^ (0xe1000000000000000000000000000000u128 & 0u128.wrapping_sub(v & 1));
    }
    z
}
pub struct Aes128Gcm {
    aes: Aes128,
    h: Secret<16>,
}
impl Aes128Gcm {
    pub fn new(key: &[u8; 16]) -> Self {
        let aes = Aes128::new(key);
        let h = Secret::new(aes.encrypt(&[0; 16]));
        Self { aes, h }
    }
    pub fn seal_in_place(&self, nonce: &Nonce, aad: &[u8], data: &mut [u8]) -> Result<Tag, Error> {
        lengths(aad.len() as u64, data.len() as u64)?;
        self.crypt(nonce, data);
        Ok(self.tag(nonce, aad, data))
    }
    /// Verify before decrypting; authentication failure leaves data unchanged.
    pub fn open_in_place(
        &self,
        nonce: &Nonce,
        aad: &[u8],
        data: &mut [u8],
        tag: &Tag,
    ) -> Result<(), Error> {
        lengths(aad.len() as u64, data.len() as u64)?;
        let expected = Secret::new(self.tag(nonce, aad, data));
        if !equal(&expected.0, tag) {
            return Err(Error::AuthenticationFailed);
        }
        self.crypt(nonce, data);
        Ok(())
    }
    fn crypt(&self, nonce: &Nonce, data: &mut [u8]) {
        let mut counter = Secret::new([0; 16]);
        counter.0[..12].copy_from_slice(nonce);
        for (i, chunk) in data.chunks_mut(16).enumerate() {
            counter.0[12..].copy_from_slice(&(2u32.wrapping_add(i as u32)).to_be_bytes());
            let stream = Secret::new(self.aes.encrypt(&counter.0));
            for (byte, key) in chunk.iter_mut().zip(&stream.0) {
                *byte ^= key;
            }
        }
    }
    fn tag(&self, nonce: &Nonce, aad: &[u8], ciphertext: &[u8]) -> Tag {
        let h = u128::from_be_bytes(self.h.0);
        let mut acc = 0u128;
        for data in [aad, ciphertext] {
            for chunk in data.chunks(16) {
                let mut block = Secret::new([0; 16]);
                block.0[..chunk.len()].copy_from_slice(chunk);
                acc = gmul(acc ^ u128::from_be_bytes(block.0), h);
            }
        }
        let bits = ((aad.len() as u128 * 8) << 64) | (ciphertext.len() as u128 * 8);
        acc = gmul(acc ^ bits, h);
        let mut counter = Secret::new([0; 16]);
        counter.0[..12].copy_from_slice(nonce);
        counter.0[15] = 1;
        let mask = Secret::new(self.aes.encrypt(&counter.0));
        let result = (acc ^ u128::from_be_bytes(mask.0)).to_be_bytes();
        crate::wipe(core::slice::from_mut(&mut acc));
        result
    }
}
fn lengths(aad: u64, data: u64) -> Result<(), Error> {
    if aad > u64::MAX / 8 || data > (u32::MAX as u64 - 1) * 16 {
        Err(Error::InvalidLength)
    } else {
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nist_block_and_length_boundaries() {
        let aes = Aes128::new(&[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15]);
        assert_eq!(
            aes.encrypt(&[
                0, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd,
                0xee, 0xff
            ]),
            [
                0x69, 0xc4, 0xe0, 0xd8, 0x6a, 0x7b, 0x04, 0x30, 0xd8, 0xcd, 0xb7, 0x80, 0x70, 0xb4,
                0xc5, 0x5a
            ]
        );
        let max = (u32::MAX as u64 - 1) * 16;
        assert_eq!(lengths(u64::MAX / 8, max), Ok(()));
        assert_eq!(lengths(u64::MAX / 8 + 1, 0), Err(Error::InvalidLength));
        assert_eq!(lengths(0, max + 1), Err(Error::InvalidLength));
    }
}
