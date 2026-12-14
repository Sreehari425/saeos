#!/usr/bin/env python3
"""Generate a separate OpenSSL image manifest without altering the normal one."""

import json
import argparse
from pathlib import Path
import tomllib

ROOT = Path(__file__).resolve().parent.parent


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--dev", action="store_true")
    args = parser.parse_args()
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
    if args.dev:
        # Dev images ship /bin/bash: default `sae` to /bin/bash and list it in /etc/shells.
        dev_etc = ROOT / "target/dev-etc"
        dev_etc.mkdir(parents=True, exist_ok=True)
        passwd_lines = []
        for line in (ROOT / "initramfs/etc/passwd").read_text().splitlines():
            if line.startswith("sae:") and line.endswith(":/bin/sh"):
                line = line[: -len(":/bin/sh")] + ":/bin/bash"
            passwd_lines.append(line)
        dev_passwd = dev_etc / "passwd"
        dev_passwd.write_text("\n".join(passwd_lines) + "\n")
        dev_shells = dev_etc / "shells"
        dev_shells.write_text("# Valid login shells for SaeOS.\n/bin/sh\n/bin/bash\n")

        # Expand the base initramfs tree so /etc/passwd and /etc/shells can be overridden
        # without colliding with mkinitramfs's duplicate-path check.
        overrides = {
            "/etc/passwd": str(dev_passwd),
            "/etc/shells": str(dev_shells),
        }
        new_trees = []
        for entry in image.get("tree", []):
            if Path(entry["source"]).resolve() == (ROOT / "initramfs").resolve() and entry.get("target") == "/":
                base_dir = ROOT / "initramfs"
                for src in sorted(base_dir.rglob("*")):
                    if src.is_file():
                        rel = "/" + src.relative_to(base_dir).as_posix()
                        image["file"].append(
                            dict(source=overrides.get(rel, str(src)), target=rel, mode=0o644)
                        )
            else:
                new_trees.append(entry)
        image["tree"] = new_trees

        image.setdefault("directory", []).append(dict(target="/tmp", mode=0o777))
        stage = "target/native-toolchain/stage"
        for name in ["clang", "ld.lld", "ar", "ranlib"]:
            file(f"{stage}/bin/{name}", f"/bin/{name}", 0o755)
        file(f"{stage}/bin/ar", "/bin/llvm-ar", 0o755)
        file(f"{stage}/bin/ranlib", "/bin/llvm-ranlib", 0o755)
        runtime = "target/saeos-sdk/lib"
        loader = "ld-saeos-x86_64.so.1"
        file(f"{runtime}/{loader}", f"/lib/{loader}", 0o755)
        file(f"{runtime}/{loader}", "/lib/ld.so", 0o755)
        file(f"{runtime}/{loader}", "/bin/ldd", 0o755)
        file(f"{runtime}/libc.so.1", "/lib/libc.so.1", 0o755)
        for name in ["Scrt1.o", "crt-dso.o"]:
            file(f"{runtime}/{name}", f"/usr/lib/{name}")
        for name in ["c", "dl", "m", "pthread"]:
            file(f"{runtime}/guest-lib.so", f"/usr/lib/lib{name}.so")
        for name in ["cc", "tar", "sha256sum"]:
            file(f"target/dev-tools/x86_64-saeos/release/{name}", f"/bin/{name}", 0o755)
        file("target/saeos-ports/bin/make", "/bin/make", 0o755)
        file("target/saeos-ports/bin/bash", "/bin/bash", 0o755)
        file("target/saeos-ports/bash/COPYING", "/usr/share/licenses/bash/COPYING")
        for name in ["awk", "chmod", "cmp", "cp", "expr", "grep", "od", "rmdir", "sed", "sort", "test", "tr"]:
            file(f"target/saeos-ports/bash-tools/{name}", f"/usr/libexec/saeos-bash/{name}", 0o755)
        for name in ["GNU-COPYING", "mawk-COPYING"]:
            file(f"target/saeos-ports/bash-tools/{name}", f"/usr/share/licenses/bash-build-tools/{name}")
        for name in ["bash-source.tar.gz", "bash-source.sha256"]:
            file(f"target/saeos-ports/bash/{name}", f"/usr/share/saeos-dev/bash/{name}")
        for name in ["configure-flags.sh", "native-build.sh"]:
            file(f"userspace/c-sdk/bash/{name}", f"/usr/share/saeos-dev/bash/{name}")
        file("userspace/c-sdk/coreutils/bootstrap-coreutils.sh", "/usr/share/saeos-dev/bootstrap-coreutils.sh", 0o755)
        file("userspace/c-sdk/coreutils/configure-flags.sh", "/usr/share/saeos-dev/coreutils/configure-flags.sh")
        for name in ["coreutils-source.tar.gz", "coreutils-source.sha256"]:
            file(f"target/saeos-ports/coreutils/{name}", f"/usr/share/saeos-dev/coreutils/{name}")
        file("target/saeos-ports/coreutils/COPYING", "/usr/share/licenses/coreutils/COPYING")
        file("target/saeos-ports/gnu-utils/gnu-utils-sources.sha256", "/usr/share/saeos-dev/gnu-utils/gnu-utils-sources.sha256")
        for pkg in ("diffutils", "patch", "gzip", "gawk", "which", "time", "bc", "ed", "m4", "findutils", "tar", "cpio"):
            file(f"target/saeos-ports/gnu-utils/{pkg}-source.tar.gz", f"/usr/share/saeos-dev/gnu-utils/{pkg}-source.tar.gz")
        file("target/saeos-ports/opendoas/bin/doas", "/bin/doas", 0o4755)
        file("configs/doas.conf", "/etc/doas.conf", 0o600)
        file("target/saeos-ports/opendoas/LICENSE", "/usr/share/licenses/opendoas/LICENSE")
        file("target/saeos-sdk/lib/libm.a", "/usr/lib/libm.a")
        file(f"{stage}/lib/saeos/libclang_rt.builtins.a", "/usr/lib/saeos/libclang_rt.builtins.a")
        tree(f"{stage}/lib/clang", "/usr/lib/clang")
        tree(f"{stage}/share/licenses/llvm", "/usr/share/licenses/llvm")
        file("userspace/c-sdk/llvm/lua.sha256", "/usr/share/saeos-dev/lua.sha256")
        file("userspace/c-sdk/lua.sh", "/usr/share/saeos-dev/lua.sh")
        file("userspace/c-sdk/bootstrap-lua.sh", "/usr/share/saeos-dev/bootstrap-lua.sh", 0o755)
        for source in ("lua-inspect.c", "lua-audit.c", "audit-bench.c", "lua-namespace.c", "namespace-demo.lua", "namespace-bench.c"):
            file(f"userspace/c-sdk/{source}", f"/usr/share/saeos-dev/{source}")
        file("docs/native-builds.md", "/usr/share/saeos-dev/README")
    lines = []
    for kind, items in image.items():
        for item in items:
            lines.append(f"[[{kind}]]")
            for key, value in item.items():
                lines.append(f"{key} = {json.dumps(value)}")
            lines.append("")
    name = "dev-image.toml" if args.dev else "openssl-image.toml"
    (ROOT / "target" / name).write_text("\n".join(lines))


if __name__ == "__main__":
    main()
