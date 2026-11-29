//! Bounded verification of the PHC records used by the login program.

use super::argon2id::{self, LANES, MEMORY_KIB, PASSES, TAG_BYTES, VERSION};
use super::secret::SecretArray;

const MIN_SALT_BYTES: usize = 16;
const MAX_SALT_BYTES: usize = 48;

struct Record {
    salt: [u8; MAX_SALT_BYTES],
    salt_len: usize,
    tag: [u8; TAG_BYTES],
}

impl Record {
    fn parse(input: &str) -> Option<Self> {
        let mut fields = input.split('$');
        if !fields.next()?.is_empty() || fields.next()? != "argon2id" {
            return None;
        }
        let version = fields.next()?.strip_prefix("v=")?;
        if decimal(version)? != VERSION {
            return None;
        }
        check_parameters(fields.next()?)?;
        let salt = fields.next()?;
        let tag = fields.next()?;
        if !(22..=64).contains(&salt.len()) || tag.len() != 43 || fields.next().is_some() {
            return None;
        }

        let mut record = Self {
            salt: [0; MAX_SALT_BYTES],
            salt_len: 0,
            tag: [0; TAG_BYTES],
        };
        record.salt_len = decode_base64(salt, &mut record.salt)?;
        if record.salt_len < MIN_SALT_BYTES || decode_base64(tag, &mut record.tag)? != TAG_BYTES {
            return None;
        }
        Some(record)
    }
}

fn decimal(field: &str) -> Option<u32> {
    if (field.len() > 1 && field.starts_with('0')) || !field.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    field.parse().ok()
}

fn check_parameters(input: &str) -> Option<()> {
    let mut seen = 0;
    for field in input.split(',') {
        let (name, value) = field.split_once('=')?;
        let (bit, expected) = match name {
            "m" => (1, MEMORY_KIB),
            "t" => (2, PASSES),
            "p" => (4, LANES),
            _ => return None,
        };
        if seen & bit != 0 || decimal(value)? as usize != expected {
            return None;
        }
        seen |= bit;
    }
    (seen == 7).then_some(())
}

fn decode_base64(input: &str, output: &mut [u8]) -> Option<usize> {
    let mut pending = 0u16;
    let mut bits = 0;
    let mut written = 0;
    for byte in input.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        pending = (pending << 6) | u16::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            *output.get_mut(written)? = (pending >> bits) as u8;
            written += 1;
            pending &= (1 << bits) - 1;
        }
    }
    // An extra sextet or nonzero unused bits are noncanonical encodings.
    (bits < 6 && pending == 0).then_some(written)
}

#[inline(never)]
fn digest_matches(candidate: &[u8; TAG_BYTES], expected: &[u8; TAG_BYTES]) -> bool {
    let mut difference = 0;
    for (&candidate, &expected) in candidate.iter().zip(expected) {
        difference |= candidate ^ expected;
    }
    // Keep the reduction observable to the optimizer before testing it.
    core::hint::black_box(difference) == 0
}

pub(crate) fn verify(record: Option<&str>, password: &[u8]) -> bool {
    let record = record.and_then(Record::parse);
    let usable = record.is_some();
    let record =
        record.unwrap_or_else(|| Record::parse(super::DUMMY_HASH).expect("valid dummy hash"));
    let mut candidate = SecretArray([0; TAG_BYTES]);
    if argon2id::derive(password, &record.salt[..record.salt_len], &mut candidate.0).is_none() {
        return false;
    }
    let matched = digest_matches(&candidate.0, &record.tag);
    usable && matched
}

#[cfg(test)]
pub(super) fn accepts_record(record: &str) -> bool {
    Record::parse(record).is_some()
}
