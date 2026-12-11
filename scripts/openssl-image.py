#!/usr/bin/env python3
"""Generate a separate OpenSSL image manifest without altering the normal one."""

import json
from pathlib import Path
import tomllib

ROOT = Path(__file__).resolve().parent.parent


def main():
    image = tomllib.loads((ROOT / "initramfs.toml").read_text())
    image["file"] = [f for f in image["file"] if not f.get("test", False)]
    for group in image.values():
        for item in group:
            if "source" in item:
                item["source"] = str(ROOT / item["source"])
            if item.get("target") == "/bin/curl":
                item["source"] = str(
                    ROOT / "target/openssl-userspace/x86_64-saeos/release/curl"
                )

    def file(source, target, mode=0o644):
        image["file"].append(dict(source=str(ROOT / source), target=target, mode=mode))

    def tree(source, target):
        image.setdefault("tree", []).append(
            dict(source=str(ROOT / source), target=target)
        )

    file("target/saeos-ports/bin/openssl", "/bin/openssl", 0o755)
    tree("target/saeos-sdk/include", "/usr/include")
    tree("target/saeos-ports/openssl/usr/include/openssl", "/usr/include/openssl")
    for name in ["libcrypto.a", "libssl.a"]:
        file("target/saeos-ports/openssl/usr/lib/" + name, "/usr/lib/" + name)
    for name in ["libc.a", "crt1.o"]:
        file("target/saeos-sdk/lib/" + name, "/usr/lib/" + name)
    file("target/saeos-sdk/lib/user.ld", "/usr/lib/saeos/user.ld")
    file(
        "target/saeos-ports/openssl/LICENSE.txt",
        "/usr/share/licenses/openssl/LICENSE.txt",
    )
    file("target/saeos-ports/openssl/PORT.txt", "/usr/share/openssl/PORT.txt")
    file("userspace/c-sdk/openssl/openssl.cnf", "/etc/ssl/openssl.cnf")
    for target in ["/etc/ssl/cert.pem", "/etc/ssl/certs/ca-certificates.crt"]:
        file("target/saeos-ports/distfiles/cacert-2026-12-03.pem", target)
    lines = []
    for kind, items in image.items():
        for item in items:
            lines.append(f"[[{kind}]]")
            for key, value in item.items():
                lines.append(f"{key} = {json.dumps(value)}")
            lines.append("")
    (ROOT / "target/openssl-image.toml").write_text("\n".join(lines))


if __name__ == "__main__":
    main()
