#!/usr/bin/env python3
"""Check clean cached builds, offline operation, relinking, and corrupt pins."""

import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import tomllib

ROOT = Path(__file__).resolve().parent.parent
PORT = ROOT / "userspace/c-sdk/openssl"
CACHE = ROOT / "target/saeos-ports"


def check_packaging():
    subprocess.run(["python3", str(ROOT / "scripts/openssl-image.py")], check=True)
    normal = tomllib.loads((ROOT / "initramfs.toml").read_text())
    optional = tomllib.loads((ROOT / "target/openssl-image.toml").read_text())
    regular = {entry["target"]: entry for entry in normal["file"]}
    files = {entry["target"]: entry for entry in optional["file"]}
    assert "/bin/openssl" not in regular
    assert "openssl-userspace" not in regular["/bin/curl"]["source"]
    assert "openssl-userspace" in files["/bin/curl"]["source"]
    assert files["/bin/openssl"]["source"] == str(CACHE / "bin/openssl")
    assert files["/etc/ssl/cert.pem"]["source"] == str(
        CACHE / "distfiles/cacert-2026-12-03.pem"
    )
    assert all(
        not item.get("test")
        and not item.get("target", "").startswith("/test/")
        and "openssl-fixture" not in item.get("source", "")
        and "upstream-tests" not in item.get("source", "")
        for items in optional.values()
        for item in items
    )
    symbols = subprocess.check_output(
        ["llvm-nm", "--defined-only", str(ROOT / "target/saeos-sdk/lib/libc.a")],
        text=True,
    )
    assert "test_hooks" not in symbols
    assert "fail_allocation_after" not in symbols
    print("openssl: opt-in packaging and production hook exclusion PASS")


def main():
    check_packaging()
    # Only a disposable checkout of the port output is modified by these checks.
    with tempfile.TemporaryDirectory(prefix="build-check-", dir=CACHE) as tmp:
        work = Path(tmp)
        dist = work / "distfiles"
        dist.mkdir()
        for name in ["openssl-3.5.10.tar.gz", "cacert-2026-12-03.pem"]:
            shutil.copyfile(CACHE / "distfiles" / name, dist / name)
        tools = work / "offline-bin"
        tools.mkdir()
        curl = tools / "curl"
        curl.write_text("#!/bin/sh\necho 'unexpected network access' >&2\nexit 99\n")
        curl.chmod(0o755)
        env = dict(os.environ, PATH=f"{tools}:{os.environ['PATH']}")
        sdk = work / "sdk"
        shutil.copytree(ROOT / "target/saeos-sdk", sdk)

        def recipe(name, expected=0):
            args = ["bash", str(PORT / name)]
            if name == "build.sh":
                args += [str(sdk)]
            args += [str(work)]
            result = subprocess.run(args, env=env, text=True, capture_output=True)
            if result.returncode != expected:
                raise RuntimeError(f"{name}: {result.stdout}\n{result.stderr}")
            return result

        recipe("build.sh")
        recipe("ca.sh")
        binary = work / "bin/openssl"
        subprocess.run(
            [str(ROOT / "scripts/check-user-elf.sh"), str(binary)], check=True
        )
        before = binary.stat().st_mtime_ns
        # A refreshed libc archive must cause the CLI to be relinked even
        # though the upstream object files are already cached.
        os.utime(sdk / "lib/libc.a", None)
        recipe("build.sh")
        if binary.stat().st_mtime_ns <= before:
            raise RuntimeError("cached CLI was not relinked after libc changed")
        for script, archive in [
            ("build.sh", "openssl-3.5.10.tar.gz"),
            ("ca.sh", "cacert-2026-12-03.pem"),
        ]:
            (dist / archive).write_bytes(b"deliberately corrupt test cache\n")
            result = recipe(script, expected=1)
            if "did NOT match" not in result.stderr:
                raise RuntimeError(
                    f"{script} failed for the wrong reason: {result.stderr}"
                )
        print("openssl: clean offline build, libc relink, corrupt archives PASS")


if __name__ == "__main__":
    main()
