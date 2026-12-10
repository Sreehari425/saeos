//! Real ring-3 crypto and sysctl checks, including permission and memory faults.
use libsaeos::{Errno, Result, fs, process, raw, sysctl, thread};
use libsaeos_crypto::kernel::HashSession;
const ALL: &str = "sha256 hmac(sha256) sha512 rfc7539(chacha20,poly1305) gcm(aes)";
fn check() -> Result<()> {
    aead_checks()?;
    let mut hash = HashSession::sha256()?;
    hash.update(b"a")?;
    hash.update(b"")?;
    hash.update(b"bc")?;
    let mut expected = libsaeos_crypto::Sha256::new();
    expected.update(b"abc");
    assert_eq!(hash.finish()?.as_bytes(), expected.finish());
    assert_eq!(
        hash.finish()?.as_bytes(),
        libsaeos_crypto::Sha256::new().finish()
    );
    let mut hmac = HashSession::hmac_sha256(&[])?;
    hmac.update(b"message")?;
    assert_eq!(
        hmac.finish()?.as_bytes(),
        libsaeos_crypto::hmac::hmac_sha256(&[], &[b"message"])
    );
    let mut sha512 = HashSession::sha512()?;
    sha512.update(b"a")?;
    sha512.update(b"bc")?;
    assert_eq!(
        sha512.finish()?.as_bytes(),
        libsaeos_crypto::sha512::hash(&[b"abc"])
    );
    assert!(
        sysctl::keys()?
            .iter()
            .any(|key| key == "crypto.allowed_algorithms")
    );
    let discovery = fs::read_to_string("/proc/crypto")?;
    assert!(discovery.contains("sha256"));
    assert_eq!(
        sysctl::write("crypto.allowed_algorithms", "sha256 unknown"),
        Err(Errno::ENOENT)
    );
    assert_eq!(sysctl::read("crypto.allowed_algorithms")?.trim(), ALL);
    for (key, value) in [
        ("crypto.allowed_algorithms", "\u{a0}sha256"),
        ("crypto.allowed_algorithms", "sha256\u{2003}"),
        ("crypto.user_api_enabled", "\u{a0}0"),
        ("crypto.max_request_bytes", "1\u{2003}"),
    ] {
        let previous = sysctl::read(key)?;
        assert!(sysctl::write(key, value).is_err());
        assert_eq!(sysctl::read(key)?, previous);
    }
    let mut old = HashSession::sha256()?;
    old.update(b"pending")?;
    sysctl::write("crypto.allowed_algorithms", "sha512")?;
    assert!(matches!(HashSession::sha256(), Err(Errno::ENOENT)));
    assert!(matches!(old.finish(), Err(Errno::EACCES)));
    sysctl::write("crypto.allowed_algorithms", ALL)?;
    assert!(matches!(old.finish(), Err(Errno::EACCES)));
    let mut fresh = HashSession::sha256()?;
    let fd = fresh.fd();
    // A bad destination must preserve the result for retry.
    fresh.update(b"abc")?;
    assert_eq!(
        unsafe { raw::syscall3(raw::nr::READ, fd.into(), 0x7000_0000_0000, 32) },
        -14
    );
    let mut expected = libsaeos_crypto::Sha256::new();
    expected.update(b"abc");
    assert_eq!(fresh.finish()?.as_bytes(), expected.finish());
    sysctl::write("crypto.max_request_bytes", "1")?;
    assert_eq!(fresh.update(b"ab"), Err(Errno::EMSGSIZE));
    sysctl::write("crypto.max_request_bytes", "65536")?;
    let inherited = libsaeos::io::File::open_read_write("/proc/sys/crypto/user_api_enabled")?;
    match process::fork()? {
        process::Fork::Child => {
            process::set_uid(1000)?;
            assert_eq!(
                sysctl::write("crypto.user_api_enabled", "0"),
                Err(Errno::EACCES)
            );
            assert_eq!(raw::write(inherited.fd(), b"0"), -1);
            process::exit(0)
        }
        process::Fork::Parent(pid) => assert!(process::wait(Some(pid))?.1.success()),
    }
    fs::write("/test/crypto-sysctl.conf",b"# settings\ncrypto.max_request_bytes=2\nbroken\ncrypto.unknown=1\ncrypto.max_request_bytes=64\n")?;
    let mut errors = 0;
    assert_eq!(
        sysctl::load("/test/crypto-sysctl.conf", |_, _, _| errors += 1),
        Err(Errno::EINVAL)
    );
    assert_eq!(errors, 2);
    assert_eq!(sysctl::read("crypto.max_request_bytes")?.trim(), "64");
    assert_eq!(
        sysctl::load("/test/no-sysctl.conf", |_, _, _| {}),
        Err(Errno::ENOENT)
    );
    for (args, code) in [
        (&["sysctl", "-w", "crypto.max_request_bytes=65536"][..], 0),
        (&["sysctl", "-p", "/test/crypto-sysctl.conf"][..], 1),
        (&["sysctl", "crypto.max_request_bytes"][..], 0),
        (&["sysctl", "-a"][..], 0),
    ] {
        match process::fork()? {
            process::Fork::Child => {
                let error = process::exec_inherit("/bin/sysctl", args);
                libsaeos::eprintln!("crypto: exec sysctl: {error}");
                process::exit(1)
            }
            process::Fork::Parent(pid) => {
                assert_eq!(process::wait(Some(pid))?.1.code(), Some(code))
            }
        }
    }
    sysctl::write("crypto.max_request_bytes", "65536")?;
    let mut workers = alloc::vec::Vec::new();
    for _ in 0..4 {
        workers.push(thread::spawn(|| {
            for _ in 0..10 {
                let mut hash = HashSession::sha256().unwrap();
                hash.update(b"concurrent").unwrap();
                hash.finish().unwrap();
            }
        })?);
    }
    for worker in workers {
        worker.join();
    }
    sysctl::write("crypto.user_api_enabled", "0")?;
    assert!(matches!(HashSession::sha256(), Err(Errno::EAFNOSUPPORT)));
    sysctl::write("crypto.user_api_enabled", "1")?;
    assert!(matches!(fresh.finish(), Err(Errno::EACCES)));
    assert!(HashSession::sha256().is_ok());
    Ok(())
}
pub fn run(disabled: bool) -> i32 {
    if disabled {
        assert_eq!(unsafe { raw::syscall3(raw::nr::SOCKET, 38, 5, 0) }, -97);
        libsaeos::println!("usertest: crypto disabled PASS");
        return 0;
    }
    match check() {
        Ok(()) => {
            libsaeos::println!("usertest: crypto PASS");
            0
        }
        Err(error) => {
            libsaeos::eprintln!("usertest: crypto error {error}");
            1
        }
    }
}

fn aead_checks() -> Result<()> {
    use libsaeos_crypto::kernel::AeadSession;
    for aes in [false, true] {
        let mut session = if aes {
            AeadSession::aes128_gcm(&[1; 16])?
        } else {
            AeadSession::chacha20_poly1305(&[1; 32])?
        };
        let nonce = [9u8; 12];
        let aad = b"metadata";
        let plaintext = b"secret message";
        let mut encrypted = [0u8; 64];
        let count = session.seal(&nonce, aad, plaintext, &mut encrypted)?;
        assert_eq!(count, plaintext.len() + 16);
        let mut output = [0xa5; 64];
        let mut bad = encrypted;
        bad[count - 1] ^= 1;
        assert_eq!(
            session.open_record(&nonce, aad, &bad[..count], &mut output),
            Err(Errno::EBADMSG)
        );
        assert_eq!(output, [0xa5; 64]);
        assert_eq!(
            session.open_record(&nonce, aad, &encrypted[..count], &mut output)?,
            plaintext.len()
        );
        assert_eq!(&output[..plaintext.len()], plaintext);
        assert_eq!(
            session.seal(&[10; 12], aad, plaintext, &mut [0; 1]),
            Err(Errno::EMSGSIZE)
        );
        assert_eq!(
            session.open_record(&nonce, aad, &[0; 15], &mut output),
            Err(Errno::EINVAL)
        );
        // Real copy_from_user faults must not install a partial request.
        let header = [0u64, 0, 0, 0, 0x7000_0000_0000, 80, 0];
        assert_eq!(
            unsafe {
                raw::syscall3(
                    raw::nr::SENDMSG,
                    session.fd() as u64,
                    header.as_ptr() as u64,
                    0,
                )
            },
            -14
        );
        assert_eq!(session.seal(&[11; 12], &[], &[], &mut encrypted)?, 16);
        let name = if aes {
            "gcm(aes)"
        } else {
            "rfc7539(chacha20,poly1305)"
        };
        sysctl::write("crypto.allowed_algorithms", "sha256 hmac(sha256) sha512")?;
        assert_eq!(
            session.seal(&[12; 12], &[], &[], &mut encrypted),
            Err(Errno::EACCES)
        );
        sysctl::write("crypto.allowed_algorithms", ALL)?;
        assert_eq!(
            session.seal(&[12; 12], &[], &[], &mut encrypted),
            Err(Errno::EACCES)
        );
        assert!(fs::read_to_string("/proc/crypto")?.contains(name));
    }
    Ok(())
}
