#!/usr/bin/env python3
"""Pinned curve/NIST fixtures and deterministic stdlib primitive references."""
import argparse
import gzip
import hashlib
import hmac
import json
from pathlib import Path
import random

ROOT = Path(__file__).resolve().parents[1] / "shared/crypto/tests/vectors"


def curves():
    rows = []
    for algorithm in ["ed25519", "x25519"]:
        source = json.loads((ROOT / f"{algorithm}_test.json").read_text())
        count = 0
        for group in source["testGroups"]:
            for case in group["tests"]:
                if algorithm == "ed25519":
                    values = [group["publicKey"]["pk"], case["msg"], case["sig"]]
                else:
                    values = [case["private"], case["public"], case["shared"]]
                rows.append("\t".join([algorithm, str(case["tcId"]), case["result"], *values, ",".join(case["flags"])]))
                count += 1
        assert count == source["numberOfTests"]
    return "\n".join(rows) + "\n"


def references():
    rng = random.Random(0x5AE051)
    rows = []
    for length in [0, 1, 55, 56, 63, 64, 65, 111, 112, 127, 128, 129, 1024, 65536]:
        message = rng.randbytes(length)
        for name in ["sha256", "sha512"]:
            rows.append("\t".join([name, "", message.hex(), "", hashlib.new(name, message).hexdigest()]))
        for keylen in [0, 1, 32, 63, 64, 65, 131]:
            key = rng.randbytes(keylen)
            rows.append("\t".join(["hmac", key.hex(), message.hex(), "", hmac.digest(key, message, "sha256").hex()]))
    for length in [0, 1, 31, 32, 33, 64, 255, 8160]:
        ikm, salt, info = [rng.randbytes(n) for n in [length % 97, length % 67, length % 131]]
        prk = hmac.digest(salt, ikm, "sha256")
        output, last = b"", b""
        for index in range(1, (length + 31) // 32 + 1):
            last = hmac.digest(prk, last + info + bytes([index]), "sha256")
            output += last
        rows.append("\t".join(["hkdf", salt.hex(), ikm.hex(), info.hex(), output[:length].hex()]))
    return "\n".join(rows) + "\n"


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--check", action="store_true")
    parser.add_argument("--generate-signatures", action="store_true")
    args = parser.parse_args()
    check = args.check
    if args.generate_signatures:
        import cryptography
        from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
        from cryptography.hazmat.primitives.serialization import Encoding, PublicFormat
        rows = []
        rng = random.Random(0xED25519)
        for length in [0, 1, 2, 31, 32, 63, 64, 65, 127, 128, 129, 255, 256, 257, 1024, 4096]:
            seed, message = rng.randbytes(32), rng.randbytes(length)
            key = Ed25519PrivateKey.from_private_bytes(seed)
            public = key.public_key().public_bytes(Encoding.Raw, PublicFormat.Raw)
            rows.append("\t".join(v.hex() for v in [seed, public, message, key.sign(message)]))
        data = ("\n".join(rows) + "\n").encode()
        (ROOT / "signing-reference.tsv").write_bytes(data)
        meta = json.loads((ROOT / "extra-provenance.json").read_text())
        meta["files"]["signing-reference.tsv"] = hashlib.sha256(data).hexdigest()
        meta["signing_reference"] = {"oracle": "Python cryptography/OpenSSL", "version": cryptography.__version__, "seed": "0xed25519", "generator": "scripts/crypto-extra-vectors.py --generate-signatures"}
        (ROOT / "extra-provenance.json").write_text(json.dumps(meta, indent=2) + "\n")
    provenance = json.loads((ROOT / "extra-provenance.json").read_text())
    for name, digest in provenance["files"].items():
        assert hashlib.sha256((ROOT / name).read_bytes()).hexdigest() == digest, name
    for name, content in [("curves.tsv", curves()), ("primitive-reference.tsv", references())]:
        if check:
            assert (ROOT / name).read_text() == content, name
        else:
            (ROOT / name).write_text(content)
    print("extra crypto vectors: provenance and translations PASS")


if __name__ == "__main__":
    main()
