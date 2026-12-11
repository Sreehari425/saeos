# OpenSSL and HTTPS

The opt-in OpenSSL environment supplies OpenSSL 3.5.10, static development
libraries, and SAEOS's `curl` with verified HTTPS. Normal images retain the
plain HTTP client and do not download or link OpenSSL.

## Building and running

```sh
make openssl-port
make run-openssl KVM=false
# Or boot through UEFI:
make run-openssl-uefi KVM=false
```

The run targets enable E1000 and RTC support and supply an E1000 user-mode
network by default. Override `OPENSSL_NET` when supplying your own networking
arguments.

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

This gate is an integration suite for the port, not a claim that the entire
upstream OpenSSL test suite passes. Upstream test binaries are disabled in the
packaged build. Native compilation inside SAEOS and an independent SAEOS TLS
implementation remain separate projects.
