#!/usr/bin/env python3
"""Generate offline Rust-readable vectors; --check requires only Python stdlib.
Upstream JSON/license/revision are pinned in tests/vectors/provenance.json.
Reference generation uses Python cryptography/OpenSSL only as a test oracle.
"""
import argparse
import gzip
import hashlib
import json
from pathlib import Path
import random

ROOT = Path(__file__).resolve().parents[1] / "shared/crypto/tests/vectors"


def wycheproof():
    rows = ["# algorithm\tid\tresult\tkey\tnonce\taad\tmessage\tciphertext\ttag\tflags"]
    counts = {}
    for algorithm, filename in [("chacha", "chacha20_poly1305_test.json"), ("aes", "aes_gcm_test.json")]:
        data = json.loads((ROOT / filename).read_text())
        counts[algorithm] = {"supported": 0, "unsupported": 0}
        for group in data["testGroups"]:
            for test in group["tests"]:
                supported = len(bytes.fromhex(test["key"])) == (32 if algorithm == "chacha" else 16) and len(bytes.fromhex(test["iv"])) == 12 and len(bytes.fromhex(test["tag"])) == 16
                counts[algorithm]["supported" if supported else "unsupported"] += 1
                rows.append("\t".join([algorithm, str(test["tcId"]), test["result"], *[test[field] for field in ["key", "iv", "aad", "msg", "ct", "tag"]], ",".join(test["flags"])]))
        assert sum(counts[algorithm].values()) == data["numberOfTests"]
    return "\n".join(rows) + "\n", counts


def nist():
    rows=["# algorithm\tid\tresult\tkey\tnonce\taad\tmessage\tciphertext\ttag\tflags"]
    counts={"supported":0,"unsupported":0}
    for name in ["gcmEncryptExtIV128.rsp.gz","gcmDecrypt128.rsp.gz"]:
        meta={};record={};number=0
        def finish():
            nonlocal record,number
            if "Count" not in record:return
            number+=1
            if meta.get("Keylen")==128 and meta.get("IVlen")==96 and meta.get("Taglen")==128:
                counts["supported"]+=1
                rows.append("\t".join(["aes",f"{name}-{number}","invalid" if "FAIL" in record else "valid",record["Key"],record["IV"],record["AAD"],record.get("PT",""),record["CT"],record["Tag"],"NIST-CAVS-14.0"]))
            else:counts["unsupported"]+=1
            record={}
        for line in gzip.decompress((ROOT/name).read_bytes()).decode("ascii").splitlines():
            line=line.strip()
            if not line:finish()
            elif line.startswith("#"):continue
            elif line.startswith("["):
                finish();key,value=line[1:-1].split("=",1);meta[key.strip()]=int(value)
            elif line=="FAIL":record["FAIL"]=True
            else:
                key,value=line.split("=",1);record[key.strip()]=value.strip()
        finish()
    return "\n".join(rows)+"\n",counts

def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    upstream = json.loads((ROOT / "provenance.json").read_text())
    for filename, expected in upstream["files"].items():
        assert hashlib.sha256((ROOT / filename).read_bytes()).hexdigest() == expected, filename
    legacy=json.loads((ROOT/"openssh-provenance.json").read_text())
    assert hashlib.sha256((ROOT/"openssh-legacy.txt").read_bytes()).hexdigest()==legacy["sha256"]
    source=json.loads((ROOT/"nist-provenance.json").read_text())
    for name,digest in source["files"].items():
        data=(ROOT/name).read_bytes()
        assert hashlib.sha256(data).hexdigest()==digest,name
        if name.endswith(".gz"):assert hashlib.sha256(gzip.decompress(data)).hexdigest()==source["uncompressed_sha256"][name]
    nist_vectors,nist_counts=nist()
    vectors, counts = wycheproof()
    if args.check:
        assert (ROOT / "wycheproof.tsv").read_text() == vectors
        assert (ROOT / "nist.tsv").read_text() == nist_vectors
        reference = json.loads((ROOT / "reference.json").read_text())
        assert hashlib.sha256((ROOT / "reference.tsv").read_bytes()).hexdigest() == reference["sha256"]
    else:
        import cryptography
        from cryptography.hazmat.primitives.ciphers.aead import AESGCM, ChaCha20Poly1305
        rng = random.Random(0x5AE05)
        rows = ["# algorithm\tid\tresult\tkey\tnonce\taad\tmessage\tciphertext\ttag\tflags"]
        for algorithm, implementation, size in [("chacha", ChaCha20Poly1305, 32), ("aes", AESGCM, 16)]:
            for length in [0, 1, 15, 16, 17, 63, 64, 65, 127, 128, 129, 255, 256, 257, 1024, 4096]:
                for aad_length in [0, 1, 15, 16, 17, 31, 32]:
                    key, nonce, aad, message = [rng.randbytes(n) for n in [size, 12, aad_length, length]]
                    result = implementation(key).encrypt(nonce, message, aad)
                    rows.append("\t".join([algorithm, f"{length}-{aad_length}", "valid", *[v.hex() for v in [key, nonce, aad, message, result[:-16], result[-16:]]], "Reference"]))
        reference = "\n".join(rows) + "\n"
        (ROOT / "wycheproof.tsv").write_text(vectors)
        (ROOT / "nist.tsv").write_text(nist_vectors)
        (ROOT / "reference.tsv").write_text(reference)
        (ROOT / "reference.json").write_text(json.dumps({"generator": "scripts/crypto-vectors.py", "seed": "0x5ae05", "oracle": "Python cryptography/OpenSSL", "cryptography_version": cryptography.__version__, "sha256": hashlib.sha256(reference.encode()).hexdigest()}, indent=2) + "\n")
    print("crypto vectors: PASS", counts, "NIST",nist_counts)


if __name__ == "__main__":
    main()
