//! Production policy, endpoints, proc controls, and syscall fault handling.
use crate::crypto::{
    Service,
    policy::{MAX_SESSIONS, MAX_STORAGE},
    socket::{Buffer, Socket},
};
use crate::fs::credentials::{CredentialChange, Credentials};
use crate::fs::inode::Inode;
use crate::fs::procfs::ProcFs;
use crate::fs::{Errno, OpenFlags, Whence};
use crate::syscall::numbers::*;
use crate::syscall::{Context, ProcessOps};
use crate::syscall_tests::{BASE, World};
use std::sync::Arc;

fn service() -> Arc<Service> {
    Arc::new(Service::default())
}
fn parent(s: &Arc<Service>, name: &str) -> Arc<Socket> {
    let p = Socket::new(s.clone()).unwrap();
    p.bind("hash", name).unwrap();
    p
}
fn op(s: &Arc<Service>, name: &str) -> Arc<Socket> {
    parent(s, name).accept(Ok).unwrap()
}
fn digest(socket: &Socket) -> Vec<u8> {
    socket.receive(|d| Ok(d.to_vec())).unwrap()
}
fn expected(data: &[u8]) -> Vec<u8> {
    let mut h = saeos_crypto::Sha256::new();
    h.update(data);
    h.finish().to_vec()
}
fn fixture() -> (World, Arc<Service>) {
    let w = World::new();
    let s = service();
    w.vfs.mkdir("/proc").unwrap();
    w.vfs
        .mount("/proc", ProcFs::with_entries(s.proc_entries()))
        .unwrap();
    (w, s)
}
fn create(w: &World, s: &Arc<Service>) -> u64 {
    let ctx = Context {
        memory: &w.memory,
        vfs: &w.vfs,
        files: &w.files,
        process: &w.process,
    };
    crate::syscall::crypto::socket_with_service(&ctx, 5 | 0x80000, 0, s.clone()).unwrap()
}
fn bind(w: &World, fd: u64, name: &str) -> i64 {
    let mut address = [0; 88];
    address[..2].copy_from_slice(&38u16.to_le_bytes());
    address[2..6].copy_from_slice(b"hash");
    address[24..24 + name.len()].copy_from_slice(name.as_bytes());
    let ptr = w.put(0, &address);
    w.call(BIND, &[fd, ptr, 88])
}
fn accepted(w: &World, s: &Arc<Service>, name: &str) -> u64 {
    let fd = create(w, s);
    assert_eq!(bind(w, fd, name), 0);
    let child = w.call(ACCEPT4, &[fd, 0, 0, 0x80000]);
    assert!(child >= 0);
    w.call(CLOSE, &[fd]);
    child as u64
}
fn message(w: &World, parts: &[(u64, u64)]) -> u64 {
    let mut iov = Vec::new();
    for (ptr, len) in parts {
        iov.extend_from_slice(&ptr.to_le_bytes());
        iov.extend_from_slice(&len.to_le_bytes());
    }
    let iov = w.put(512, &iov);
    let mut record = [0; 56];
    record[16..24].copy_from_slice(&iov.to_le_bytes());
    record[24..32].copy_from_slice(&(parts.len() as u64).to_le_bytes());
    w.put(256, &record)
}
#[test]
fn hash_streams_empty_messages_reuse_and_independent_accepts() {
    let s = service();
    let p = parent(&s, "sha256");
    let a = p.accept(Ok).unwrap();
    let b = p.accept(Ok).unwrap();
    a.send(b"a", true).unwrap();
    a.send(b"", true).unwrap();
    b.send(b"other", false).unwrap();
    a.send(b"bc", false).unwrap();
    assert_eq!(digest(&a), expected(b"abc"));
    assert_eq!(digest(&b), expected(b"other"));
    assert_eq!(digest(&a), expected(b""));
    a.send(b"discard", false).unwrap();
    a.send(b"replacement", false).unwrap();
    assert_eq!(digest(&a), expected(b"replacement"));
    assert_eq!(a.send(b"x", true), Ok(1));
    assert_eq!(digest(&a), expected(b"x"));
    let sha512 = op(&s, "sha512");
    for chunk in b"abc".chunks(1) {
        sha512.send(chunk, true).unwrap();
    }
    assert_eq!(digest(&sha512), saeos_crypto::sha512::hash(&[b"abc"]));
}
#[test]
fn hmac_keys_empty_long_and_frozen_configuration() {
    let s = service();
    let p = parent(&s, "hmac(sha256)");
    assert!(matches!(p.accept(Ok), Err(Errno::ENOKEY)));
    for key in [&[][..], &[0x0b; 20][..], &[0xaa; 131][..]] {
        let p = parent(&s, "hmac(sha256)");
        p.set_key(key).unwrap();
        let child = p.accept(Ok).unwrap();
        child.send(b"Hi There", false).unwrap();
        assert_eq!(
            digest(&child),
            saeos_crypto::hmac::hmac_sha256(key, &[b"Hi There"])
        );
        assert_eq!(p.set_key(b"new"), Err(Errno::EBUSY));
        assert_eq!(child.set_key(b"x"), Err(Errno::EOPNOTSUPP));
    }
    assert_eq!(p.set_key(&[0; 4097]), Err(Errno::E2BIG));
    assert!(matches!(
        p.accept::<()>(|_| Err(Errno::EMFILE)),
        Err(Errno::ENOKEY)
    ));
    p.set_key(b"valid").unwrap();
    assert!(matches!(
        p.accept::<()>(|_| Err(Errno::EMFILE)),
        Err(Errno::EMFILE)
    ));
    assert_eq!(p.set_key(b"retry"), Ok(())); // failed installs do not freeze the parent
}
#[test]
fn policy_defaults_invalid_updates_and_atomic_allowlist() {
    let s = service();
    assert_eq!(s.read("user_api_enabled"), b"1\n");
    assert_eq!(s.read("max_sessions_per_process"), b"16\n");
    let old = s.read("allowed_algorithms");
    for bad in [
        "sha256 bad",
        "sha256 sha256",
        "SHA256",
        "cbc(aes)",
        "sha256\0",
    ] {
        assert!(s.update("allowed_algorithms", bad.as_bytes()).is_err());
        assert_eq!(s.read("allowed_algorithms"), old);
    }
    assert_eq!(s.update("allowed_algorithms", &[0xff]), Err(Errno::EINVAL));
    assert_eq!(
        s.update("allowed_algorithms", &[b'a'; 4097]),
        Err(Errno::E2BIG)
    );
    for bad in ["", "true", "2", "-1", "1 0"] {
        assert!(s.update("user_api_enabled", bad.as_bytes()).is_err());
    }
    for key in ["max_request_bytes", "max_sessions_per_process"] {
        let old = s.read(key);
        for bad in [
            "0",
            "-1",
            "+1",
            "1x",
            "999999999999999999999999999999999999",
            "65537",
        ] {
            assert!(s.update(key, bad.as_bytes()).is_err());
            assert_eq!(s.read(key), old);
        }
    }
    assert_eq!(s.update("missing", b"1"), Err(Errno::ENOENT));
    s.update("allowed_algorithms", b" \n").unwrap();
    assert_eq!(s.read("allowed_algorithms"), b"\n");
    assert_eq!(
        Socket::new(s.clone()).unwrap().bind("hash", "sha256"),
        Err(Errno::ENOENT)
    );
    s.update("allowed_algorithms", &old).unwrap();
    assert!(parent(&s, "sha256").allowed());
}

#[test]
fn unicode_whitespace_is_not_silently_normalized_in_policy_values() {
    let s = service();
    for (key, value) in [
        ("allowed_algorithms", "\u{a0}sha256"),
        ("allowed_algorithms", "sha256\u{2003}"),
        ("allowed_algorithms", "\u{a0}"),
        ("user_api_enabled", "\u{a0}0"),
        ("max_request_bytes", "1\u{2003}"),
    ] {
        let previous = s.read(key);
        assert!(s.update(key, value.as_bytes()).is_err(), "{key}={value:?}");
        assert_eq!(s.read(key), previous);
    }
    s.update("allowed_algorithms", b" \tsha256\r\n").unwrap();
    assert_eq!(s.read("allowed_algorithms"), b"sha256\n");
}
#[test]
fn revocation_survives_reenable_for_parent_pending_and_idle_descriptors() {
    let s = service();
    let p = parent(&s, "sha256");
    let pending = p.accept(Ok).unwrap();
    pending.send(b"secret", false).unwrap();
    let streaming = p.accept(Ok).unwrap();
    streaming.send(b"prefix", true).unwrap();
    let idle = p.accept(Ok).unwrap();
    s.update("allowed_algorithms", b"sha512 hmac(sha256)")
        .unwrap();
    s.update("allowed_algorithms", b"sha256 sha512 hmac(sha256)")
        .unwrap();
    for socket in [&pending, &streaming, &idle] {
        assert_eq!(socket.send(b"x", false), Err(Errno::EACCES));
        assert_eq!(socket.receive(|_| Ok(())), Err(Errno::EACCES));
        assert_eq!(socket.poll_events(), crate::fs::readiness::POLLERR);
    }
    assert!(matches!(p.accept(Ok), Err(Errno::EACCES)));
    assert!(op(&s, "sha256").allowed());
    let unbound = Socket::new(s.clone()).unwrap();
    let current = op(&s, "sha512");
    s.update("user_api_enabled", b"0").unwrap();
    assert!(matches!(Socket::new(s.clone()), Err(Errno::EAFNOSUPPORT)));
    s.update("user_api_enabled", b"1").unwrap();
    assert_eq!(unbound.bind("hash", "sha256"), Err(Errno::EACCES));
    assert!(!current.allowed());
}
#[test]
fn resource_boundaries_install_failures_and_cleanup() {
    let s = service();
    {
        let p = parent(&s, "sha256");
        let before = s.usage();
        assert!(matches!(
            p.accept::<()>(|_| Err(Errno::EMFILE)),
            Err(Errno::EMFILE)
        ));
        assert_eq!(s.usage(), before);
        let bytes = MAX_STORAGE - s.usage().1;
        let full = Buffer::new(&s, bytes).unwrap();
        assert!(matches!(Buffer::new(&s, 1), Err(Errno::ENOBUFS)));
        drop(full);
        assert_eq!(s.usage(), before);
    }
    assert_eq!(s.usage(), (0, 0));
    let mut sockets = Vec::new();
    for _ in 0..MAX_SESSIONS {
        sockets.push(Socket::new(s.clone()).unwrap());
    }
    assert!(matches!(Socket::new(s.clone()), Err(Errno::ENOBUFS)));
    drop(sockets);
    assert_eq!(s.usage(), (0, 0));
    let w = World::new();
    let mut fds = Vec::new();
    for _ in 0..16 {
        fds.push(create(&w, &s));
    }
    let ctx = Context {
        memory: &w.memory,
        vfs: &w.vfs,
        files: &w.files,
        process: &w.process,
    };
    assert_eq!(
        crate::syscall::crypto::socket_with_service(&ctx, 5, 0, s.clone()),
        Err(Errno::EMFILE)
    );
    assert!(w.call(DUP, &[fds[0]]) >= 0);
    s.update("max_sessions_per_process", b"17").unwrap();
    let fd = create(&w, &s);
    let forked = w.files.fork();
    assert!(forked.open_count() > 0);
    drop(forked);
    w.call(CLOSE, &[fd]);
    drop(w);
    assert_eq!(s.usage(), (0, 0));
}
#[test]
fn lowering_limits_only_affects_new_admissions() {
    let s = service();
    let socket = op(&s, "sha256");
    socket.send(b"accepted", false).unwrap();
    s.update("max_request_bytes", b"1").unwrap();
    assert_eq!(digest(&socket), expected(b"accepted"));
    assert_eq!(socket.send(b"xx", false), Err(Errno::EMSGSIZE));
    assert_eq!(socket.send(b"x", false), Ok(1));
}
#[test]
fn proc_snapshots_permissions_truncation_offsets_and_registry_discovery() {
    let (w, s) = fixture();
    let path = "/proc/sys/crypto/user_api_enabled";
    let fd = w
        .vfs
        .open(&w.files, path, OpenFlags::READ_WRITE | OpenFlags::TRUNC)
        .unwrap();
    assert_eq!(s.read("user_api_enabled"), b"1\n");
    let snapshot = w.vfs.open(&w.files, path, OpenFlags::READ).unwrap();
    assert_eq!(w.vfs.write(&w.files, fd, b"0\n"), Ok(2));
    assert_eq!(w.vfs.write(&w.files, fd, b"1"), Err(Errno::EINVAL));
    let mut buf = [0; 32];
    assert_eq!(w.vfs.read(&w.files, snapshot, &mut buf), Ok(2));
    assert_eq!(&buf[..2], b"1\n");
    let fresh = w.vfs.open(&w.files, path, OpenFlags::READ).unwrap();
    assert_eq!(w.vfs.read(&w.files, fresh, &mut buf), Ok(2));
    assert_eq!(&buf[..2], b"0\n");
    w.vfs.lseek(&w.files, fd, 0, Whence::Set).unwrap();
    w.process
        .change_credentials(CredentialChange::Uid(1000))
        .unwrap();
    let ptr = w.put(1024, b"1");
    assert_eq!(w.call(WRITE, &[fd as u64, ptr, 1]), -1); // EPERM on a root-opened descriptor
    let unprivileged = Credentials {
        uid: 1000,
        gid: 1000,
        groups: vec![],
    };
    assert_eq!(
        w.vfs
            .open_as(&w.files, path, OpenFlags::WRITE, 0, &unprivileged),
        Err(Errno::EACCES)
    );
    assert_eq!(
        w.vfs
            .open(&w.files, path, OpenFlags::WRITE | OpenFlags::APPEND),
        Err(Errno::EINVAL)
    );
    let discovery = w
        .vfs
        .open(&w.files, "/proc/crypto", OpenFlags::READ)
        .unwrap();
    let mut bytes = [0; 1024];
    let n = w.vfs.read(&w.files, discovery, &mut bytes).unwrap();
    let text = core::str::from_utf8(&bytes[..n]).unwrap();
    assert!(text.contains("sha256"));
    assert!(text.contains("restricted"));
    assert!(!text.contains("key:"));
}
#[test]
fn proc_validation_rejects_oversized_non_utf8_and_read_only_changes() {
    let (w, s) = fixture();
    for (key, values) in [
        ("max_request_bytes", vec!["0", "65537", "+1", "bad"]),
        ("user_api_enabled", vec!["true", "2"]),
    ] {
        for value in values {
            let fd = w
                .vfs
                .open(
                    &w.files,
                    &format!("/proc/sys/crypto/{key}"),
                    OpenFlags::WRITE,
                )
                .unwrap();
            let old = s.read(key);
            assert!(w.vfs.write(&w.files, fd, value.as_bytes()).is_err());
            assert_eq!(s.read(key), old);
            w.vfs.close(&w.files, fd).unwrap();
        }
    }
    let fd = w
        .vfs
        .open(
            &w.files,
            "/proc/sys/crypto/allowed_algorithms",
            OpenFlags::WRITE,
        )
        .unwrap();
    assert_eq!(w.vfs.write(&w.files, fd, &[0xff]), Err(Errno::EINVAL));
    assert_eq!(w.vfs.write(&w.files, fd, &[0; 4097]), Err(Errno::E2BIG));
    assert_eq!(w.vfs.write(&w.files, fd, b""), Ok(0));
    assert_eq!(
        s.read("allowed_algorithms"),
        b"sha256 hmac(sha256) sha512 rfc7539(chacha20,poly1305) gcm(aes)\n"
    );
    assert_eq!(w.vfs.write(&w.files, fd, b"\n"), Ok(1));
    assert_eq!(s.read("allowed_algorithms"), b"\n");
    assert_eq!(
        w.vfs.open(
            &w.files,
            "/proc/crypto",
            OpenFlags::WRITE | OpenFlags::TRUNC
        ),
        Err(Errno::EROFS)
    );
}
#[test]
fn syscall_hash_multiiovec_truncation_and_read_write() {
    let (w, s) = fixture();
    let fd = accepted(&w, &s, "sha256");
    let a = w.put(1024, b"a");
    let b = w.put(2048, b"bc");
    let header = message(&w, &[(a, 1), (b, 2)]);
    assert_eq!(w.call(SENDMSG, &[fd, header, 0]), 3);
    let header = message(&w, &[(BASE + 4096, 7), (BASE + 5000, 25)]);
    assert_eq!(w.call(RECVMSG, &[fd, header, 0]), 32);
    let mut out = w.user(4096, 7);
    out.extend_from_slice(&w.user(5000, 25));
    assert_eq!(out, expected(b"abc"));
    assert_eq!(w.user(304, 4), [0; 4]);
    assert_eq!(w.call(WRITE, &[fd, a, 1]), 1);
    let header = message(&w, &[(BASE + 4096, 1)]);
    assert_eq!(w.call(RECVMSG, &[fd, header, 0]), 1);
    assert_eq!(w.user(304, 4), 0x20u32.to_le_bytes());
    assert_eq!(w.call(READ, &[fd, BASE + 4096, 64]), 32);
    assert_eq!(w.user(4096, 32), expected(b""));
    let dup = w.call(DUP, &[fd]) as u64;
    assert_eq!(w.call(WRITE, &[dup, b, 2]), 2);
    assert_eq!(w.call(READ, &[fd, BASE + 4096, 32]), 32);
    assert_eq!(w.user(4096, 32), expected(b"bc"));
    w.call(CLOSE, &[fd]);
    w.call(CLOSE, &[dup]);
    assert_eq!(s.usage(), (0, 0));
}
#[test]
fn syscall_rejects_wrong_states_families_options_and_unsupported_operations() {
    let (w, s) = fixture();
    let fd = create(&w, &s);
    assert_eq!(w.call(ACCEPT, &[fd, 0, 0]), -95);
    assert_eq!(bind(&w, fd, "unknown"), -2);
    assert_eq!(bind(&w, fd, "sha256"), 0);
    assert_eq!(bind(&w, fd, "sha256"), -22);
    assert_eq!(w.call(SETSOCKOPT, &[fd, 279, 1, 0, 0]), -95);
    assert_eq!(w.call(LISTEN, &[fd, 1]), -95);
    assert_eq!(w.call(CONNECT, &[fd, 0, 0]), -95);
    assert_eq!(w.call(SHUTDOWN, &[fd, 0]), -95);
    assert_eq!(w.call(WRITE, &[fd, BASE, 0]), -95);
    assert_eq!(w.call(READ, &[fd, BASE, 0]), -95);
    assert_eq!(w.call(ACCEPT4, &[fd, 0, 0, 1]), -22);
    assert_eq!(w.call(ACCEPT, &[fd, BASE, BASE + 8]), -95);
    let child = w.call(ACCEPT, &[fd, 0, 0]) as u64;
    let header = message(&w, &[]);
    for flag in [1, 2, 0x100] {
        assert_eq!(w.call(SENDMSG, &[child, header, flag]), -95);
        assert_eq!(w.call(RECVMSG, &[child, header, flag]), -95);
    }
    assert_eq!(w.call(BIND, &[child, BASE, 88]), -95);
    let ctx = Context {
        memory: &w.memory,
        vfs: &w.vfs,
        files: &w.files,
        process: &w.process,
    };
    for (kind, protocol) in [(1, 0), (5, 1), (5 | 0x100, 0)] {
        assert_eq!(
            crate::syscall::crypto::socket_with_service(&ctx, kind, protocol, s.clone()),
            Err(Errno::EPROTONOSUPPORT)
        );
    }
}
#[test]
fn syscall_faults_do_not_consume_or_partially_update_hash() {
    let (w, s) = fixture();
    let fd = accepted(&w, &s, "sha256");
    let prefix = w.put(1024, b"prefix");
    let header = message(&w, &[(prefix, 6)]);
    assert_eq!(w.call(SENDMSG, &[fd, header, 0x8000]), 6);
    let header = message(&w, &[(prefix, 6), (BASE + 65536, 1)]);
    assert_eq!(w.call(SENDMSG, &[fd, header, 0]), -14);
    assert_eq!(w.call(READ, &[fd, BASE + 65536, 32]), -14);
    assert_eq!(w.call(READ, &[fd, BASE + 4096, 32]), 32);
    assert_eq!(w.user(4096, 32), expected(b"prefix"));
    assert_eq!(w.call(WRITE, &[fd, prefix, 6]), 6);
    let header = message(&w, &[(BASE + 4096, 8), (BASE + 65536, 24)]);
    assert_eq!(w.call(RECVMSG, &[fd, header, 0]), -14);
    assert_eq!(w.call(READ, &[fd, BASE + 4096, 32]), 32);
    assert_eq!(w.user(4096, 32), expected(b"prefix"));
    s.update("max_request_bytes", b"1").unwrap();
    assert_eq!(w.call(WRITE, &[fd, prefix, 2]), -90);
    let header = message(&w, &[(prefix, 2)]);
    assert_eq!(w.call(SENDMSG, &[fd, header, 0]), -90);
}
#[test]
fn syscall_header_limits_and_hmac_options() {
    let (w, s) = fixture();
    let p = create(&w, &s);
    assert_eq!(bind(&w, p, "hmac(sha256)"), 0);
    assert_eq!(w.call(ACCEPT, &[p, 0, 0]), -126);
    assert_eq!(w.call(SETSOCKOPT, &[p, 279, 1, BASE + 65536, 1]), -14);
    assert_eq!(w.call(SETSOCKOPT, &[p, 279, 1, 0, 4097]), -7);
    assert_eq!(w.call(SETSOCKOPT, &[p, 279, 1, 0, 0]), 0);
    let child = w.call(ACCEPT, &[p, 0, 0]) as u64;
    assert_eq!(w.call(READ, &[child, BASE + 4096, 32]), 32);
    assert_eq!(
        w.user(4096, 32),
        saeos_crypto::hmac::hmac_sha256(&[], &[&[]])
    );
    for (offset, value, expected) in [(24, 17, -90), (40, 257, -90), (40, 1, -95), (0, 1, -95)] {
        let header = message(&w, &[]);
        w.put(256 + offset, &(value as u64).to_le_bytes());
        assert_eq!(w.call(SENDMSG, &[child, header, 0]), expected);
    }
    let header = message(&w, &[(BASE, u64::MAX), (BASE, 1)]);
    assert_eq!(w.call(SENDMSG, &[child, header, 0]), -14);
    let header = message(&w, &[]);
    w.put(272, &u64::MAX.to_le_bytes());
    w.put(280, &1u64.to_le_bytes());
    assert_eq!(w.call(SENDMSG, &[child, header, 0]), -14);
    assert_eq!(s.usage().0, 2);
}
#[test]
fn revocation_during_execution_finishes_admitted_call_only() {
    let s = service();
    let socket = op(&s, "sha256");
    socket.send(b"admitted", false).unwrap();
    let (entered, wait) = std::sync::mpsc::channel();
    let (finish, resume) = std::sync::mpsc::channel();
    let child = socket.clone();
    let thread = std::thread::spawn(move || {
        child.receive(|digest| {
            entered.send(()).unwrap();
            resume.recv().unwrap();
            Ok(digest.to_vec())
        })
    });
    wait.recv().unwrap();
    s.update("user_api_enabled", b"0").unwrap();
    finish.send(()).unwrap();
    assert_eq!(thread.join().unwrap().unwrap(), expected(b"admitted"));
    assert_eq!(socket.receive(|_| Ok(())), Err(Errno::EACCES));
}
#[test]
fn concurrent_sessions_policy_changes_and_charges_remain_consistent() {
    let s = service();
    let mut workers = Vec::new();
    for _ in 0..4 {
        let s = s.clone();
        workers.push(std::thread::spawn(move || {
            for _ in 0..100 {
                if let Ok(p) = Socket::new(s.clone())
                    && p.bind("hash", "sha256").is_ok()
                    && let Ok(socket) = p.accept(Ok)
                {
                    let _ = socket.send(b"test", true);
                    let _ = socket.receive(|_| Ok(()));
                }
            }
        }));
    }
    for _ in 0..100 {
        s.update("allowed_algorithms", b"sha512").unwrap();
        s.update("allowed_algorithms", b"sha256 sha512 hmac(sha256)")
            .unwrap();
    }
    for thread in workers {
        thread.join().unwrap();
    }
    assert_eq!(s.usage(), (0, 0));
}
#[test]
fn settings_registry_rejects_duplicates_prefix_conflicts_and_bad_names() {
    use crate::sysctl::{Registry, Setting, ValueType};
    fn setting(name: &'static str) -> Setting {
        Setting {
            name,
            kind: ValueType::Text,
            read: Arc::new(Vec::new),
            write: Arc::new(|_| Ok(())),
        }
    }
    let mut registry = Registry::default();
    registry.register(setting("crypto.test")).unwrap();
    for name in [
        "crypto.test",
        "crypto",
        "crypto.test.child",
        "../escape",
        "bad..key",
        "",
    ] {
        assert!(registry.register(setting(name)).is_err());
    }
    registry.register(setting("crypto.other")).unwrap();
}

#[test]
fn every_receive_copy_boundary_retains_the_result() {
    use crate::uaccess::UserMemory;
    use std::cell::Cell;
    struct FaultMemory<'a> {
        inner: &'a crate::fake_user::FakeUser,
        fail: Cell<Option<u64>>,
    }
    impl UserMemory for FaultMemory<'_> {
        fn read(&self, ptr: u64, out: &mut [u8]) -> Result<(), Errno> {
            self.inner.read(ptr, out)
        }
        fn write(&self, ptr: u64, bytes: &[u8]) -> Result<(), Errno> {
            if self.fail.get() == Some(ptr) {
                self.fail.set(None);
                return Err(Errno::EFAULT);
            }
            self.inner.write(ptr, bytes)
        }
    }
    for address in [BASE + 4096, BASE + 5000, BASE + 256 + 40, BASE + 256 + 48] {
        let (w, s) = fixture();
        let fd = accepted(&w, &s, "sha256");
        let ptr = w.put(1024, b"abc");
        assert_eq!(w.call(WRITE, &[fd, ptr, 3]), 3);
        let header = message(&w, &[(BASE + 4096, 16), (BASE + 5000, 16)]);
        let memory = FaultMemory {
            inner: &w.memory,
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
        assert_eq!(crate::syscall::crypto::recvmsg(&ctx, fd, header, 0), Ok(32));
        let mut bytes = w.user(4096, 16);
        bytes.extend_from_slice(&w.user(5000, 16));
        assert_eq!(bytes, expected(b"abc"));
    }
}
#[test]
fn inherited_and_exec_closed_descriptors_obey_policy_and_accounting() {
    let (w, s) = fixture();
    let fd = accepted(&w, &s, "sha256");
    let dup = w.call(DUP, &[fd]) as u32;
    let inherited = w.files.fork();
    assert_eq!(s.usage().0, 1);
    w.files.close_exec_descriptors();
    assert!(w.files.get(fd as u32).is_err());
    assert!(w.files.get(dup).is_ok());
    s.update("allowed_algorithms", b"sha512").unwrap();
    let ctx = Context {
        memory: &w.memory,
        files: &inherited,
        vfs: &w.vfs,
        process: &w.process,
    };
    assert_eq!(
        crate::syscall::crypto::read(&ctx, fd, BASE + 4096, 32),
        Err(Errno::EACCES)
    );
    drop(inherited);
    drop(w);
    assert_eq!(s.usage(), (0, 0));
}
#[test]
fn deterministic_policy_parser_and_socket_header_fuzz_regressions() {
    let (w, s) = fixture();
    let fd = accepted(&w, &s, "sha256");
    let mut random = 0x5ae05u64;
    fn next(state: &mut u64) -> u64 {
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;
        *state
    }
    for _ in 0..2000 {
        let mut bytes = [0u8; 56];
        for b in &mut bytes {
            *b = next(&mut random) as u8;
        }
        let old = s.read("allowed_algorithms");
        if s.update("allowed_algorithms", &bytes).is_err() {
            assert_eq!(s.read("allowed_algorithms"), old);
        }
        let header = w.put(256, &bytes);
        let usage = s.usage();
        let _ = w.call(SENDMSG, &[fd, header, next(&mut random) & 0xffff]);
        let _ = w.call(RECVMSG, &[fd, header, next(&mut random) & 0xff]);
        assert_eq!(s.usage(), usage);
        // Mutate each field of an otherwise valid record too.
        let header = message(&w, &[(BASE + 1024, 3)]);
        let offset = (next(&mut random) % 7) * 8;
        w.put(256 + offset, &next(&mut random).to_le_bytes());
        let _ = w.call(SENDMSG, &[fd, header, 0]);
    }
}

#[test]
fn injected_allocation_failures_release_charges_and_allow_retry() {
    let s = service();
    s.fail_next_allocation();
    assert!(matches!(Socket::new(s.clone()), Err(Errno::ENOMEM)));
    assert_eq!(s.usage(), (0, 0));
    s.fail_next_allocation();
    assert!(matches!(Buffer::new(&s, 32), Err(Errno::ENOMEM)));
    assert_eq!(s.usage(), (0, 0));
    let p = parent(&s, "hmac(sha256)");
    let before = s.usage();
    s.fail_next_allocation();
    assert_eq!(p.set_key(b"key"), Err(Errno::ENOMEM));
    assert_eq!(s.usage(), before);
    p.set_key(b"key").unwrap();
    let before = s.usage();
    s.fail_next_allocation();
    assert!(matches!(p.accept(Ok), Err(Errno::ENOMEM)));
    assert_eq!(s.usage(), before);
    p.set_key(b"retry").unwrap();
    assert!(p.accept(Ok).is_ok());
    drop(p);
    assert_eq!(s.usage(), (0, 0));
}
#[test]
fn concurrent_descriptor_creation_respects_process_quota() {
    use crate::fs::file::OpenFile;
    let s = service();
    let files = Arc::new(crate::fs::FileTable::new());
    let mut threads = Vec::new();
    let ready = Arc::new(std::sync::Barrier::new(9));
    for _ in 0..8 {
        let s = s.clone();
        let files = files.clone();
        let ready = ready.clone();
        threads.push(std::thread::spawn(move || {
            ready.wait();
            let mut successes = 0;
            for _ in 0..8 {
                let socket = Socket::new(s.clone()).unwrap();
                let result = files.insert_limited(
                    OpenFile::new(socket, OpenFlags::READ_WRITE),
                    16,
                    |inode| inode.as_any().is::<Socket>(),
                );
                match result {
                    Ok(_) => successes += 1,
                    Err(Errno::EMFILE) => {}
                    other => panic!("{other:?}"),
                }
            }
            successes
        }));
    }
    ready.wait();
    assert_eq!(
        threads
            .into_iter()
            .map(|t| t.join().unwrap())
            .sum::<usize>(),
        16
    );
    assert_eq!(s.usage().0, 16);
    drop(files);
    assert_eq!(s.usage(), (0, 0));
}

#[test]
fn deterministic_session_sequence_fuzz_matches_message_model() {
    struct Model {
        socket: Arc<Socket>,
        input: Vec<u8>,
        ready: Option<Vec<u8>>,
        revoked: bool,
    }
    let s = service();
    let mut slots: Vec<Option<Model>> = (0..8).map(|_| None).collect();
    let mut seed = 0xc7a05u64;
    for _ in 0..3000 {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        let index = (seed as usize) % slots.len();
        match (seed >> 8) % 8 {
            0 => {
                slots[index] = Some(Model {
                    socket: op(&s, "sha256"),
                    input: Vec::new(),
                    ready: None,
                    revoked: false,
                });
            }
            1 => {
                slots[index] = None;
            }
            2 => {
                s.update("allowed_algorithms", b"sha512").unwrap();
                for model in slots.iter_mut().flatten() {
                    model.revoked = true;
                }
                s.update("allowed_algorithms", b"sha256 sha512 hmac(sha256)")
                    .unwrap();
            }
            action => {
                if let Some(model) = &mut slots[index] {
                    if action < 5 {
                        let data = seed.to_le_bytes();
                        let more = action == 3;
                        if model.revoked {
                            assert_eq!(model.socket.send(&data, more), Err(Errno::EACCES));
                            continue;
                        }
                        model.socket.send(&data, more).unwrap();
                        model.ready = None;
                        model.input.extend_from_slice(&data);
                        if !more {
                            model.ready = Some(expected(&model.input));
                            model.input.clear();
                        }
                    } else {
                        if model.revoked {
                            assert_eq!(model.socket.receive(|_| Ok(())), Err(Errno::EACCES));
                            continue;
                        }
                        let wanted = model.ready.get_or_insert_with(|| expected(&model.input));
                        model.input.clear();
                        if action == 5 {
                            assert_eq!(
                                model.socket.receive::<()>(|d| {
                                    assert_eq!(d, wanted);
                                    Err(Errno::EFAULT)
                                }),
                                Err(Errno::EFAULT)
                            );
                        } else {
                            assert_eq!(digest(&model.socket), *wanted);
                            model.ready = None;
                        }
                    }
                }
            }
        }
    }
    drop(slots);
    assert_eq!(s.usage(), (0, 0));
}
#[test]
fn maximum_request_and_key_boundaries() {
    let s = service();
    let socket = op(&s, "sha256");
    let bytes = vec![0xa5; 65536];
    assert_eq!(socket.send(&bytes, true), Ok(65536));
    assert_eq!(digest(&socket), expected(&bytes));
    assert_eq!(socket.send(&vec![0; 65537], false), Err(Errno::EMSGSIZE));
    let parent = parent(&s, "hmac(sha256)");
    let key = vec![0x5a; 4096];
    parent.set_key(&key).unwrap();
    let child = parent.accept(Ok).unwrap();
    child.send(b"boundary", false).unwrap();
    assert_eq!(
        digest(&child),
        saeos_crypto::hmac::hmac_sha256(&key, &[b"boundary"])
    );
}

#[test]
fn ssh_packet_cipher_matches_pre_migration_golden_vectors() {
    // Golden ciphertext+tag digests from the original repository implementation.
    let key: [u8; 64] = core::array::from_fn(|i| (i * 3 + 1) as u8);
    for line in include_str!("../../../shared/crypto/tests/vectors/openssh-legacy.txt").lines() {
        let mut fields = line.split_whitespace();
        let len = fields.next().unwrap().parse::<usize>().unwrap();
        let seq = fields.next().unwrap().parse::<u32>().unwrap();
        let expected = fields.next().unwrap();
        let mut packet: Vec<u8> = (0..len)
            .map(|i| ((i.wrapping_mul(17).wrapping_add(seq as usize)) % 251) as u8)
            .collect();
        packet[..4].copy_from_slice(&((len - 4) as u32).to_be_bytes());
        let original = packet.clone();
        let cipher = crate::ssh_crypto::PacketKey::new(crate::ssh_crypto::Secret::new(key));
        let tag = cipher.seal(seq, &mut packet);
        let mut hash = saeos_crypto::Sha256::new();
        hash.update(&packet);
        hash.update(&tag);
        let actual = hash
            .finish()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        assert_eq!(actual, expected, "packet length {len}, sequence {seq}");
        assert!(cipher.open(seq, &mut packet, &tag));
        assert_eq!(packet, original);
    }
}
