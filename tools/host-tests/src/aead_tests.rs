//! AEAD policy/session/ABI tests against the production implementation.
use crate::crypto::{
    Service,
    policy::Algorithm,
    socket::{Buffer, Parameters, Socket},
};
use crate::fs::Errno;
use crate::fs::inode::Inode;
use crate::fs::procfs::ProcFs;
use crate::syscall::Context;
use crate::syscall::numbers::*;
use crate::syscall_tests::{BASE, World};
use crate::uaccess::UserMemory;
use std::{cell::Cell, sync::Arc};
const NAMES: [&str; 2] = ["rfc7539(chacha20,poly1305)", "gcm(aes)"];
fn key(index: usize) -> Vec<u8> {
    vec![1; if index == 0 { 32 } else { 16 }]
}
fn endpoint(s: &Arc<Service>, index: usize) -> Arc<Socket> {
    let p = Socket::new(s.clone()).unwrap();
    p.bind("aead", NAMES[index]).unwrap();
    p.set_key(&key(index)).unwrap();
    p.set_authsize(16).unwrap();
    p.accept(Ok).unwrap()
}
fn params(assoc: usize, encrypt: bool) -> Parameters {
    Parameters {
        nonce: [7; 12],
        assoc,
        encrypt,
    }
}
fn input(s: &Arc<Service>, data: &[u8]) -> Buffer {
    let mut b = Buffer::new(s, data.len()).unwrap();
    b.bytes.copy_from_slice(data);
    b
}
fn receive(socket: &Socket) -> Vec<u8> {
    socket.receive_aead(usize::MAX, |b| Ok(b.to_vec())).unwrap()
}
fn sealed(index: usize, aad: &[u8], plaintext: &[u8]) -> Vec<u8> {
    let mut data = plaintext.to_vec();
    let tag = if index == 0 {
        saeos_crypto::aead::ChaCha20Poly1305::new(&[1; 32]).seal_in_place(&[7; 12], aad, &mut data)
    } else {
        saeos_crypto::aead::Aes128Gcm::new(&[1; 16]).seal_in_place(&[7; 12], aad, &mut data)
    }
    .unwrap();
    let mut output = aad.to_vec();
    output.extend_from_slice(&data);
    output.extend_from_slice(&tag);
    output
}
fn fixture() -> (World, Arc<Service>) {
    let w = World::new();
    let s = Arc::new(Service::default());
    w.vfs.mkdir("/proc").unwrap();
    w.vfs
        .mount("/proc", ProcFs::with_entries(s.proc_entries()))
        .unwrap();
    (w, s)
}
fn parent(w: &World, s: &Arc<Service>, index: usize) -> u64 {
    let ctx = Context {
        memory: &w.memory,
        vfs: &w.vfs,
        files: &w.files,
        process: &w.process,
    };
    let fd = crate::syscall::crypto::socket_with_service(&ctx, 5 | 0x800 | 0x80000, 0, s.clone())
        .unwrap();
    let mut address = [0u8; 88];
    address[..2].copy_from_slice(&38u16.to_le_bytes());
    address[2..6].copy_from_slice(b"aead");
    address[24..24 + NAMES[index].len()].copy_from_slice(NAMES[index].as_bytes());
    let ptr = w.put(0, &address);
    assert_eq!(w.call(BIND, &[fd, ptr, 88]), 0);
    fd
}
fn child(w: &World, s: &Arc<Service>, index: usize) -> u64 {
    let fd = parent(w, s, index);
    let key = key(index);
    let ptr = w.put(128, &key);
    assert_eq!(w.call(SETSOCKOPT, &[fd, 279, 1, ptr, key.len() as u64]), 0);
    assert_eq!(w.call(SETSOCKOPT, &[fd, 279, 5, u64::MAX, 16]), 0); // optval is not dereferenced
    let result = w.call(ACCEPT4, &[fd, 0, 0, 0x80000 | 0x800]);
    assert!(result >= 0);
    w.call(CLOSE, &[fd]);
    result as u64
}
fn controls(assoc: usize, encrypt: bool) -> Vec<u8> {
    let mut b = vec![0; 80];
    for (offset, len, kind) in [(0, 20u64, 3u32), (24, 32, 2), (56, 20, 4)] {
        b[offset..offset + 8].copy_from_slice(&len.to_le_bytes());
        b[offset + 8..offset + 12].copy_from_slice(&279u32.to_le_bytes());
        b[offset + 12..offset + 16].copy_from_slice(&kind.to_le_bytes());
    }
    b[16..20].copy_from_slice(&u32::from(encrypt).to_le_bytes());
    b[40..44].copy_from_slice(&12u32.to_le_bytes());
    b[44..56].fill(7);
    b[72..76].copy_from_slice(&(assoc as u32).to_le_bytes());
    b
}
fn message(w: &World, parts: &[(u64, usize)], control: &[u8]) -> u64 {
    let mut iov = Vec::new();
    for (ptr, len) in parts {
        iov.extend_from_slice(&ptr.to_le_bytes());
        iov.extend_from_slice(&(*len as u64).to_le_bytes());
    }
    let iov = w.put(512, &iov);
    let ctl = w.put(768, control);
    let mut header = [0u8; 56];
    header[16..24].copy_from_slice(&iov.to_le_bytes());
    header[24..32].copy_from_slice(&(parts.len() as u64).to_le_bytes());
    header[32..40].copy_from_slice(&ctl.to_le_bytes());
    header[40..48].copy_from_slice(&(control.len() as u64).to_le_bytes());
    w.put(256, &header)
}
fn submit(w: &World, fd: u64, data: &[u8], assoc: usize, encrypt: bool) -> i64 {
    let ptr = w.put(2048, data);
    let h = message(w, &[(ptr, data.len())], &controls(assoc, encrypt));
    w.call(SENDMSG, &[fd, h, 0])
}
#[test]
fn aead_empty_partial_blocks_aad_echo_and_session_reuse() {
    let s = Arc::new(Service::default());
    for index in 0..2 {
        let socket = endpoint(&s, index);
        for len in [0, 1, 15, 16, 17, 63, 64, 65, 128] {
            for aad in [&b""[..], &b"metadata"[..]] {
                let plaintext = vec![0x5a; len];
                let mut bytes = aad.to_vec();
                bytes.extend_from_slice(&plaintext);
                assert_eq!(
                    socket.send_aead(params(aad.len(), true), input(&s, &bytes)),
                    Ok(bytes.len())
                );
                assert_eq!(socket.poll_events(), crate::fs::readiness::POLLIN);
                let encrypted = receive(&socket);
                assert_eq!(encrypted, sealed(index, aad, &plaintext));
                socket
                    .send_aead(params(aad.len(), false), input(&s, &encrypted))
                    .unwrap();
                assert_eq!(receive(&socket), bytes);
                assert_eq!(socket.poll_events(), crate::fs::readiness::POLLOUT);
                assert_eq!(socket.receive_aead(0, |_| Ok(())), Err(Errno::EAGAIN));
            }
        }
        drop(socket);
        assert_eq!(s.usage(), (0, 0));
    }
}
#[test]
fn aead_short_receives_and_copy_failure_retain_full_record() {
    let s = Arc::new(Service::default());
    for index in 0..2 {
        let socket = endpoint(&s, index);
        for encrypt in [true, false] {
            let data = if encrypt {
                b"aadplaintext".to_vec()
            } else {
                sealed(index, b"aad", b"plaintext")
            };
            let expected = if encrypt {
                sealed(index, b"aad", b"plaintext")
            } else {
                b"aadplaintext".to_vec()
            };
            socket
                .send_aead(params(3, encrypt), input(&s, &data))
                .unwrap();
            let usage = s.usage();
            assert_eq!(
                socket.send_aead(params(0, true), input(&s, &[])),
                Err(Errno::EBUSY)
            );
            assert_eq!(s.usage(), usage);
            assert_eq!(
                socket.receive_aead(expected.len() - 1, |_| Ok(())),
                Err(Errno::EMSGSIZE)
            );
            assert_eq!(s.usage(), usage);
            assert_eq!(
                socket.receive_aead(expected.len(), |_| Err::<(), _>(Errno::EFAULT)),
                Err(Errno::EFAULT)
            );
            // An additional failed copy must not encrypt/decrypt the cached result again.
            assert_eq!(
                socket.receive_aead(expected.len(), |b| {
                    assert_eq!(b, expected);
                    Err::<(), _>(Errno::EFAULT)
                }),
                Err(Errno::EFAULT)
            );
            assert_eq!(receive(&socket), expected);
        }
    }
}
#[test]
fn aead_authentication_failure_never_invokes_output_and_consumes_request() {
    let s = Arc::new(Service::default());
    for index in 0..2 {
        for component in 0..5 {
            let socket = endpoint(&s, index);
            let mut data = sealed(index, b"aad", b"plaintext");
            let mut metadata = params(3, false);
            match component {
                0 => data[0] ^= 1,
                1 => data[3] ^= 1,
                2 => *data.last_mut().unwrap() ^= 1,
                3 => metadata.nonce[0] ^= 1,
                _ => {
                    data = if index == 0 {
                        let mut d = b"plaintext".to_vec();
                        let tag = saeos_crypto::aead::ChaCha20Poly1305::new(&[2; 32])
                            .seal_in_place(&[7; 12], b"aad", &mut d)
                            .unwrap();
                        [&b"aad"[..], &d, &tag].concat()
                    } else {
                        let mut d = b"plaintext".to_vec();
                        let tag = saeos_crypto::aead::Aes128Gcm::new(&[2; 16])
                            .seal_in_place(&[7; 12], b"aad", &mut d)
                            .unwrap();
                        [&b"aad"[..], &d, &tag].concat()
                    };
                }
            }
            let before = s.usage();
            socket.send_aead(metadata, input(&s, &data)).unwrap();
            let called = Cell::new(false);
            assert_eq!(
                socket.receive_aead(128, |_| {
                    called.set(true);
                    Ok(())
                }),
                Err(Errno::EBADMSG)
            );
            assert!(!called.get());
            assert_eq!(s.usage(), before);
            assert_eq!(socket.receive_aead(128, |_| Ok(())), Err(Errno::EAGAIN));
        }
    }
}
#[test]
fn aead_key_tag_and_malformed_length_checks_are_transactional() {
    let s = Arc::new(Service::default());
    for (index, name) in NAMES.iter().enumerate() {
        let parent = Socket::new(s.clone()).unwrap();
        parent.bind("aead", name).unwrap();
        assert!(matches!(parent.accept(Ok), Err(Errno::ENOKEY)));
        for size in [0, 1, 15, 17, 24, 31, 32, 33, 4096] {
            if size == key(index).len() {
                continue;
            }
            assert_eq!(parent.set_key(&vec![0; size]), Err(Errno::EINVAL));
        }
        for size in [0, 1, 8, 12, 15, 17, 32, usize::MAX] {
            assert_eq!(parent.set_authsize(size), Err(Errno::EINVAL));
        }
        parent.set_key(&key(index)).unwrap();
        parent.set_authsize(16).unwrap();
        let socket = parent.accept(Ok).unwrap();
        assert_eq!(parent.set_authsize(16), Err(Errno::EBUSY));
        assert_eq!(parent.set_key(&key(index)), Err(Errno::EBUSY));
        assert_eq!(socket.set_authsize(16), Err(Errno::EOPNOTSUPP));
        let old = s.usage();
        for (assoc, encrypt, data) in [
            (1, true, &[][..]),
            (usize::MAX, true, &[][..]),
            (0, false, &[0; 15][..]),
            (1, false, &[0; 16][..]),
        ] {
            assert_eq!(
                socket.send_aead(params(assoc, encrypt), input(&s, data)),
                Err(Errno::EINVAL)
            );
            assert_eq!(s.usage(), old);
        }
        let source = input(&s, b"abc");
        s.fail_next_allocation();
        assert_eq!(
            socket.send_aead(params(0, true), source),
            Err(Errno::ENOMEM)
        );
        assert_eq!(s.usage(), old);
        socket
            .send_aead(params(0, true), input(&s, b"abc"))
            .unwrap();
        assert_eq!(receive(&socket), sealed(index, &[], b"abc"));
    }
}
#[test]
fn aead_runtime_policy_revokes_queued_and_computed_results() {
    for (index, name) in NAMES.iter().enumerate() {
        for computed in [false, true] {
            let s = Arc::new(Service::default());
            let socket = endpoint(&s, index);
            socket
                .send_aead(params(0, true), input(&s, b"payload"))
                .unwrap();
            if computed {
                assert_eq!(
                    socket.receive_aead(128, |_| Err::<(), _>(Errno::EFAULT)),
                    Err(Errno::EFAULT)
                );
            }
            s.update("allowed_algorithms", b"sha256").unwrap();
            let p = Socket::new(s.clone()).unwrap();
            assert_eq!(p.bind("aead", name), Err(Errno::ENOENT));
            s.update("allowed_algorithms", name.as_bytes()).unwrap();
            assert_eq!(socket.receive_aead(128, |_| Ok(())), Err(Errno::EACCES));
            assert!(endpoint(&s, index).allowed());
            drop(socket);
        }
    }
    let s = Arc::new(Service::default());
    let text = String::from_utf8(s.discovery()).unwrap();
    for name in NAMES {
        assert!(text.contains(name));
    }
    assert!(text.contains("type: aead"));
    assert!(text.contains("ivsize: 12"));
    assert!(text.contains("authsize: 16"));
    assert_eq!(Algorithm::lookup("gcm(aes)").unwrap().key_size(), Some(16));
}
#[test]
fn aead_syscall_abi_echoes_aad_and_authenticates_before_writing() {
    for index in 0..2 {
        let (w, s) = fixture();
        let fd = child(&w, &s, index);
        let data = b"aadplaintext";
        assert_eq!(submit(&w, fd, data, 3, true), data.len() as i64);
        let expected = sealed(index, b"aad", b"plaintext");
        assert_eq!(
            w.call(READ, &[fd, BASE + 4096, (expected.len() - 1) as u64]),
            -90
        );
        assert_eq!(
            w.call(READ, &[fd, BASE + 4096, expected.len() as u64]),
            expected.len() as i64
        );
        assert_eq!(w.user(4096, expected.len()), expected);
        let mut bad = expected.clone();
        *bad.last_mut().unwrap() ^= 1;
        assert_eq!(submit(&w, fd, &bad, 3, false), bad.len() as i64);
        w.put(4096, &[0xa5; 64]);
        let header = message(&w, &[(BASE + 4096, 64)], &[]);
        assert_eq!(w.call(RECVMSG, &[fd, header, 0]), -74);
        assert_eq!(w.user(4096, 64), [0xa5; 64]);
        assert_eq!(submit(&w, fd, &expected, 3, false), expected.len() as i64);
        let header = message(&w, &[(BASE + 4096, 4), (BASE + 5000, 8)], &[]);
        assert_eq!(w.call(RECVMSG, &[fd, header, 0]), 12);
        let mut result = w.user(4096, 4);
        result.extend_from_slice(&w.user(5000, 8));
        assert_eq!(result, data);
        assert_eq!(w.user(304, 4), [0; 4]);
        assert_eq!(w.call(WRITE, &[fd, BASE, 0]), -95);
        assert_eq!(w.call(READ, &[fd, BASE, 0]), -11);
        w.call(CLOSE, &[fd]);
        assert_eq!(s.usage(), (0, 0));
    }
}
#[test]
fn aead_syscall_all_receive_copy_faults_preserve_cached_output() {
    struct Fault<'a> {
        memory: &'a crate::fake_user::FakeUser,
        fail: Cell<Option<u64>>,
    }
    impl UserMemory for Fault<'_> {
        fn read(&self, p: u64, b: &mut [u8]) -> Result<(), Errno> {
            self.memory.read(p, b)
        }
        fn write(&self, p: u64, b: &[u8]) -> Result<(), Errno> {
            if self.fail.get() == Some(p) {
                self.fail.set(None);
                Err(Errno::EFAULT)
            } else {
                self.memory.write(p, b)
            }
        }
    }
    for index in 0..2 {
        for encrypt in [true, false] {
            for address in [BASE + 4096, BASE + 5000, BASE + 296, BASE + 304] {
                let (w, s) = fixture();
                let fd = child(&w, &s, index);
                let data = if encrypt {
                    b"aadplaintext".to_vec()
                } else {
                    sealed(index, b"aad", b"plaintext")
                };
                let expected = if encrypt {
                    sealed(index, b"aad", b"plaintext")
                } else {
                    b"aadplaintext".to_vec()
                };
                assert_eq!(submit(&w, fd, &data, 3, encrypt), data.len() as i64);
                let header = message(
                    &w,
                    &[(BASE + 4096, 4), (BASE + 5000, expected.len() - 4)],
                    &[],
                );
                let memory = Fault {
                    memory: &w.memory,
                    fail: Cell::new(Some(address)),
                };
                let ctx = Context {
                    memory: &memory,
                    files: &w.files,
                    vfs: &w.vfs,
                    process: &w.process,
                };
                assert_eq!(
                    crate::syscall::crypto::recvmsg(&ctx, fd, header, 0),
                    Err(Errno::EFAULT)
                );
                assert_eq!(
                    crate::syscall::crypto::recvmsg(&ctx, fd, header, 0),
                    Ok(expected.len() as u64)
                );
                let mut actual = w.user(4096, 4);
                actual.extend_from_slice(&w.user(5000, expected.len() - 4));
                assert_eq!(actual, expected);
            }
        }
    }
}
#[test]
fn aead_ancillary_missing_duplicate_truncated_and_unknown_records() {
    use crate::syscall::crypto::parse_parameters as parse;
    let valid = controls(3, true);
    let parsed = parse(&valid).unwrap();
    assert_eq!(parsed.nonce, [7; 12]);
    assert_eq!(parsed.assoc, 3);
    assert!(parsed.encrypt);
    assert!(parse(&valid[..76]).is_ok());
    for len in 0..76 {
        assert!(parse(&valid[..len]).is_err(), "{len}");
    }
    for len in [0, 1, 15, 19, 21, u64::MAX] {
        let mut bad = valid.clone();
        bad[..8].copy_from_slice(&len.to_le_bytes());
        assert!(parse(&bad).is_err());
    }
    for len in [0, 8, 11, 13, 16] {
        let mut bad = valid.clone();
        bad[40..44].copy_from_slice(&(len as u32).to_le_bytes());
        assert!(parse(&bad).is_err());
    }
    let mut bad = valid.clone();
    bad[16..20].copy_from_slice(&2u32.to_le_bytes());
    assert!(parse(&bad).is_err());
    for (offset, value) in [(8, 1u32), (12, 99)] {
        let mut bad = valid.clone();
        bad[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        assert!(matches!(parse(&bad), Err(Errno::EOPNOTSUPP)));
    }
    for record in [&valid[..24], &valid[24..56], &valid[56..80]] {
        let mut bad = valid.clone();
        bad.extend_from_slice(record);
        assert!(parse(&bad).is_err());
    }
    assert!(matches!(parse(&[0; 257]), Err(Errno::EMSGSIZE)));
}
#[test]
fn aead_send_copy_faults_options_and_length_errors_leave_no_pending_request() {
    let (w, s) = fixture();
    let fd = child(&w, &s, 0);
    let header = message(
        &w,
        &[(BASE + 2048, 3), (BASE + 65536, 1)],
        &controls(0, true),
    );
    let old = s.usage();
    assert_eq!(w.call(SENDMSG, &[fd, header, 0]), -14);
    assert_eq!(s.usage(), old);
    let header = message(&w, &[(BASE + 2048, 3)], &controls(0, true));
    w.put(288, &(BASE + 65536).to_le_bytes());
    assert_eq!(w.call(SENDMSG, &[fd, header, 0]), -14);
    let header = message(&w, &[(BASE + 2048, 3)], &controls(0, true));
    assert_eq!(w.call(SENDMSG, &[fd, header, 0x8000]), -95);
    let header = message(&w, &[(BASE + 2048, 3)], &[]);
    assert_eq!(w.call(SENDMSG, &[fd, header, 0]), -22);
    assert_eq!(submit(&w, fd, b"x", 2, true), -22);
    assert_eq!(submit(&w, fd, &[0; 15], 0, false), -22);
    assert_eq!(w.call(READ, &[fd, BASE, 32]), -11);
    let header = message(&w, &[(BASE + 2048, 3)], &controls(0, true));
    s.fail_next_allocation();
    assert_eq!(w.call(SENDMSG, &[fd, header, 0]), -12);
    assert_eq!(s.usage(), old);
    assert_eq!(submit(&w, fd, b"abc", 0, true), 3);
    assert_eq!(submit(&w, fd, b"abc", 0, true), -16);
}
#[test]
fn aead_maximum_records_and_lowered_limits() {
    let s = Arc::new(Service::default());
    for index in 0..2 {
        let socket = endpoint(&s, index);
        let plaintext = vec![0xa5; 65536];
        assert_eq!(
            socket.send_aead(params(0, true), input(&s, &plaintext)),
            Ok(65536)
        );
        let encrypted = receive(&socket);
        assert_eq!(encrypted.len(), 65552);
        assert_eq!(
            socket.send_aead(params(0, false), input(&s, &encrypted)),
            Err(Errno::EMSGSIZE)
        );
        // A decrypt request's tag is included in the per-submission input limit.
        let plaintext = vec![0xa5; 65520];
        let encrypted = sealed(index, &[], &plaintext);
        assert_eq!(encrypted.len(), 65536);
        socket
            .send_aead(params(0, false), input(&s, &encrypted))
            .unwrap();
        s.update("max_request_bytes", b"1").unwrap();
        assert_eq!(receive(&socket), plaintext);
        assert_eq!(
            socket.send_aead(params(0, true), input(&s, b"xx")),
            Err(Errno::EMSGSIZE)
        );
        s.update("max_request_bytes", b"65536").unwrap();
    }
}
#[test]
fn aead_independent_accepts_dup_fork_and_cleanup() {
    let (w, s) = fixture();
    let p = parent(&w, &s, 1);
    let ptr = w.put(128, &[1; 16]);
    assert_eq!(w.call(SETSOCKOPT, &[p, 279, 1, ptr, 16]), 0);
    let a = w.call(ACCEPT4, &[p, 0, 0, 0x80000]) as u64;
    let b = w.call(ACCEPT4, &[p, 0, 0, 0x80000]) as u64;
    let duplicate = w.call(DUP, &[a]) as u64;
    assert_eq!(submit(&w, a, b"one", 0, true), 3);
    assert_eq!(submit(&w, b, b"two", 0, true), 3);
    let inherited = w.files.fork();
    let ctx = Context {
        memory: &w.memory,
        files: &inherited,
        vfs: &w.vfs,
        process: &w.process,
    };
    assert_eq!(
        crate::syscall::crypto::read(&ctx, duplicate, BASE + 4096, 32),
        Ok(19)
    );
    assert_eq!(w.user(4096, 19), sealed(1, &[], b"one"));
    assert_eq!(w.call(READ, &[b, BASE + 4096, 32]), 19);
    assert_eq!(w.user(4096, 19), sealed(1, &[], b"two"));
    s.update("user_api_enabled", b"0").unwrap();
    s.update("user_api_enabled", b"1").unwrap();
    assert_eq!(
        crate::syscall::crypto::read(&ctx, duplicate, BASE, 32),
        Err(Errno::EACCES)
    );
    drop(inherited);
    drop(w);
    assert_eq!(s.usage(), (0, 0));
}
#[test]
fn aead_ancillary_deterministic_fuzz_and_operation_sequences() {
    let s = Arc::new(Service::default());
    let socket = endpoint(&s, 0);
    let mut random = 0x5ae05u64;
    for _ in 0..2000 {
        random ^= random << 13;
        random ^= random >> 7;
        random ^= random << 17;
        let mut control = controls(0, true);
        let index = (random as usize) % control.len();
        control[index] ^= (random >> 32) as u8;
        if let Ok(p) = crate::syscall::crypto::parse_parameters(&control) {
            let _ = socket.send_aead(p, input(&s, b"test"));
            let _ = socket.receive_aead(128, |_| Ok(()));
        }
        let before = s.usage();
        assert_eq!(
            socket.send_aead(params(5, true), input(&s, b"x")),
            Err(Errno::EINVAL)
        );
        assert_eq!(s.usage(), before);
    }
    drop(socket);
    assert_eq!(s.usage(), (0, 0));
}
#[test]
fn aead_revocation_during_delivery_finishes_only_admitted_work() {
    let s = Arc::new(Service::default());
    let socket = endpoint(&s, 1);
    socket
        .send_aead(params(0, true), input(&s, b"work"))
        .unwrap();
    let (entered, wait) = std::sync::mpsc::channel();
    let (finish, resume) = std::sync::mpsc::channel();
    let child = socket.clone();
    let worker = std::thread::spawn(move || {
        child.receive_aead(128, |data| {
            entered.send(()).unwrap();
            resume.recv().unwrap();
            Ok(data.to_vec())
        })
    });
    wait.recv().unwrap();
    s.update("user_api_enabled", b"0").unwrap();
    finish.send(()).unwrap();
    assert_eq!(worker.join().unwrap().unwrap(), sealed(1, &[], b"work"));
    assert_eq!(socket.receive_aead(128, |_| Ok(())), Err(Errno::EACCES));
}

#[test]
fn aead_global_storage_rejection_releases_request_buffers() {
    let s = Arc::new(Service::default());
    let socket = endpoint(&s, 0);
    let source = input(&s, b"abc");
    let used = s.usage().1;
    let blocker = Buffer::new(&s, crate::crypto::policy::MAX_STORAGE - used - 8).unwrap();
    assert_eq!(
        socket.send_aead(params(0, true), source),
        Err(Errno::ENOBUFS)
    );
    drop(blocker);
    assert_eq!(s.usage().0, 1);
    assert_eq!(socket.receive_aead(128, |_| Ok(())), Err(Errno::EAGAIN));
    socket
        .send_aead(params(0, true), input(&s, b"retry"))
        .unwrap();
    assert_eq!(receive(&socket), sealed(0, &[], b"retry"));
    drop(socket);
    assert_eq!(s.usage(), (0, 0));
}
