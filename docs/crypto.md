# Crypto interfaces and runtime controls

`saeos-crypto` is an allocation-free `no_std` primitive library. Kernel sockets
use it directly; `libsaeos-crypto` exposes direct primitives, deadline-aware
`OsRandom`, and explicitly kernel-executed `kernel::HashSession` and `kernel::AeadSession` operations.
There is no automatic fallback after a kernel policy rejection.

## Supported socket subset

Enable the kernel `crypto-user-api` Cargo feature (or its menuconfig option).
It enables `sysctl` and `procfs`; IPv4 networking is independent. SHA-256,
HMAC-SHA-256, SHA-512, IETF ChaCha20-Poly1305, and AES-128-GCM are supported.
Asymmetric socket operations, hardware acceleration, and arbitrary algorithm
templates are not implemented. The exact registered names appear in `/proc/crypto`.

The x86-64 AF_ALG subset supports:

- `socket(AF_ALG, SOCK_SEQPACKET, 0)`, with NONBLOCK/CLOEXEC flags.
- Fixed 88-byte `sockaddr_alg`, type `hash` or `aead`, zero feature/mask fields.
- `setsockopt(SOL_ALG, ALG_SET_KEY, ...)` for HMAC and AEAD parent descriptors.
- `accept`/`accept4` with null address arguments, then hash `sendmsg`/`recvmsg`
  or `write`/`read`. Configure a key before accepting; acceptance without a
  key returns `ENOKEY`. Empty HMAC keys are valid.
- Streaming updates with `MSG_MORE`. A receive finalizes any pending input;
  another receive without a new send hashes the empty message. A new send
  discards an unread finalized result. Short `recvmsg` output sets MSG_TRUNC.
- At most 16 iovecs. Hash ancillary data and unsupported flags are rejected.

Accepted sessions have independent state. Dup/fork share their original
session. Parent configuration freezes after its first successful accept.
Failed installation does not freeze configuration or leak session charges.
Limits are 256 global sessions, 8 MiB charged storage, and a 4096-byte key.
The conservative session charge covers its fixed inline state and metadata;
variable input and key buffers are charged separately.

Inputs are copied before updating hash state. Failed output copies retain the
computed result for retry, including a failure writing the recvmsg header.
An EFAULT may leave a copied prefix in user memory; it does not imply that
all output writes were rolled back. Crypto state locks do not disable interrupts.

## Authenticated encryption

The AEAD names are `rfc7539(chacha20,poly1305)` (32-byte keys) and `gcm(aes)`
(16-byte keys only). Both accept a 12-byte nonce and a 16-byte tag. Nonce uniqueness
for each key is the application's responsibility, including across sessions;
repeated decryption of a record is permitted. There is no global nonce registry.

For each sendmsg, provide one SOL_ALG record of each kind: ALG_SET_OP (3,
32-bit value 1 for encrypt or 0 for decrypt), ALG_SET_IV (2, 32-bit ivlen=12
followed by 12 nonce bytes), and ALG_SET_AEAD_ASSOCLEN (4, 32-bit AAD length).
Records use the x86-64 cmsghdr layout with 8-byte alignment. Duplicate, missing,
unknown, malformed, or oversized control records are rejected. Every request
must specify its own nonce; metadata is never inherited from a previous request.
ALG_SET_AEAD_AUTHSIZE (5) accepts only 16, passed in setsockopt's optlen (the
optval pointer is ignored). The fixed default is also 16.

Raw AF_ALG buffers preserve the Linux AAD-prefix convention:

| Operation | Input | Output |
| --- | --- | --- |
| Encrypt | AAD + plaintext | AAD + ciphertext + tag |
| Decrypt | AAD + ciphertext + tag | AAD + plaintext |

Only complete AEAD submissions are supported: MSG_MORE and write-only submissions
without ancillary metadata are rejected. One request can be outstanding per
operation descriptor; another send returns EBUSY until it is consumed. A receive
without a pending request returns EAGAIN (no implicit wait). Poll reports readable
when a record is pending and writable when a new record may be submitted.

A short receive returns EMSGSIZE before computation and preserves the request.
Copy failures preserve computed output, so retrying does not encrypt or decrypt
again. Authentication failures return EBADMSG, write no output (including AAD),
and discard the failed request; a new request can then be submitted. Both direct
primitive APIs authenticate before modifying the ciphertext buffer.

The request limit includes AAD and, for decrypt, the input tag. With the default
65536-byte input limit, encryption can produce 65552 output bytes; decryption
can accept at most 65520 ciphertext bytes without AAD, plus its 16-byte tag.
Lower limits do not cancel records already admitted. Cached and queued records
remain subject to irreversible policy revocation.

`AeadSession::seal` returns ciphertext + tag without the raw socket's echoed AAD;
`open_record` returns plaintext. Both leave caller output unchanged on failure.

The direct primitives allocate nothing. AES uses an arithmetic S-box and GHASH
uses fixed-iteration field multiplication, with no secret-indexed tables. The
IETF ChaCha construction is separate from SSH's legacy 64-bit nonce construction;
SSH retains its packet framing and key/nonce layout.

## Runtime policy

Settings are under `/proc/sys/crypto`:

| Setting | Default | Accepted values |
| --- | --- | --- |
| `user_api_enabled` | `1` | `0` or `1` |
| `allowed_algorithms` | `sha256 hmac(sha256) sha512 rfc7539(chacha20,poly1305) gcm(aes)` | Unique, exact registered names separated by ASCII whitespace |
| `max_sessions_per_process` | `16` | `1..256` distinct parent/operation sessions |
| `max_request_bytes` | `65536` | `1..65536` bytes per submission |

All users may read policy; only the current root caller may write, including
through an inherited descriptor. Each nonempty write is one complete value,
at offset zero, at most 4096 bytes. Whitespace clears the allowlist; a zero-byte
write does nothing. Invalid writes leave the previous value intact. Truncating
on open does not change policy. New controls/discovery files have per-open read
snapshots; reopen to observe a new value.

Only ASCII whitespace is trimmed. Unicode whitespace is not silently removed
from algorithm names, booleans, or numbers. The configuration loader preserves
such value bytes for kernel validation and rejects non-ASCII key names.

Disabling the interface revokes every existing crypto descriptor. Removing an
algorithm revokes descriptors already bound to it and their accepted children.
Re-enabling never revives these sessions: close and recreate them. Policy is
checked for each operation. A call admitted before revocation may finish;
later calls and retrieval of pending results fail with EACCES. Lower resource
limits govern new admissions rather than cancelling already accepted input.
Keys/state are released when their final owning descriptor closes.

The policy does not disable internal kernel RNG operations or crypto executed
by applications in userspace. Algorithm denial at bind is ENOENT; interface
disabling prevents new sockets with EAFNOSUPPORT. Quota errors are EMFILE
(process) or ENOBUFS (global), and oversized submissions return EMSGSIZE.

## Administration

```sh
sysctl crypto.allowed_algorithms
sysctl -w 'crypto.allowed_algorithms=sha256 hmac(sha256)'
sysctl -w crypto.user_api_enabled=0
sysctl -a
sysctl -p /etc/sysctl.conf
```

`-w` changes the live setting only. Edit `/etc/sysctl.conf` for persistence.
The loader accepts dotted keys, blank lines, comments introduced by `#`, and
`key=value` assignments. Traversal and malformed names are rejected. Entries
apply in order; the last successful assignment wins. Errors are reported with
line numbers, other lines continue, and the command exits unsuccessfully if
any line failed. File size is bounded to 64 KiB; oversized/non-UTF-8 files are
rejected before applying entries.

Init loads the same file before starting services. A missing file uses defaults;
other failures are logged and boot continues. The supplied file has comments
only. The generic kernel settings registry can register additional typed controls
without teaching procfs about a subsystem.

## Verification and requirements mapping

| Requirement | Named host tests |
| --- | --- |
| Hash streaming, empty inputs, independent accepts, reuse | `hash_streams_empty_messages_reuse_and_independent_accepts` |
| Key lengths and lifecycle | `hmac_keys_empty_long_and_frozen_configuration`, `maximum_request_and_key_boundaries` |
| Atomic policy changes and bounds | `policy_defaults_invalid_updates_and_atomic_allowlist`, `epoch_overflow_never_wraps_or_partially_changes_policy` |
| Irreversible revocation and concurrency | `revocation_survives_reenable_for_parent_pending_and_idle_descriptors`, `revocation_during_execution_finishes_admitted_call_only` |
| Quotas, allocation failures and cleanup | `resource_boundaries_install_failures_and_cleanup`, `injected_allocation_failures_release_charges_and_allow_retry`, `concurrent_descriptor_creation_respects_process_quota` |
| Root checks and snapshots | `proc_snapshots_permissions_truncation_offsets_and_registry_discovery`, `proc_validation_rejects_oversized_non_utf8_and_read_only_changes` |
| Syscall ABI, malformed requests, copy failures | `syscall_*`, `every_receive_copy_boundary_retains_the_result` |
| Dup/fork/exec ownership | `inherited_and_exec_closed_descriptors_obey_policy_and_accounting` |
| Configuration parsing and continue-on-error loading | `sysctl_parse::tests::*` |
| Seeded parser/operation campaigns | `deterministic_policy_parser_and_socket_header_fuzz_regressions`, `deterministic_session_sequence_fuzz_matches_message_model` |

Commands:

- `make crypto-host-test`: primitive, policy, socket, memory, and settings tests.
- `make crypto-fuzz`: bounded seeded campaigns, offline and reproducible. These
  are not coverage-guided libFuzzer campaigns.
- `make crypto-miri`: interpret ownership/copy-failure tests and settings parsing;
  large buffers and longer stress campaigns run natively.
- `make crypto-test`: BIOS and UEFI guest checks, enabled on four CPUs with no
  networking and compiled out on both boot paths. Exercises HashSession, sysctl
  CLI/loader, root checks, bad user pointers, revocation, and concurrent threads.

For a restricted host where QEMU cannot write `/var/tmp`, create a dedicated
writable directory and run with e.g. `TMPDIR=/tmp/saeos-qemu make crypto-test`.
The directory must exist. QEMU may redirect a literal `/tmp` to `/var/tmp`.

Functional tests and Miri do not prove absence of side channels or edge cases.
The TLS protocol, certificate validation, P-256/RSA, and hardware acceleration
remain outside this implementation.

## AEAD verification data

All fixtures are vendored; normal tests use no network or Python crypto libraries.
`tests/vectors/provenance.json` pins Wycheproof to revision
`c0cfeee0654850a5f407628a00381e6e685227cd`, with hashes and its Apache license.
The tests execute all 383 cases within our supported parameter domain (316
ChaCha20-Poly1305 and 67 AES-GCM). The remaining 258 cases are explicitly outside
that domain: 9 ChaCha cases with unsupported nonce/tag sizes and 249 AES cases
with non-128-bit keys or non-96-bit IVs. Raw socket tests reject unsupported
key, nonce, and tag sizes; no unsupported valid case is treated as a valid input.

The NIST CAVS 14.0 encrypt/decrypt response files are pinned, compressed, and
hashed in `nist-provenance.json`, obtained from the pyca mirror after the NIST
server rejected the download. Tests run all 750 cases for 128-bit keys, 96-bit
IVs, and 128-bit tags, including FAIL cases. The 15000 cases with other IV/tag
parameters are counted and excluded. Mirror licensing is preserved alongside
these files. The fixtures provide correctness checks, not CAVP certification.

Another 224 deterministic boundary cases come from Python cryptography/OpenSSL.
`reference.json` records the generator, seed, oracle version, and fixture hash.
`python3 scripts/crypto-vectors.py --check` verifies hashes and translations using
only the standard library; regeneration requires Python cryptography.

Native tests also cover every altered authentication component, empty and partial
blocks, counter/length limits without allocating huge buffers, metadata parsing,
short buffers, allocation/quota failures, revocation, copy failures at every
receive boundary, descriptor ownership, and seeded operation sequences.
`make aead-miri` interprets primitive unit tests and focused kernel output/auth
failure tests. Large buffers and complete vector corpora run natively.

References: [RFC 8439](https://www.rfc-editor.org/rfc/rfc8439.html),
[NIST GCM vectors](https://csrc.nist.gov/projects/cryptographic-algorithm-validation-program/cavp-testing-block-cipher-modes),
[Wycheproof](https://github.com/C2SP/wycheproof).

The SSH extraction additionally matches 72 ciphertext/tag golden digests from
baseline commit `e1effb43c002d584fd1a081f2326b01bbc7b042b` over packet lengths
4..40960 and sequence boundaries through u32::MAX. `openssh-provenance.json`
records the fixture formula and digest. This comparison tests wire compatibility
without keeping a duplicate production cipher implementation in the repository.

The optimized x86-64 arithmetic S-box assembly was inspected for conditional
jumps and indexed table loads; it contains no conditional jumps and uses fixed
stack spill offsets. This scoped inspection does not establish constant-time
behavior for every target or replace independent cryptographic review.

## Roadmap completion audit — 2026-12-11

All six implementation stages are present. The final audit removed the remaining
SSH and RNG secret wrappers and the RNG's SHA/HMAC compatibility module. Both
consumers now use the shared private `Secret` type, and the kernel DRBG calls
shared HMAC directly without changing generation boundaries or entropy policy.

| Stage | Implementation and verification |
| --- | --- |
| SHA-256 and userspace controls | Hash sockets, generic settings registry, nested proc entries, sysctl CLI, boot loader, wrappers, quotas, fault rollback, privilege checks, and irreversible revocation |
| HMAC and RNG | All seven RFC 4231 SHA-256 cases, independent empty/long-key references, original no-reseed/reseed NIST DRBG answers, request/reseed tests, and CPU/VirtIO/no-entropy guest checks |
| HKDF | All three RFC 5869 SHA-256 cases; independent references through 8160 bytes; empty salt/info/output, multipart info, and unchanged output on excess length |
| ChaCha20-Poly1305 | RFC, Wycheproof, and independent fixtures; malformed metadata, all authentication components, empty/partial blocks, counters, quotas, copy faults, and revocation |
| SSH consolidation | Shared SHA-512/X25519/Ed25519, shared entropy adapter and private secrets; unchanged packet construction, 72 legacy cipher golden digests, and complete OpenSSH BIOS/UEFI suites |
| AES-128-GCM | Portable arithmetic AES/GHASH; NIST, Wycheproof, and independent fixtures; same AEAD socket, policy, fault, and lifecycle checks |

Additional offline fixtures are pinned in `extra-provenance.json` and checked by
`scripts/crypto-extra-vectors.py --check`. They cover 386 NIST SHA-256/SHA-512
short/long messages with seeded partitions; all 210 Ed25519 and 518 X25519
Wycheproof cases; 134 generated SHA/HMAC/HKDF records; and 16 independent
Ed25519 signing records. Numeric DRBG answers were moved unchanged into a
checksummed fixture with their original source and baseline recorded.

`pinned_wycheproof_curve_acceptance_rules` explicitly rejects malformed signature
sizes before the fixed-size API, rejects small/mixed-order Ed25519 cases under
the existing verification rules, accepts RFC 7748 noncanonical/twist X25519
inputs, and rejects all-zero shared secrets. No curve vector is silently skipped.

Named boundary regressions include `length_limit_rejects_without_mutation` for
both SHA implementations, `secret_drop_wipes_owned_storage` (also run under
Miri), compile-fail checks against copying/cloning/formatting/private secret
access and wrong-sized HMAC tags, and
`unicode_whitespace_is_not_silently_normalized_in_policy_values`. The latter
failed before the ASCII-only policy fix and now passes on the host, under Miri,
and through real proc writes in guests.

### BIOS checks

Passed the complete crypto/sysctl gate with four CPUs and no IPv4 networking,
init configuration loading, interface-disabled boot, complete SSH suite, and
RNG suite (CPU, VirtIO, unavailable entropy, and network consumers).

### UEFI checks

Passed the same complete crypto/sysctl, init loading, disabled-interface, SSH,
and RNG gates. Both boot paths also build with just `serial,vga-text`, with
crypto sockets enabled and disabled.

### Host, interpreter, and Linux ABI checks

- 348 host-model tests and all 26 shared-crate unit/integration/doctests passed.
- The host test workflow, bounded seeded fuzz campaigns, crypto Miri gate,
  secret-destructor Miri check, and final policy/parser Miri regressions passed.
- Fixture integrity, formatting, and shared-crate strict Clippy checks passed.
  Wider strict Clippy checks still report existing unrelated TTY/pipe, model,
  and userspace display lints; those checks are not reported as passing.
- `make crypto-linux-abi-vm` passed against Linux 7.3.7 in a disposable QEMU
  guest: SHA-256/SHA-512/HMAC streaming, empty input, reuse, truncation, all 224
  AEAD reference records in both directions, AAD-prefix layout, and corrupted-tag
  `EBADMSG`. The host policy stayed at `crypto.af_alg_restrict=1` throughout.

The VM comparison requires a matching installed Linux kernel/modules, QEMU,
`modprobe`, `zstd`, and a C compiler with static libc. It creates a temporary
initramfs and adjusts policy only inside that guest. Use
`make crypto-linux-abi-vm KVM=false` for software emulation without KVM access.
`make crypto-linux-abi`
is also available on a host already permitting the required algorithms; it
does not change host policy. The socket subset follows Linux's documented
[hash](https://raw.githubusercontent.com/torvalds/linux/v6.12/crypto/algif_hash.c)
and [AEAD](https://raw.githubusercontent.com/torvalds/linux/v6.12/crypto/algif_aead.c)
contracts while retaining the documented restrictions and stronger failed-copy
and authentication-failure guarantees.

The optimized x86-64 S-box, GHASH multiplication loops, and Ed25519 scalar
multiplication were inspected: the S-box has no conditional jumps; GHASH's field
loops use fixed 128-iteration bounds; the scalar loop has a fixed bit-count
backedge. This is a scoped code review, not a timing proof for every build.
Coverage-guided fuzzing and independent cryptographic review remain useful
follow-up assurance work; the routine fuzz targets are bounded seeded campaigns.
TLS, certificates, P-256/RSA, hardware acceleration, and protected-key storage
remain the subsequent projects agreed in the roadmap.

The opt-in [OpenSSL userspace port](openssl.md) supplies third-party TLS and
verified HTTPS. It uses OpenSSL cryptography independently of these interfaces;
a native SAEOS TLS/certificate implementation remains a separate project.
