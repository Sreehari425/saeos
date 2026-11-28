//! Local shadow records and bounded Argon2id verification.

use argon2::Argon2;
use argon2::password_hash::{PasswordHash, PasswordVerifier};

// Run the same work when an account has no usable record. A match with
// this dummy hash can never authorize a login.
const DUMMY_HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$c2Flb3MtZHVtbXktc2FsdA$jrfQai3dxmFSy2IKCyoP7LCwQaD1kwfu16kUi25TKWs";

pub fn shadow_record<'a>(shadow: &'a str, user: &str) -> Option<&'a str> {
    let mut record = None;
    for line in shadow
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
    {
        let (name, hash) = line.split_once(':')?;
        if name == user {
            if record.is_some() {
                return None;
            }
            record = Some(hash);
        }
    }
    record
}

fn parse_record(record: &str) -> Option<PasswordHash<'_>> {
    let hash = PasswordHash::new(record).ok()?;
    let mut salt = [0; 64];
    let salt_len = hash.salt?.decode_b64(&mut salt).ok()?.len();
    // The verifier uses the parameters from the PHC string. Validate them
    // before it can allocate a workspace or start hashing.
    if hash.algorithm.as_str() != "argon2id"
        || hash.version != Some(19)
        || hash.params.iter().count() != 3
        || hash.params.get_decimal("m") != Some(19456)
        || hash.params.get_decimal("t") != Some(2)
        || hash.params.get_decimal("p") != Some(1)
        || hash.hash?.len() != 32
        || salt_len < 16
    {
        return None;
    }
    Some(hash)
}

pub fn verify(record: Option<&str>, password: &[u8]) -> bool {
    let record = record.and_then(parse_record);
    let usable = record.is_some();
    let hash = record.unwrap_or_else(|| parse_record(DUMMY_HASH).expect("valid dummy hash"));
    let matches = Argon2::default().verify_password(password, &hash).is_ok();
    usable && matches
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHADOW: &str = include_str!("../../tests/shadow.fixture");

    #[test]
    fn verifies_only_matching_supported_password_records() {
        let record = shadow_record(SHADOW, "sae").unwrap();
        assert!(verify(Some(record), b"1234"));
        assert!(!verify(Some(record), b"wrong"));
        assert!(!verify(None, b"1234"));
        assert!(!verify(Some("!"), b"1234"));
        assert!(parse_record(&record.replace("m=19456", "m=999999")).is_none());
    }

    #[test]
    fn rejects_ambiguous_or_broken_shadow_records() {
        assert_eq!(shadow_record("sae:!\nsae:hash\n", "sae"), None);
        assert_eq!(shadow_record("sae:hash\nbroken\n", "sae"), None);
        assert_eq!(shadow_record("root:!\nsae:!\n", "sae"), Some("!"));
    }
}
