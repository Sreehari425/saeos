// RFC 4231/5869 examples plus deterministic Python hashlib/hmac comparisons.
use saeos_crypto::{HmacSha256, Secret, Sha256, hkdf};
fn hex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}
#[test]
fn sha_padding_and_every_split() {
    let input: Vec<u8> = (0..0).map(|i| (i % 251) as u8).collect();
    let expected = hex("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
    for split in 0..=input.len() {
        let mut h = Sha256::new();
        h.update(&input[..split]);
        h.update(&[]);
        h.update(&input[split..]);
        assert_eq!(h.finish().as_slice(), expected);
    }
    let input: Vec<u8> = (0..1).map(|i| (i % 251) as u8).collect();
    let expected = hex("6e340b9cffb37a989ca544e6bb780a2c78901d3fb33738768511a30617afa01d");
    for split in 0..=input.len() {
        let mut h = Sha256::new();
        h.update(&input[..split]);
        h.update(&[]);
        h.update(&input[split..]);
        assert_eq!(h.finish().as_slice(), expected);
    }
    let input: Vec<u8> = (0..55).map(|i| (i % 251) as u8).collect();
    let expected = hex("463eb28e72f82e0a96c0a4cc53690c571281131f672aa229e0d45ae59b598b59");
    for split in 0..=input.len() {
        let mut h = Sha256::new();
        h.update(&input[..split]);
        h.update(&[]);
        h.update(&input[split..]);
        assert_eq!(h.finish().as_slice(), expected);
    }
    let input: Vec<u8> = (0..56).map(|i| (i % 251) as u8).collect();
    let expected = hex("da2ae4d6b36748f2a318f23e7ab1dfdf45acdc9d049bd80e59de82a60895f562");
    for split in 0..=input.len() {
        let mut h = Sha256::new();
        h.update(&input[..split]);
        h.update(&[]);
        h.update(&input[split..]);
        assert_eq!(h.finish().as_slice(), expected);
    }
    let input: Vec<u8> = (0..63).map(|i| (i % 251) as u8).collect();
    let expected = hex("29af2686fd53374a36b0846694cc342177e428d1647515f078784d69cdb9e488");
    for split in 0..=input.len() {
        let mut h = Sha256::new();
        h.update(&input[..split]);
        h.update(&[]);
        h.update(&input[split..]);
        assert_eq!(h.finish().as_slice(), expected);
    }
    let input: Vec<u8> = (0..64).map(|i| (i % 251) as u8).collect();
    let expected = hex("fdeab9acf3710362bd2658cdc9a29e8f9c757fcf9811603a8c447cd1d9151108");
    for split in 0..=input.len() {
        let mut h = Sha256::new();
        h.update(&input[..split]);
        h.update(&[]);
        h.update(&input[split..]);
        assert_eq!(h.finish().as_slice(), expected);
    }
    let input: Vec<u8> = (0..65).map(|i| (i % 251) as u8).collect();
    let expected = hex("4bfd2c8b6f1eec7a2afeb48b934ee4b2694182027e6d0fc075074f2fabb31781");
    for split in 0..=input.len() {
        let mut h = Sha256::new();
        h.update(&input[..split]);
        h.update(&[]);
        h.update(&input[split..]);
        assert_eq!(h.finish().as_slice(), expected);
    }
    let input: Vec<u8> = (0..119).map(|i| (i % 251) as u8).collect();
    let expected = hex("da18797ed7c3a777f0847f429724a2d8cd5138e6ed2895c3fa1a6d39d18f7ec6");
    for split in 0..=input.len() {
        let mut h = Sha256::new();
        h.update(&input[..split]);
        h.update(&[]);
        h.update(&input[split..]);
        assert_eq!(h.finish().as_slice(), expected);
    }
    let input: Vec<u8> = (0..120).map(|i| (i % 251) as u8).collect();
    let expected = hex("f52b23db1fbb6ded89ef42a23ce0c8922c45f25c50b568a93bf1c075420bbb7c");
    for split in 0..=input.len() {
        let mut h = Sha256::new();
        h.update(&input[..split]);
        h.update(&[]);
        h.update(&input[split..]);
        assert_eq!(h.finish().as_slice(), expected);
    }
    let input: Vec<u8> = (0..127).map(|i| (i % 251) as u8).collect();
    let expected = hex("92ca0fa6651ee2f97b884b7246a562fa71250fedefe5ebf270d31c546bfea976");
    for split in 0..=input.len() {
        let mut h = Sha256::new();
        h.update(&input[..split]);
        h.update(&[]);
        h.update(&input[split..]);
        assert_eq!(h.finish().as_slice(), expected);
    }
    let input: Vec<u8> = (0..128).map(|i| (i % 251) as u8).collect();
    let expected = hex("471fb943aa23c511f6f72f8d1652d9c880cfa392ad80503120547703e56a2be5");
    for split in 0..=input.len() {
        let mut h = Sha256::new();
        h.update(&input[..split]);
        h.update(&[]);
        h.update(&input[split..]);
        assert_eq!(h.finish().as_slice(), expected);
    }
    let input: Vec<u8> = (0..129).map(|i| (i % 251) as u8).collect();
    let expected = hex("5099c6a56203f9687f7d33f4bfdf576d31dc91f6b695ecea38b2770c87631135");
    for split in 0..=input.len() {
        let mut h = Sha256::new();
        h.update(&input[..split]);
        h.update(&[]);
        h.update(&input[split..]);
        assert_eq!(h.finish().as_slice(), expected);
    }
    let input: Vec<u8> = (0..1024).map(|i| (i % 251) as u8).collect();
    let expected = hex("2bce1ba628720664be4b9fdd77aae0678e5f0f3f02fc6ff641ec879094f6a404");
    for split in 0..=input.len() {
        let mut h = Sha256::new();
        h.update(&input[..split]);
        h.update(&[]);
        h.update(&input[split..]);
        assert_eq!(h.finish().as_slice(), expected);
    }
}
#[test]
fn hmac_key_boundaries_and_bad_tags() {
    let key: Vec<u8> = (0..0).map(|i| (i % 251) as u8).collect();
    let expected: [u8; 32] =
        hex("e48411262715c8370cd5e7bf8e82bef53bd53712d007f3429351843b77c7bb9b")
            .try_into()
            .unwrap();
    let mut mac = HmacSha256::new(&key);
    mac.update(b"Hi ");
    mac.update(b"There");
    assert_eq!(mac.finish(), expected);
    for i in 0..32 {
        let mut bad = expected;
        bad[i] ^= 1;
        let mut mac = HmacSha256::new(&key);
        mac.update(b"Hi There");
        assert!(mac.verify(&bad).is_err());
    }
    let key: Vec<u8> = (0..1).map(|i| (i % 251) as u8).collect();
    let expected: [u8; 32] =
        hex("e48411262715c8370cd5e7bf8e82bef53bd53712d007f3429351843b77c7bb9b")
            .try_into()
            .unwrap();
    let mut mac = HmacSha256::new(&key);
    mac.update(b"Hi ");
    mac.update(b"There");
    assert_eq!(mac.finish(), expected);
    for i in 0..32 {
        let mut bad = expected;
        bad[i] ^= 1;
        let mut mac = HmacSha256::new(&key);
        mac.update(b"Hi There");
        assert!(mac.verify(&bad).is_err());
    }
    let key: Vec<u8> = (0..32).map(|i| (i % 251) as u8).collect();
    let expected: [u8; 32] =
        hex("278639ec02309d3afded1b273f1349ba63b9089c12476d716bee3ecc94673e9e")
            .try_into()
            .unwrap();
    let mut mac = HmacSha256::new(&key);
    mac.update(b"Hi ");
    mac.update(b"There");
    assert_eq!(mac.finish(), expected);
    for i in 0..32 {
        let mut bad = expected;
        bad[i] ^= 1;
        let mut mac = HmacSha256::new(&key);
        mac.update(b"Hi There");
        assert!(mac.verify(&bad).is_err());
    }
    let key: Vec<u8> = (0..63).map(|i| (i % 251) as u8).collect();
    let expected: [u8; 32] =
        hex("15114f286583a744e650a1fdd62905278d781940e887564ac877bb7ebfa6e58f")
            .try_into()
            .unwrap();
    let mut mac = HmacSha256::new(&key);
    mac.update(b"Hi ");
    mac.update(b"There");
    assert_eq!(mac.finish(), expected);
    for i in 0..32 {
        let mut bad = expected;
        bad[i] ^= 1;
        let mut mac = HmacSha256::new(&key);
        mac.update(b"Hi There");
        assert!(mac.verify(&bad).is_err());
    }
    let key: Vec<u8> = (0..64).map(|i| (i % 251) as u8).collect();
    let expected: [u8; 32] =
        hex("e311769a0a9a3af1ad9da74c1933bab5ac0aa48367b55ab6ec995508bdab1db6")
            .try_into()
            .unwrap();
    let mut mac = HmacSha256::new(&key);
    mac.update(b"Hi ");
    mac.update(b"There");
    assert_eq!(mac.finish(), expected);
    for i in 0..32 {
        let mut bad = expected;
        bad[i] ^= 1;
        let mut mac = HmacSha256::new(&key);
        mac.update(b"Hi There");
        assert!(mac.verify(&bad).is_err());
    }
    let key: Vec<u8> = (0..65).map(|i| (i % 251) as u8).collect();
    let expected: [u8; 32] =
        hex("6cae1509765ef078ace5069de97213ef2c56a78d522d68d8addc5007740e964b")
            .try_into()
            .unwrap();
    let mut mac = HmacSha256::new(&key);
    mac.update(b"Hi ");
    mac.update(b"There");
    assert_eq!(mac.finish(), expected);
    for i in 0..32 {
        let mut bad = expected;
        bad[i] ^= 1;
        let mut mac = HmacSha256::new(&key);
        mac.update(b"Hi There");
        assert!(mac.verify(&bad).is_err());
    }
    let key: Vec<u8> = (0..131).map(|i| (i % 251) as u8).collect();
    let expected: [u8; 32] =
        hex("d867fc50a9c993dc0b0a2e94a62e509c4bb54c29d719c2f2f110cb7c441659d9")
            .try_into()
            .unwrap();
    let mut mac = HmacSha256::new(&key);
    mac.update(b"Hi ");
    mac.update(b"There");
    assert_eq!(mac.finish(), expected);
    for i in 0..32 {
        let mut bad = expected;
        bad[i] ^= 1;
        let mut mac = HmacSha256::new(&key);
        mac.update(b"Hi There");
        assert!(mac.verify(&bad).is_err());
    }
}
#[test]
fn hkdf_rfc5869_and_bounds() {
    let input = [0x0b; 22];
    let salt = hex("000102030405060708090a0b0c");
    let prk = hkdf::extract(&salt, &input);
    assert_eq!(
        prk.as_bytes().as_slice(),
        hex("077709362c2e32df0ddc3f0dc47bba6390b6c73bb50f9c3122ec844ad7c2b3e5")
    );
    let info = hex("f0f1f2f3f4f5f6f7f8f9");
    let mut out = [0; 42];
    hkdf::expand(&prk, &[&info[..3], &[], &info[3..]], &mut out).unwrap();
    assert_eq!(
        out.as_slice(),
        hex("3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf34007208d5b887185865")
    );
    hkdf::expand(&prk, &[], &mut []).unwrap();
    let mut max = vec![0; hkdf::MAX_OUTPUT];
    hkdf::expand(&prk, &[], &mut max).unwrap();
    let mut too_long = vec![0xa5; hkdf::MAX_OUTPUT + 1];
    assert!(hkdf::expand(&prk, &[], &mut too_long).is_err());
    assert!(too_long.iter().all(|&b| b == 0xa5));
    let empty = hkdf::extract(&[], &input);
    let zeros = hkdf::extract(&[0; 32], &input);
    assert_eq!(empty.as_bytes(), zeros.as_bytes());
}
#[test]
fn secret_access_and_wiping() {
    let mut secret = Secret::new([0xa5; 32]);
    saeos_crypto::wipe(secret.as_mut_bytes());
    assert_eq!(secret.as_bytes(), &[0; 32]);
    assert!(saeos_crypto::equal(&[], &[]));
    assert!(!saeos_crypto::equal(&[1], &[]));
    assert!(!saeos_crypto::equal(&[1], &[0]));
}

#[test]
fn sha512_padding_and_every_split() {
    let input: Vec<u8> = (0..0).map(|i| (i % 251) as u8).collect();
    let expected = hex(
        "cf83e1357eefb8bdf1542850d66d8007d620e4050b5715dc83f4a921d36ce9ce47d0d13c5d85f2b0ff8318d2877eec2f63b931bd47417a81a538327af927da3e",
    );
    for split in 0..=input.len() {
        let mut h = saeos_crypto::sha512::Sha512::new();
        h.update(&input[..split]);
        h.update(&[]);
        h.update(&input[split..]);
        assert_eq!(h.finish().as_slice(), expected);
    }
    let input: Vec<u8> = (0..1).map(|i| (i % 251) as u8).collect();
    let expected = hex(
        "b8244d028981d693af7b456af8efa4cad63d282e19ff14942c246e50d9351d22704a802a71c3580b6370de4ceb293c324a8423342557d4e5c38438f0e36910ee",
    );
    for split in 0..=input.len() {
        let mut h = saeos_crypto::sha512::Sha512::new();
        h.update(&input[..split]);
        h.update(&[]);
        h.update(&input[split..]);
        assert_eq!(h.finish().as_slice(), expected);
    }
    let input: Vec<u8> = (0..111).map(|i| (i % 251) as u8).collect();
    let expected = hex(
        "a1a111449b198d9b1f538bad7f3fc1022b3a5b1a5e90a0bc860de8512746cbc31599e6c834de3a3235327af0b51ff57bf7acf1974a73014d9c3953812edc7c8d",
    );
    for split in 0..=input.len() {
        let mut h = saeos_crypto::sha512::Sha512::new();
        h.update(&input[..split]);
        h.update(&[]);
        h.update(&input[split..]);
        assert_eq!(h.finish().as_slice(), expected);
    }
    let input: Vec<u8> = (0..112).map(|i| (i % 251) as u8).collect();
    let expected = hex(
        "c5fbd731d19d2ae1180f001be72c2c1aaba1d7b094b3748880e24593b8e117a750e11c1bd867cc2f96dace8c8b74abd2d5c4f236be444e77d30d1916174070b9",
    );
    for split in 0..=input.len() {
        let mut h = saeos_crypto::sha512::Sha512::new();
        h.update(&input[..split]);
        h.update(&[]);
        h.update(&input[split..]);
        assert_eq!(h.finish().as_slice(), expected);
    }
    let input: Vec<u8> = (0..127).map(|i| (i % 251) as u8).collect();
    let expected = hex(
        "eab89674feaa34e27aebeeff3c0a4d70070bb872d5e9f186cf1dbbdee517b6e35724d629ff025a5b07185e911ada7e3c8acf830aa0e4f71777bd2d44f504f7f0",
    );
    for split in 0..=input.len() {
        let mut h = saeos_crypto::sha512::Sha512::new();
        h.update(&input[..split]);
        h.update(&[]);
        h.update(&input[split..]);
        assert_eq!(h.finish().as_slice(), expected);
    }
    let input: Vec<u8> = (0..128).map(|i| (i % 251) as u8).collect();
    let expected = hex(
        "1dffd5e3adb71d45d2245939665521ae001a317a03720a45732ba1900ca3b8351fc5c9b4ca513eba6f80bc7b1d1fdad4abd13491cb824d61b08d8c0e1561b3f7",
    );
    for split in 0..=input.len() {
        let mut h = saeos_crypto::sha512::Sha512::new();
        h.update(&input[..split]);
        h.update(&[]);
        h.update(&input[split..]);
        assert_eq!(h.finish().as_slice(), expected);
    }
    let input: Vec<u8> = (0..129).map(|i| (i % 251) as u8).collect();
    let expected = hex(
        "1d9da57fbbdab09afb3506ab2d223d06109d65c1c8ad197f50138f714bc4c3f2fe5787922639c680acad1c651f955990425954ce2cba0c5cc83f2667d878eb0f",
    );
    for split in 0..=input.len() {
        let mut h = saeos_crypto::sha512::Sha512::new();
        h.update(&input[..split]);
        h.update(&[]);
        h.update(&input[split..]);
        assert_eq!(h.finish().as_slice(), expected);
    }
    let input: Vec<u8> = (0..255).map(|i| (i % 251) as u8).collect();
    let expected = hex(
        "e9746a5516961da1fdc8e6c59350cd147b7d80c120cc7ed621399faeb2462c28f34217a13009a8e6a721f538356db9a9b64d9a5412e0fd07d24cac1315d95548",
    );
    for split in 0..=input.len() {
        let mut h = saeos_crypto::sha512::Sha512::new();
        h.update(&input[..split]);
        h.update(&[]);
        h.update(&input[split..]);
        assert_eq!(h.finish().as_slice(), expected);
    }
    let input: Vec<u8> = (0..256).map(|i| (i % 251) as u8).collect();
    let expected = hex(
        "7ff1cd1e9773a4b7ba1f40e642db0d879bd5f6cc151a7d3401a0bc7778b8270c108b530fb195f2383f4cec8cf05778e6af4db56811673371674cec1524488f83",
    );
    for split in 0..=input.len() {
        let mut h = saeos_crypto::sha512::Sha512::new();
        h.update(&input[..split]);
        h.update(&[]);
        h.update(&input[split..]);
        assert_eq!(h.finish().as_slice(), expected);
    }
    let input: Vec<u8> = (0..257).map(|i| (i % 251) as u8).collect();
    let expected = hex(
        "9fc68cce815c180c9188fad684397a7e9b423b3dadc3a6d3db74538eaec0c63393df5c79983dd62d137bdde627d9b80afa5fa26a976ed9cdca348c2257d9102b",
    );
    for split in 0..=input.len() {
        let mut h = saeos_crypto::sha512::Sha512::new();
        h.update(&input[..split]);
        h.update(&[]);
        h.update(&input[split..]);
        assert_eq!(h.finish().as_slice(), expected);
    }
}
