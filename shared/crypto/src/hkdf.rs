//! RFC 5869 HKDF-SHA-256. Salt omission is represented by an empty slice.
use crate::{Secret, hmac::hmac_sha256};

pub const MAX_OUTPUT: usize = 255 * 32;
#[derive(Debug, PartialEq, Eq)]
pub struct OutputTooLong;

pub fn extract(salt: &[u8], input: &[u8]) -> Secret<32> {
    Secret::new(hmac_sha256(salt, &[input]))
}

/// On length failure the output is unchanged. Info is a concatenation of parts.
pub fn expand(prk: &Secret<32>, info: &[&[u8]], output: &mut [u8]) -> Result<(), OutputTooLong> {
    if output.len() > MAX_OUTPUT {
        return Err(OutputTooLong);
    }
    let mut previous = Secret::new([0u8; 32]);
    let mut previous_len = 0;
    for (index, chunk) in output.chunks_mut(32).enumerate() {
        let mut mac = crate::HmacSha256::new(prk.as_bytes());
        mac.update(&previous.as_bytes()[..previous_len]);
        for part in info {
            mac.update(part);
        }
        mac.update(&[(index + 1) as u8]);
        *previous.as_mut_bytes() = mac.finish();
        chunk.copy_from_slice(&previous.as_bytes()[..chunk.len()]);
        previous_len = 32;
    }
    Ok(())
}
