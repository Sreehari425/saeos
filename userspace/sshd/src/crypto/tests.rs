use super::*;

fn hex<const N: usize>(text: &str) -> [u8; N] {
    assert_eq!(text.len(), 2 * N);
    core::array::from_fn(|i| u8::from_str_radix(&text[2 * i..2 * i + 2], 16).unwrap())
}

#[test]
fn standard_hashes() {
    assert_eq!(
        sha256(&[b"a", b"bc"]),
        hex("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
    );
    assert_eq!(
        sha512::hash(&[b"a", b"bc"]),
        hex(concat!(
            "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a",
            "2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f"
        ))
    );
}

#[test]
fn rfc7748_exchange() {
    let a = hex("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a");
    let b = hex("5dab087e624a8a4b79e17f8b83800ee66f3bb1292618b6fd1c2f8b27ff88e0eb");
    let a_public = x25519_public(&a);
    let b_public = x25519_public(&b);
    assert_eq!(
        a_public,
        hex("8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a")
    );
    assert_eq!(
        b_public,
        hex("de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f")
    );
    let shared = hex("4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742");
    assert_eq!(x25519(&a, &b_public), Some(shared));
    assert_eq!(x25519(&b, &a_public), Some(shared));
    assert_eq!(x25519(&a, &[0; 32]), None);
}

#[test]
fn rfc8032_sign_and_verify() {
    let seed = hex("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60");
    let signing = SigningKey::new(&seed);
    let public = hex("d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a");
    assert_eq!(signing.public, public);
    let mut signature = signing.sign(b"");
    assert_eq!(
        signature,
        hex(concat!(
            "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155",
            "5fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b"
        ))
    );
    assert!(verify(&public, b"", &signature));
    assert!(!verify(&public, b"changed", &signature));
    assert!(!verify(&[0; 32], b"", &signature));
    signature[63] ^= 0x80;
    assert!(!verify(&public, b"", &signature));
}

#[test]
fn chacha_and_poly1305_vectors() {
    assert_eq!(
        symmetric::block(&[0; 32], [0; 8], 0),
        hex(concat!(
            "76b8e0ada0f13d90405d6ae55386bd28bdd219b8a08ded1aa836efcc8b770dc7",
            "da41597c5157488d7724e03fb8d84a376a43b8f41518a11cc387b669b2ee6586"
        ))
    );
    let poly = hex("85d6be7857556d337f4452fe42d506a80103808afb0db2fd4abff6af4149f51b");
    assert_eq!(
        symmetric::poly1305(&poly, b"Cryptographic Forum Research Group"),
        hex("a8061dc1305136c6c22b8baf0c0127a9")
    );
}

#[test]
fn packet_authentication_precedes_decryption() {
    let key = PacketKey::new(Secret::new(core::array::from_fn(|i| i as u8)));
    let mut packet = *b"\x00\x00\x00\x08abcdefgh";
    let original = packet;
    let tag: [u8; TAG_SIZE] = key.seal(3, &mut packet);
    assert_ne!(packet, original);
    let ciphertext = packet;
    assert!(!key.open(4, &mut packet, &tag));
    assert_eq!(packet, ciphertext);
    assert!(key.open(3, &mut packet, &tag));
    assert_eq!(packet, original);
}

#[test]
fn openssl_ed25519_multiple_blocks() {
    // OpenSSL pkeyutl -sign -rawin with seed 0..32 and message 0..200.
    let signing = SigningKey::new(&core::array::from_fn(|i| i as u8));
    let message: [u8; 200] = core::array::from_fn(|i| i as u8);
    let expected = hex(concat!(
        "2e2dbd7439d8a00986fa2ff9aa0afd788e4426c57f5dc4936bb0ab21f7549a50",
        "54f3d4cadb93b1e5acaf7619baf02c3298704b83cf85230ea890955920a67609"
    ));
    assert_eq!(
        signing.public,
        hex("03a107bff3ce10be1d70dd18e74bc09967e4d6309ba50d5f1ddc8664125531b8")
    );
    assert_eq!(signing.sign(&message), expected);
    assert!(verify(&signing.public, &message, &expected));
}
