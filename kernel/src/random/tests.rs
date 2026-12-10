use super::*;

fn bytes(text: &str) -> alloc::vec::Vec<u8> {
    assert_eq!(text.len() % 2, 0);
    text.as_bytes()
        .chunks_exact(2)
        .map(|pair| u8::from_str_radix(core::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}

fn known_answer(seed: &str, reseed: Option<&str>, expected: &str) {
    let mut state = Drbg::new(&bytes(seed));
    if let Some(reseed) = reseed {
        state.reseed(&bytes(reseed));
    }
    // The CAVP response contains the second Generate call's output.
    let mut output = [0; 128];
    state.generate(&mut output);
    state.generate(&mut output);
    assert_eq!(output.as_slice(), bytes(expected));
}

// NIST CAVP HMAC_DRBG SHA-256 COUNT=0; provenance pins the existing vectors.
fn nist_case(index: usize) {
    let row = include_str!("../../../shared/crypto/tests/vectors/hmac-drbg.tsv")
        .lines()
        .nth(index)
        .unwrap();
    let fields: alloc::vec::Vec<_> = row.split('\t').collect();
    known_answer(
        fields[1],
        (!fields[2].is_empty()).then_some(fields[2]),
        fields[3],
    );
}

#[test]
fn nist_no_reseed() {
    nist_case(0);
}

#[test]
fn nist_reseed() {
    nist_case(1);
}

#[test]
fn readiness_short_reads_and_reseed_recovery() {
    let mut rng = Generator::new();
    let mut output = [42; MAX_REQUEST + 1];
    assert_eq!(rng.fill(&mut []), Ok(0));
    assert_eq!(rng.fill(&mut output), Err(Errno::ENODEV));
    rng.available = true;
    assert_eq!(rng.needed(0), INITIAL);
    assert_eq!(rng.fill(&mut output), Err(Errno::EAGAIN));
    assert_eq!(output, [42; MAX_REQUEST + 1]);
    rng.provide(&[1; INITIAL], 0);
    assert_eq!(rng.fill(&mut output), Ok(MAX_REQUEST));
    assert_eq!(output[MAX_REQUEST], 42);
    assert_eq!(rng.needed(SOFT_NS - 1), 0);
    assert_eq!(rng.needed(SOFT_NS), ENTROPY);

    rng.bytes = SOFT_BYTES;
    assert_eq!(rng.needed(1), ENTROPY);
    rng.bytes = HARD_BYTES - 3;
    assert_eq!(rng.fill(&mut output), Ok(3));
    assert_eq!(rng.fill(&mut output), Err(Errno::EAGAIN));
    rng.available = false;
    assert_eq!(rng.fill(&mut output), Err(Errno::ENODEV));
    rng.available = true;
    rng.provide(&[2; ENTROPY], SOFT_NS);
    assert_eq!(rng.needed(SOFT_NS), 0);
    assert_eq!(rng.fill(&mut output[..8]), Ok(8));
    rng.calls = HARD_CALLS;
    assert_eq!(rng.needed(SOFT_NS), ENTROPY);
    assert_eq!(rng.fill(&mut output), Err(Errno::EAGAIN));
}

#[test]
fn sha256_padding_and_split_updates() {
    use saeos_crypto::Sha256;

    for (message, digest) in [
        (&b""[..], "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"),
        (b"abc", "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"),
        (b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq",
         "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"),
        (b"abcdefghbcdefghicdefghijdefghijkefghijklfghijklmghijklmnhijklmnoijklmnopjklmnopqklmnopqrlmnopqrsmnopqrstnopqrstu",
         "cf5b16a778af8380036ce59e7b0492370b249b11e8f07a51afac45037afee9d1"),
    ] {
        // Exercise all possible boundaries, including a block filled by
        // completing an earlier partial update.
        for split in 0..=message.len() {
            let mut hash = Sha256::new();
            hash.update(&message[..split]);
            hash.update(&[]);
            hash.update(&message[split..]);
            assert_eq!(hash.finish().as_slice(), bytes(digest));
        }
    }
}

#[test]
fn hmac_sha256_rfc4231() {
    let mut key = [0; 32];
    key[..20].fill(0x0b);
    assert_eq!(
        saeos_crypto::hmac::hmac_sha256(&key, &[b"Hi ", b"There"]).as_slice(),
        bytes("b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7")
    );
}
