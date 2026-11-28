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

// CAVP drbgtestvectors.zip, HMAC_DRBG.rsp, SHA-256, COUNT = 0.
#[test]
fn nist_no_reseed() {
    known_answer(
        concat!(
            "ca851911349384bffe89de1cbdc46e6831e44d34a4fb935ee285dd14b71a7488",
            "659ba96c601dc69fc902940805ec0ca8"
        ),
        None,
        concat!(
            "e528e9abf2dece54d47c7e75e5fe302149f817ea9fb4bee6f4199697d04d5b89",
            "d54fbb978a15b5c443c9ec21036d2460b6f73ebad0dc2aba6e624abf07745bc1",
            "07694bb7547bb0995f70de25d6b29e2d3011bb19d27676c07162c8b5ccde0668",
            "961df86803482cb37ed6d5c0bb8d50cf1f50d476aa0458bdaba806f48be9dcb8"
        ),
    );
}

#[test]
fn nist_reseed() {
    known_answer(
        concat!(
            "06032cd5eed33f39265f49ecb142c511da9aff2af71203bffaf34a9ca5bd9c0d",
            "0e66f71edc43e42a45ad3c6fc6cdc4df"
        ),
        Some("01920a4e669ed3a85ae8a33b35a74ad7fb2a6bb4cf395ce00334a9c9a5a5d552"),
        concat!(
            "76fc79fe9b50beccc991a11b5635783a83536add03c157fb30645e611c2898bb",
            "2b1bc215000209208cd506cb28da2a51bdb03826aaf2bd2335d576d519160842",
            "e7158ad0949d1a9ec3e66ea1b1a064b005de914eac2e9d4f2d72a8616a802254",
            "22918250ff66a41bd2f864a6a38cc5b6499dc43f7f2bd09e1e0f8f5885935124"
        ),
    );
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
    use super::sha256::Sha256;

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
        super::sha256::hmac(&key, &[b"Hi ", b"There"]).as_slice(),
        bytes("b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7")
    );
}
