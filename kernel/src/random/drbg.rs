//! HMAC_DRBG using SHA-256, following SP 800-90A sections 10.1.2.2–10.1.2.5.

use super::wipe;
use saeos_crypto::hmac::hmac_sha256 as hmac;

pub struct Drbg {
    key: [u8; 32],
    value: [u8; 32],
}

impl Drbg {
    pub fn new(seed: &[u8]) -> Self {
        let mut state = Self {
            key: [0; 32],
            value: [1; 32],
        };
        state.update(seed);
        state
    }

    fn update(&mut self, seed: &[u8]) {
        self.key = hmac(&self.key, &[&self.value, &[0], seed]);
        self.value = hmac(&self.key, &[&self.value]);
        if !seed.is_empty() {
            self.key = hmac(&self.key, &[&self.value, &[1], seed]);
            self.value = hmac(&self.key, &[&self.value]);
        }
    }

    pub fn reseed(&mut self, seed: &[u8]) {
        self.update(seed);
    }

    pub fn generate(&mut self, output: &mut [u8]) {
        for chunk in output.chunks_mut(self.value.len()) {
            self.value = hmac(&self.key, &[&self.value]);
            chunk.copy_from_slice(&self.value[..chunk.len()]);
        }
        self.update(&[]);
    }
}

impl Drop for Drbg {
    fn drop(&mut self) {
        wipe(&mut self.key);
        wipe(&mut self.value);
    }
}
