# OpenSSL and HTTPS

The opt-in OpenSSL environment supplies OpenSSL 3.5.10, static development
libraries, and SAEOS's `curl` with verified HTTPS. Normal images retain the
plain HTTP client and do not download or link OpenSSL.

## Building and running

```sh
make openssl-port
make run IMAGE=openssl BOOT=bios KVM=false
# Or boot through UEFI:
make run IMAGE=openssl KVM=false
```

Enable E1000 and RTC in `make menuconfig`. The standard machine supplies an
E1000 user-mode network. Set `NET=none` before adding a custom network.

The host needs the existing C SDK toolchain (Clang, LLD, LLVM archive tools and
the pinned Rust toolchain), Perl, Make, patch, tar, and curl. The first opt-in
build downloads checksum-pinned OpenSSL and public-root archives. Subsequent
builds use `target/saeos-ports/distfiles` and can run offline. A hash mismatch
fails the build; archives are never silently updated.

Inside the image:

```sh
openssl version
curl https://example.com/
curl --cacert /path/to/private-ca.pem https://server.example/
```

`--cacert` replaces the public trust bundle for that request. HTTPS validates
the chain, certificate dates, and DNS name or IP identity; DNS connections send
SNI. A missing wall clock or unreadable/empty CA file is an error. TLS 1.2 is
the minimum version. The client handles partial I/O and OpenSSL's read/write
readiness requirements under the existing 30-second request deadline after DNS resolution.

The existing HTTP framing limits still apply: no redirects, compression,
chunked decoding, or HTTP/2. A truncated body or unexpected TLS EOF fails when
more response bytes are required. A complete Content-Length response does not
require waiting for peer closure. Close-delimited responses require TLS
close_notify, and successful requests send the client's close_notify.

The public roots are the 2026-12-03 Mozilla-derived PEM bundle from
<https://curl.se/ca/cacert-2026-12-03.pem>, licensed under MPL 2.0 as recorded
inside the bundle. Its SHA-256 is
`e356a5219f234da64b8589947e3a6f1ed9fc0906358c8d354d804bf3c0ff2f12`.
It is installed at `/etc/ssl/certs/ca-certificates.crt` and the OpenSSL default
`/etc/ssl/cert.pem`. Updating it requires explicitly updating the version and
hash in the port's CA recipe; there is no boot-time updater. PEM extraction
also does not reproduce every additional trust constraint used by browsers.

## Development interfaces

`make openssl-port` installs libraries and headers under
`target/saeos-ports/openssl/usr`. The opt-in image includes the C SDK headers,
OpenSSL headers, `libc.a`, `libssl.a`, `libcrypto.a`, startup object, and linker
script under `/usr`. OpenSSL's executable is `/bin/openssl`.

Cross-link C applications with the SDK compiler, placing libraries after the
application objects, in `libssl.a libcrypto.a` order. Rust applications can use
`libsaeos-openssl`, or the `libsaeos` `c-runtime` feature for direct FFI. Do not
link a second libc or C startup object into a Rust executable. The OpenSSL
wrapper is built only when coreutils enables `openssl-https`; its archives are
linked statically and its artifacts live in a separate Cargo target directory.

The pthread subset supports joinable creation/join/exit, self/equality,
normal/recursive/error-checking mutexes, condition variables (including default
realtime timed waits), read/write locks, once initialization, and 128 active
thread-specific keys. Destructors run outside the key-registry lock, with four
iterations, on normal Rust-thread return and pthread return/exit. Deleted key
IDs are not recycled, preventing stale values from becoming visible. Thread
creation and joining reclaim stack/TLS resources. Cancellation and detached
thread reclamation are not implemented; detached attributes return ENOTSUP.
`pthread_exit` is a foreign control transfer and must not bypass Rust frames
owning resources. Do not use OpenSSL after a multithreaded fork before exec.

The C socket interface supports IPv4 TCP and the existing IPv4 resolver,
blocking and nonblocking sockets, readiness waits, endpoint queries, SO_TYPE,
SO_ERROR, and SO_REUSEADDR. TCP_NODELAY=1 is consistent with the stack's
immediate-send policy; disabling it and other unimplemented socket options
fail explicitly. Address reuse permits rebinding a TIME_WAIT port without
allowing simultaneous conflicting listeners. IPv6 remains unsupported.

OpenSSL uses its own cryptography and seeds from `/dev/urandom`; it does not
require kernel crypto sockets. There are no dynamic libraries, engines,
provider modules, FIPS provider, QUIC/DTLS, secure heap, internal worker pool,
or assembly acceleration. Console password prompting is disabled; use explicit
password files/options. CLI `speed` is omitted; `rehash` reports unsupported
because the filesystem does not provide symbolic links. CLI elapsed-time
measurements do not claim CPU-time accounting.

## Verification

```sh
make openssl-test KVM=false
make openssl-build-test
make c-runtime-test c-sdk-test KVM=false
make headers_check
cargo test -p host-tests -p saeos-c-api-core -p mkheaders
```

On a restricted host, provide a writable QEMU temporary directory:

```sh
mkdir -p /tmp/saeos-openssl-qemu
TMPDIR=/tmp/saeos-openssl-qemu make openssl-test KVM=false
```

The OpenSSL gate uses local host TLS fixtures and four guest CPUs on BIOS and
UEFI. It covers SHA-256/AES-GCM known answers, concurrent crypto, shared-context
TLS handshakes and isolated error queues, mutex/condition/rwlock/once/TSD and
thread-exit behavior, CLI hashing/signing/verification and s_client/s_server, TLS 1.2/1.3 with
RSA/ECDSA certificates, DNS SNI,
certificate identity/date/trust rejection, exact fragmented-response downloads,
authenticated EOF, truncation, timeouts, guest-server interoperability, CPU and
VirtIO randomness, unavailable entropy, and unavailable wall-clock time.

Fixture keys and roots are generated only for the test image. They are never
added to the normal or distributable OpenSSL image. Tests require host Python
with TLS 1.3 support, host OpenSSL, and permission to create loopback sockets;
no public network is involved after the pinned archives are cached.

Selected unmodified upstream tests run inside SAEOS using the release's own
C test harness: `sha_test`, `aesgcmtest`, `errtest`, `x509_time_test`, and
`threadstest`. The thread suite uses upstream's RSA key, certificate-store,
and default-provider configuration fixtures. FIPS cases report their upstream
skips because FIPS is disabled. The build recipe uses the packaged library's
configuration and archives; `USE_TIMEGM` selects the harness's UTC conversion
path. The packaged build retains `no-tests`; the separate upstream-test recipe
builds only these verification executables, which never enter the distributable
image. This does not claim the entire upstream test suite passes.

`make c-runtime-test` enables fault injection only in its dedicated libc build.
It checks ENOMEM returns for explicit/lazy mutexes, conditions, read/write
locks, key/value registration, the thread registry, thread launch allocations,
and resolver results. It repeats stack/guard/TLS/clone failures and checks
that live allocation and thread-mapping counts return to their baselines, then
successfully creates and joins another thread. Normal SDK and OpenSSL images
do not enable these hooks. Resolver names and numeric formatting use bounded
stack buffers; remaining resolver allocations return errors on exhaustion.
The mixed-runtime test also checks TSD destructors on Rust-thread return and
exactly-once destruction of resources captured by failed Rust thread launches.

The OpenSSL gate also fails allocator callbacks at 100 initialization/context
allocation positions in fresh processes and checks heap and descriptor cleanup.
Its entropy executable wraps only its own OpenSSL device reads to exercise
short reads, delayed reads, intermittent EINTR, repeated EINTR, EOF, and hard
errors, without changing the installed libraries. Networking checks interrupt
blocking connect/read/write/accept/poll, preserve shared socket state across
dup/fork/close, and verify asynchronous failure and one-shot SO_ERROR reporting.
Additional pthread cases cover future timed waits, mutex reacquisition, key
quotas, deleted keys, and the four-iteration destructor limit.

`make openssl-build-test` builds from scratch with cached, checksum-verified
inputs and a network-denying curl shim. It checks static ELF output, relinking
after a libc refresh, and rejection of corrupt OpenSSL and CA archives in a
disposable output directory. It also checks the normal image's plain curl,
the opt-in image's public roots and exclusion of test fixtures, and absence of
fault-injection hooks in production libc.

The implementation scope is static cross-compilation, the documented pthread
and IPv4 compatibility subset, OpenSSL CLI/libraries, verified HTTPS curl, and
opt-in packaging. Dynamic linking, native compilation inside SAEOS, full POSIX,
IPv6, FIPS, detached-thread reclamation/cancellation, OpenSSL's worker pool,
and an independent SAEOS TLS implementation remain separate projects.

## Plan acceptance map

| Planned deliverable | Verification |
| --- | --- |
| Pinned, reproducible static cross-build | `openssl-build-test`: clean/offline build, archive rejection, libc relink; static ELF checks |
| Shared C runtime with separate startup | `c-runtime-test`, `c-sdk-test`, NASM/Make port tests |
| Joinable pthread subset and cleanup | Integration pthread cases, upstream `threadstest`, fault-injection resource baselines |
| IPv4 C networking compatibility | Blocking/nonblocking handshakes, interrupted calls, dup/fork inheritance, endpoints/SO_ERROR, TCP/peer regressions |
| OpenSSL libraries and useful CLI | Five selected upstream executables, crypto known answers, concurrent contexts/error queues, CLI sign/verify and both TLS directions |
| Verified HTTPS curl | TLS 1.2/1.3, RSA/ECDSA, chain/date/name/IP checks, CA overrides, SNI, fragmentation/EOF/truncation/deadlines |
| OS entropy and clock requirements | CPU/VirtIO/unavailable entropy, wrapped short/delayed/interrupted/error reads, no-RTC rejection |
| Opt-in development environment | Separate image and Cargo output, public-root pin, manifest isolation, production hook exclusion |

The upstream tests, allocator cleanup tests, and HTTPS cases are part of the
BIOS/UEFI `openssl-test` gate; runtime rollback uses its own BIOS/UEFI image.
