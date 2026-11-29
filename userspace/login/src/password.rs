//! Local shadow records and bounded Argon2id verification.

#[path = "password/argon2id.rs"]
mod argon2id;
#[path = "password/blake2b.rs"]
mod blake2b;
#[path = "password/secret.rs"]
mod secret;
#[path = "password/verifier.rs"]
mod verifier;

pub(crate) use secret::SecretArray;
pub(crate) use verifier::verify;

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

#[cfg(test)]
mod tests {
    use super::*;
    use argon2::password_hash::{PasswordHash, PasswordVerifier};
    use argon2::{Algorithm, Argon2, Params, Version};

    const SHADOW: &str = include_str!("../../tests/shadow.fixture");
    const CONSOLE_SHADOW: &str = include_str!("../../../configs/console.shadow");

    fn reference_record(record: &str) -> Option<PasswordHash<'_>> {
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

    fn reference_verify(record: Option<&str>, password: &[u8]) -> bool {
        let record = record.and_then(reference_record);
        let usable = record.is_some();
        let hash =
            record.unwrap_or_else(|| reference_record(DUMMY_HASH).expect("valid dummy hash"));
        let matches = Argon2::default().verify_password(password, &hash).is_ok();
        usable && matches
    }

    #[test]
    fn rejects_ambiguous_or_broken_shadow_records() {
        assert_eq!(shadow_record("sae:!\nsae:hash\n", "sae"), None);
        assert_eq!(shadow_record("sae:hash\nbroken\n", "sae"), None);
        assert_eq!(shadow_record("root:!\nsae:!\n", "sae"), Some("!"));
    }

    fn assert_hex(bytes: &[u8], hex: &str) {
        assert_eq!(bytes.len() * 2, hex.len());
        for (index, &byte) in bytes.iter().enumerate() {
            let pair = &hex[2 * index..2 * index + 2];
            assert_eq!(byte, u8::from_str_radix(pair, 16).unwrap(), "byte {index}");
        }
    }

    #[test]
    fn blake2b_vectors() {
        let sequential: Vec<_> = (0..129).collect();
        // The "abc" digest is from RFC 7693. The other cases were generated
        // with Python hashlib.blake2b to exercise block boundaries.
        let cases: [(&[u8], &str); 4] = [
            (
                b"",
                concat!(
                    "786a02f742015903c6c6fd852552d272912f4740e15847618a86e217f71f5419d2",
                    "5e1031afee585313896444934eb04b903a685b1448b755d56f701afe9be2ce",
                ),
            ),
            (
                b"abc",
                concat!(
                    "ba80a53f981c4d0d6a2797b69f12f6e94c212f14685ac4b74b12bb6fdbffa2d17",
                    "d87c5392aab792dc252d5de4533cc9518d38aa8dbf1925ab92386edd4009923",
                ),
            ),
            (
                &sequential[..128],
                concat!(
                    "2319e3789c47e2daa5fe807f61bec2a1a6537fa03f19ff32e87eecbfd64b7e0e8c",
                    "cff439ac333b040f19b0c4ddd11a61e24ac1fe0f10a039806c5dcc0da3d115",
                ),
            ),
            (
                &sequential,
                "3586bda6d7d2c9420f3c618bb67d33e8d352923d219c9cf020ec9e70e51cb58afc",
            ),
        ];
        for (input, expected) in cases {
            let mut hash = blake2b::Blake2b::new(expected.len() / 2);
            for chunk in input.chunks(37) {
                hash.update(chunk);
            }
            let mut result = SecretArray([0; 64]);
            let output = &mut result.0[..expected.len() / 2];
            hash.finish(output);
            assert_hex(output, expected);
        }
    }

    #[test]
    fn agrees_with_rustcrypto_and_reference_argon2id() {
        let reference = Argon2::new(
            Algorithm::Argon2id,
            Version::V0x13,
            Params::new(19456, 2, 1, Some(32)).unwrap(),
        );
        let binary: Vec<u8> = (0..=255).collect();
        for (password_len, salt_len) in
            [(0, 16), (1, 17), (127, 31), (128, 32), (129, 47), (256, 48)]
        {
            let (password, salt) = (&binary[..password_len], &binary[..salt_len]);
            let mut actual = [0; 32];
            let mut expected = [0; 32];
            argon2id::derive(password, salt, &mut actual).unwrap();
            reference
                .hash_password_into(password, salt, &mut expected)
                .unwrap();
            assert_eq!(
                actual, expected,
                "password length {password_len}, salt length {salt_len}"
            );

            // Independently generated with argon2id_hash_raw in libargon2.
            match password_len {
                0 => assert_hex(
                    &actual,
                    "31548c3f7ac123313b17ce8558728d7a646713a864818d8ed9bb99771b7b1a4c",
                ),
                256 => assert_hex(
                    &actual,
                    "35b06ac8cda044aab2c8bac8973a8f27f78b8d643a9d878163308ecc51f2157b",
                ),
                _ => {}
            }
        }
    }

    #[test]
    fn verifier_agrees_on_existing_records_and_failures() {
        let fixture = shadow_record(SHADOW, "sae").unwrap();
        let shipped = shadow_record(CONSOLE_SHADOW, "sae").unwrap();
        let reordered = fixture.replace("m=19456,t=2,p=1", "p=1,m=19456,t=2");
        let unsupported = fixture.replace("m=19456", "m=999999");
        for (record, password, expected) in [
            (Some(fixture), &b"1234"[..], true),
            (Some(shipped), &b"1234"[..], true),
            (Some(&*reordered), &b"1234"[..], true),
            (Some(fixture), &b"wrong"[..], false),
            (Some(&*unsupported), &b"1234"[..], false),
            (Some("!"), &b"1234"[..], false),
            (None, &b"1234"[..], false),
        ] {
            assert_eq!(reference_verify(record, password), expected);
            assert_eq!(verify(record, password), expected);
        }
    }

    #[test]
    fn phc_parser_agrees_on_bounds_and_canonical_encoding() {
        let fixture = shadow_record(SHADOW, "sae").unwrap();
        let salt = fixture.split('$').nth(4).unwrap();
        let tag = fixture.split('$').nth(5).unwrap();
        let salt_with_bad_tail = format!("{}R", &salt[..salt.len() - 1]);
        let tag_with_bad_tail = format!("{}J", &tag[..tag.len() - 1]);
        let cases = [
            (fixture.to_owned(), true),
            (fixture.replace("m=19456,t=2,p=1", "t=2,p=1,m=19456"), true),
            (fixture.replace(salt, &"A".repeat(64)), true),
            (fixture.replace(salt, &"A".repeat(21)), false),
            (fixture.replace(salt, &"A".repeat(65)), false),
            (fixture.replace(salt, &salt_with_bad_tail), false),
            (fixture.replace(salt, &format!("{salt}=")), false),
            (fixture.replace(tag, &tag_with_bad_tail), false),
            (fixture.replace(tag, &tag[..42]), false),
            (fixture.replace(tag, &format!("{tag}=")), false),
            (fixture.replace("v=19", "v=019"), false),
            (fixture.replace("v=19", "v=16"), false),
            (fixture.replace("m=19456", "m=19455"), false),
            (fixture.replace("m=19456", "m=019456"), false),
            (fixture.replace("p=1", "p=2"), false),
            (fixture.replace("p=1", "t=2"), false),
            (fixture.replace("p=1", "p=1,keyid=AAAA"), false),
            (fixture.replace("argon2id", "argon2i"), false),
            (format!("{fixture}$"), false),
            ("!".to_owned(), false),
        ];
        for (record, accepted) in cases {
            assert_eq!(reference_record(&record).is_some(), accepted, "{record}");
            assert_eq!(verifier::accepts_record(&record), accepted, "{record}");
        }
    }
}
