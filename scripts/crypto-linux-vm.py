#!/usr/bin/env python3
"""Compare AF_ALG inside a disposable Linux guest; never alter host policy."""
import argparse
import hashlib
import hmac
from pathlib import Path
import platform
import stat
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]


def entry(name, data, mode, minor=0):
    name = name.encode() + b"\0"
    fields = [1, mode, 0, 0, 1, 0, len(data), 0, 0, 5 if minor else 0, minor, len(name), 0]
    header = b"070701" + "".join(f"{v:08x}" for v in fields).encode() + name
    return header + bytes(-len(header) % 4) + data + bytes(-len(data) % 4)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--tcg", action="store_true", help="Use software emulation instead of KVM")
    tcg = parser.parse_args().tcg
    kernel = Path("/lib/modules") / platform.release() / "vmlinuz"
    if not kernel.exists():
        raise SystemExit(f"A matching installed Linux kernel is required: {kernel}")
    with tempfile.TemporaryDirectory(prefix="saeos-linux-abi-") as temporary:
        temporary = Path(temporary)
        init = temporary / "init"
        subprocess.run(["cc", "-O2", "-Wall", "-Wextra", "-Werror", "-static", "-o", str(init), str(ROOT / "scripts/crypto-linux-init.c")], check=True)
        archive = bytearray()
        for directory in ["proc", "dev", "modules"]:
            archive += entry(directory, b"", stat.S_IFDIR | 0o755)
        archive += entry("dev/console", b"", stat.S_IFCHR | 0o600, minor=1)
        archive += entry("init", init.read_bytes(), stat.S_IFREG | 0o755)
        modules = []
        for name in ["algif_hash", "crypto_null", "ecb", "algif_aead", "gcm", "chacha", "chacha20poly1305", "aesni_intel"]:
            output = subprocess.check_output(["modprobe", "--show-depends", name], text=True)
            for line in output.splitlines():
                if line.startswith("insmod "):
                    path = Path(line.split()[1])
                    if path not in modules:
                        modules.append(path)
        names = []
        for index, module in enumerate(modules):
            data = subprocess.check_output(["zstd", "-q", "-d", "-c", str(module)]) if module.suffix == ".zst" else module.read_bytes()
            name = f"modules/{index}.ko"
            names.append("/" + name)
            archive += entry(name, data, stat.S_IFREG | 0o600)
        archive += entry("modules.txt", ("\n".join(names) + "\n").encode(), stat.S_IFREG | 0o600)
        hashes = []
        for name in ["sha256", "sha512", "hmac(sha256)"]:
            expected = [(hmac.digest(b"key", m, "sha256") if name.startswith("hmac") else hashlib.new(name, m).digest()).hex() for m in [b"", b"abc", b"stream", b"replacement"]]
            hashes.append(" ".join([name, *expected]))
        archive += entry("hashes.tsv", ("\n".join(hashes) + "\n").encode(), stat.S_IFREG | 0o600)
        archive += entry("reference.tsv", (ROOT / "shared/crypto/tests/vectors/reference.tsv").read_bytes(), stat.S_IFREG | 0o600)
        archive += entry("TRAILER!!!", b"", 0)
        image = temporary / "initramfs.cpio"
        image.write_bytes(archive)
        command = ["qemu-system-x86_64", "-accel", "tcg" if tcg else "kvm", "-cpu", "max" if tcg else "host", "-m", "512M", "-display", "none", "-monitor", "none", "-serial", "stdio", "-nic", "none", "-no-reboot", "-kernel", str(kernel), "-initrd", str(image), "-append", "console=ttyS0 rdinit=/init panic=1 quiet"]
        result = subprocess.run(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=90)
        output = result.stdout.decode(errors="replace")
        print(output, end="")
        if result.returncode or "Linux crypto ABI comparison PASS" not in output:
            raise SystemExit("Linux guest ABI comparison failed")


if __name__ == "__main__":
    main()
