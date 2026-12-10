//! Offline, independently sourced correctness and adversarial coverage.
use saeos_crypto::{HmacSha256, Sha256, curve25519, hkdf, sha512::Sha512};

#[test]
fn secret_drop_wipes_owned_storage() {
    use core::mem::MaybeUninit;
    let mut storage = MaybeUninit::new(saeos_crypto::Secret::new([0xa5u8; 32]));
    let ptr = storage.as_mut_ptr();
    // Keep the allocation alive after the destructor without dropping twice.
    unsafe {
        core::ptr::drop_in_place(ptr);
        assert_eq!(core::slice::from_raw_parts(ptr.cast::<u8>(), 32), &[0; 32]);
    }
}

#[test]
fn ed25519_signing_matches_independent_reference() {
    let mut count = 0;
    for line in include_str!("vectors/signing-reference.tsv").lines() {
        let fields: Vec<_> = line.split('\t').map(hex).collect();
        let key = curve25519::SigningKey::new(&fields[0].as_slice().try_into().unwrap());
        assert_eq!(key.public.as_slice(), fields[1]);
        let signature = key.sign(&fields[2]);
        assert_eq!(signature.as_slice(), fields[3]);
        assert!(curve25519::verify(&key.public, &fields[2], &signature));
        let mut changed = fields[2].clone();
        changed.push(0);
        assert!(!curve25519::verify(&key.public, &changed, &signature));
        count += 1;
    }
    assert_eq!(count, 16);
}

#[test]
fn rfc4231_all_sha256_cases() {
    let cases = [
        (vec![0x0b; 20], b"Hi There".to_vec(), "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"),
        (b"Jefe".to_vec(), b"what do ya want for nothing?".to_vec(), "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"),
        (vec![0xaa; 20], vec![0xdd; 50], "773ea91e36800e46854db8ebd09181a72959098b3ef8c122d9635514ced565fe"),
        ((1..=25).collect(), vec![0xcd; 50], "82558a389a443c0ea4cc819899f2083a85f0faa3e578f8077a2e3ff46729665b"),
        (vec![0x0c; 20], b"Test With Truncation".to_vec(), "a3b6167473100ee06e0c796c2955552b"),
        (vec![0xaa; 131], b"Test Using Larger Than Block-Size Key - Hash Key First".to_vec(), "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"),
        (vec![0xaa; 131], b"This is a test using a larger than block-size key and a larger than block-size data. The key needs to be hashed before being used by the HMAC algorithm.".to_vec(), "9b09ffa71b942fcb27635fbcd5b0e944bfdc63644f0713938a7f51535c3a35e2"),
    ];
    for (key, message, expected) in cases {
        let result = saeos_crypto::hmac::hmac_sha256(&key, &[&message]);
        let expected = hex(expected);
        assert_eq!(&result[..expected.len()], expected);
    }
}

#[test]
fn rfc5869_long_and_empty_salt_info() {
    for (input, salt, info, expected_prk, expected) in [
        (
            (0..=79).collect::<Vec<u8>>(),
            (0x60..=0xaf).collect::<Vec<u8>>(),
            (0xb0..=0xff).collect::<Vec<u8>>(),
            "06a6b88c5853361a06104c9ceb35b45cef760014904671014a193f40c15fc244",
            "b11e398dc80327a1c8e7f78c596a49344f012eda2d4efad8a050cc4c19afa97c59045a99cac7827271cb41c65e590e09da3275600c2f09b8367793a9aca3db71cc30c58179ec3e87c14c01d5c1f3434f1d87",
        ),
        (
            vec![0x0b; 22],
            vec![],
            vec![],
            "19ef24a32c717b167f33a91d6f648bdf96596776afdb6377ac434c1c293ccb04",
            "8da4e775a563c18f715f802a063c5a31b8a11f5c5ee1879ec3454e5f3c738d2d9d201395faa4b61a96c8",
        ),
    ] {
        let prk = hkdf::extract(&salt, &input);
        assert_eq!(prk.as_bytes().as_slice(), hex(expected_prk));
        let expected = hex(expected);
        let mut output = vec![0; expected.len()];
        hkdf::expand(&prk, &[&info], &mut output).unwrap();
        assert_eq!(output, expected);
    }
}

fn hex(text: &str) -> Vec<u8> {
    assert!(text.len().is_multiple_of(2));
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
        .collect()
}

#[test]
fn pinned_wycheproof_curve_acceptance_rules() {
    let mut counts = [0; 2];
    for line in include_str!("vectors/curves.tsv").lines() {
        let f: Vec<_> = line.split('\t').collect();
        assert_eq!(f.len(), 7);
        let a = hex(f[3]);
        let b = hex(f[4]);
        let c = hex(f[5]);
        if f[0] == "ed25519" {
            counts[0] += 1;
            let valid = match (a.as_slice().try_into(), c.as_slice().try_into()) {
                (Ok(public), Ok(signature)) => curve25519::verify(public, &b, signature),
                _ => false, // Wrong-sized signatures are outside the fixed-size API.
            };
            assert_eq!(valid, f[2] == "valid", "Ed25519 {} {}", f[1], f[6]);
        } else {
            counts[1] += 1;
            let actual = curve25519::x25519(&a.try_into().unwrap(), &b.try_into().unwrap());
            let expected: [u8; 32] = c.try_into().unwrap();
            assert_eq!(
                actual,
                if expected == [0; 32] {
                    None
                } else {
                    Some(expected)
                },
                "X25519 {} {}",
                f[1],
                f[6]
            );
        }
    }
    assert_eq!(counts, [210, 518]);
}

fn digest(sha512: bool, input: &[u8], seed: u32) -> Vec<u8> {
    // Random partitions include empty updates and deliberately cross blocks.
    let mut seed = seed;
    let mut sha256 = Sha256::new();
    let mut sha512_state = Sha512::new();
    let mut remaining = input;
    while !remaining.is_empty() {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        let n = (1 + seed as usize % 193).min(remaining.len());
        sha256.try_update(&[]).unwrap();
        sha512_state.try_update(&[]).unwrap();
        sha256.try_update(&remaining[..n]).unwrap();
        sha512_state.try_update(&remaining[..n]).unwrap();
        remaining = &remaining[n..];
    }
    if sha512 {
        sha512_state.finish().to_vec()
    } else {
        sha256.finish().to_vec()
    }
}

#[test]
fn nist_sha_short_long_and_seeded_partitions() {
    let mut count = 0;
    for (large, text) in [
        (false, include_str!("vectors/SHA256ShortMsg.rsp")),
        (false, include_str!("vectors/SHA256LongMsg.rsp")),
        (true, include_str!("vectors/SHA512ShortMsg.rsp")),
        (true, include_str!("vectors/SHA512LongMsg.rsp")),
    ] {
        let mut length = 0;
        let mut message = Vec::new();
        for line in text.lines() {
            if let Some(value) = line.strip_prefix("Len = ") {
                length = value.trim().parse::<usize>().unwrap();
                assert!(
                    length.is_multiple_of(8),
                    "bit-oriented vectors need explicit classification"
                );
            } else if let Some(value) = line.strip_prefix("Msg = ") {
                message = hex(value.trim());
                message.truncate(length / 8);
                assert_eq!(message.len(), length / 8);
            } else if let Some(value) = line.strip_prefix("MD = ") {
                let expected = hex(value.trim());
                for seed in [0, 0x5ae05, u32::MAX] {
                    assert_eq!(
                        digest(large, &message, seed),
                        expected,
                        "bits={length} sha512={large}"
                    );
                }
                count += 1;
            }
        }
    }
    assert_eq!(count, 386);
}

#[test]
fn independent_hash_hmac_hkdf_boundaries_and_partitions() {
    let mut counts = [0; 4];
    for line in include_str!("vectors/primitive-reference.tsv").lines() {
        let f: Vec<_> = line.split('\t').collect();
        let key = hex(f[1]);
        let message = hex(f[2]);
        let info = hex(f[3]);
        let expected = hex(f[4]);
        match f[0] {
            "sha256" | "sha512" => {
                let large = f[0] == "sha512";
                counts[usize::from(large)] += 1;
                assert_eq!(digest(large, &message, 42), expected);
            }
            "hmac" => {
                counts[2] += 1;
                let mut mac = HmacSha256::new(&key);
                for chunk in message.chunks(17) {
                    mac.try_update(chunk).unwrap();
                }
                mac.verify(&expected.try_into().unwrap()).unwrap();
            }
            "hkdf" => {
                counts[3] += 1;
                let prk = hkdf::extract(&key, &message);
                let mut output = vec![0xa5; expected.len()];
                let parts: Vec<_> = info.chunks(7).collect();
                hkdf::expand(&prk, &parts, &mut output).unwrap();
                assert_eq!(output, expected);
            }
            _ => panic!("unknown fixture algorithm"),
        }
    }
    assert_eq!(counts, [14, 14, 98, 8]);
}
