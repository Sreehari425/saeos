#!/usr/bin/env python3
"""Exercise the documented AF_ALG subset against a real Linux kernel."""
import errno
import hashlib
import hmac
from pathlib import Path
import socket
import struct

SOL_ALG = 279


def parent(kind, algorithm, key=None):
    fd = socket.socket(socket.AF_ALG, socket.SOCK_SEQPACKET)
    try:
        fd.bind((kind, algorithm))
        if key is not None:
            fd.setsockopt(SOL_ALG, 1, key)
        return fd
    except BaseException:
        fd.close()
        raise


def hashes():
    for name in ["sha256", "sha512", "hmac(sha256)"]:
        key = b"key" if name.startswith("hmac") else None
        def expected(data):
            return hmac.digest(key, data, "sha256") if key else hashlib.new(name, data).digest()
        with parent("hash", name, key) as p, p.accept()[0] as op:
            op.sendmsg([b"a", b"b"], [], socket.MSG_MORE)
            op.send(b"c")
            short, _, flags, _ = op.recvmsg(7)
            assert short == expected(b"abc")[:7] and flags & socket.MSG_TRUNC
            assert op.recv(64) == expected(b"")
            op.send(b"discard")
            op.send(b"replacement")
            assert op.recv(64) == expected(b"replacement")
            op.send(b"stream", socket.MSG_MORE)
            op.send(b"")
            assert op.recv(64) == expected(b"stream")
    print("Linux AF_ALG: SHA256/SHA512/HMAC streaming, empty input, reuse and MSG_TRUNC PASS")


def aead():
    count = 0
    unavailable = set()
    vectors = Path(__file__).resolve().parents[1] / "shared/crypto/tests/vectors/reference.tsv"
    for line in vectors.read_text().splitlines():
        if line.startswith("#"):
            continue
        f = line.split("\t")
        name = "gcm(aes)" if f[0] == "aes" else "rfc7539(chacha20,poly1305)"
        if name in unavailable:
            continue
        key, nonce, aad, plain, ciphertext, tag = [bytes.fromhex(v) for v in f[3:9]]
        try:
            p = parent("aead", name, key)
        except OSError as error:
            if error.errno not in [errno.ENOENT, errno.EAFNOSUPPORT, errno.EPROTONOSUPPORT]:
                raise
            unavailable.add(name)
            print(f"Linux AF_ALG: {name} unavailable ({error}); source contract reviewed separately")
            continue
        with p:
            p.setsockopt(SOL_ALG, 5, None, 16)
            for encrypt, data, result in [(1, plain, ciphertext + tag), (0, ciphertext + tag, plain)]:
                with p.accept()[0] as op:
                    controls = [(SOL_ALG, 3, struct.pack("I", encrypt)),
                                (SOL_ALG, 2, struct.pack("I", 12) + nonce),
                                (SOL_ALG, 4, struct.pack("I", len(aad)))]
                    assert op.sendmsg([aad, data], controls) == len(aad) + len(data)
                    assert op.recv(len(aad) + len(result)) == aad + result
            count += 1
    print(f"Linux AF_ALG: {count} AEAD records checked for AAD-prefix encrypt/decrypt layout")


if __name__ == "__main__":
    policy = Path("/proc/sys/crypto/af_alg_restrict")
    if policy.exists() and policy.read_text().strip() != "0":
        raise SystemExit(
            "Linux ABI comparison unavailable: host crypto.af_alg_restrict="
            + policy.read_text().strip()
            + "; use a disposable Linux VM with the required AF_ALG algorithms enabled. "
            "The comparison does not change host policy."
        )
    hashes()
    aead()
