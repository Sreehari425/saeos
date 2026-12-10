use saeos_crypto::aead::{Aes128Gcm, ChaCha20Poly1305, Error};
fn hex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}
fn run(text: &str) -> (usize, usize) {
    let (mut tested, mut unsupported) = (0, 0);
    for line in text.lines().filter(|l| !l.starts_with('#')) {
        let fields: Vec<_> = line.split('\t').collect();
        assert_eq!(fields.len(), 10);
        let (key, nonce, aad, msg, ct, tag) = (
            hex(fields[3]),
            hex(fields[4]),
            hex(fields[5]),
            hex(fields[6]),
            hex(fields[7]),
            hex(fields[8]),
        );
        let supported = key.len() == if fields[0] == "aes" { 16 } else { 32 }
            && nonce.len() == 12
            && tag.len() == 16;
        if !supported {
            unsupported += 1;
            continue;
        }
        let nonce = nonce.try_into().unwrap();
        let tag = tag.try_into().unwrap();
        let mut data = ct.clone();
        let result = if fields[0] == "aes" {
            Aes128Gcm::new(key.as_slice().try_into().unwrap())
                .open_in_place(&nonce, &aad, &mut data, &tag)
        } else {
            ChaCha20Poly1305::new(key.as_slice().try_into().unwrap())
                .open_in_place(&nonce, &aad, &mut data, &tag)
        };
        match fields[2] {
            "valid" => {
                assert_eq!(result, Ok(()), "{} {}", fields[0], fields[1]);
                assert_eq!(data, msg);
                let mut data = msg.clone();
                let actual = if fields[0] == "aes" {
                    Aes128Gcm::new(key.as_slice().try_into().unwrap())
                        .seal_in_place(&nonce, &aad, &mut data)
                } else {
                    ChaCha20Poly1305::new(key.as_slice().try_into().unwrap())
                        .seal_in_place(&nonce, &aad, &mut data)
                }
                .unwrap();
                assert_eq!(actual, tag, "{} {} tag", fields[0], fields[1]);
                assert_eq!(data, ct);
            }
            "invalid" => {
                assert_eq!(
                    result,
                    Err(Error::AuthenticationFailed),
                    "{} {}",
                    fields[0],
                    fields[1]
                );
                assert_eq!(data, ct);
            }
            other => panic!("unclassified vector {other}"),
        }
        tested += 1;
    }
    (tested, unsupported)
}
#[test]
fn wycheproof_valid_and_invalid_vectors() {
    assert_eq!(run(include_str!("vectors/wycheproof.tsv")), (383, 258));
}
#[test]
fn independent_openssl_reference_boundary_matrix() {
    assert_eq!(run(include_str!("vectors/reference.tsv")), (224, 0));
}
#[test]
fn aes_nist_empty_message_and_each_tampered_component() {
    assert_eq!(
        Aes128Gcm::new(&[0; 16])
            .seal_in_place(&[0; 12], &[], &mut [])
            .unwrap(),
        hex("58e2fccefa7e3061367f1d57a4e7455a").as_slice()
    );
    for aes in [false, true] {
        let nonce = [0x23; 12];
        let aad = b"associated data";
        let msg = b"confidential message";
        let mut ct = msg.to_vec();
        let seal = |nonce: &[u8; 12], aad: &[u8], data: &mut [u8]| {
            if aes {
                Aes128Gcm::new(&[1; 16]).seal_in_place(nonce, aad, data)
            } else {
                ChaCha20Poly1305::new(&[1; 32]).seal_in_place(nonce, aad, data)
            }
        };
        let tag = seal(&nonce, aad, &mut ct).unwrap();
        for kind in 0..5 {
            for bit in 0..8 {
                let mut nonce = nonce;
                let mut aad = aad.to_vec();
                let mut data = ct.clone();
                let mut tag = tag;
                let mut key = [1u8; 32];
                match kind {
                    0 => nonce[0] ^= 1 << bit,
                    1 => aad[0] ^= 1 << bit,
                    2 => data[0] ^= 1 << bit,
                    3 => tag[0] ^= 1 << bit,
                    _ => key[0] ^= 1 << bit,
                }
                let before = data.clone();
                let result = if aes {
                    Aes128Gcm::new(key[..16].try_into().unwrap())
                        .open_in_place(&nonce, &aad, &mut data, &tag)
                } else {
                    ChaCha20Poly1305::new(&key).open_in_place(&nonce, &aad, &mut data, &tag)
                };
                assert_eq!(result, Err(Error::AuthenticationFailed));
                assert_eq!(data, before);
            }
        }
    }
}

#[test]
fn nist_cavs_encrypt_and_decrypt_responses() {
    assert_eq!(run(include_str!("vectors/nist.tsv")), (750, 0));
}
