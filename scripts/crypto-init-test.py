#!/usr/bin/env python3
"""Verify PID 1 loads policy before services and continues after bad entries."""
import os
from pathlib import Path
import select
import signal
import subprocess
import sys
import tempfile
import time

from ssh_image import overlay


def main():
    base = Path(os.environ.get("INITRAMFS", "target/initramfs-test.cpio"))
    with tempfile.TemporaryDirectory(prefix="saeos-crypto-init-") as temporary:
        image = overlay(Path(temporary), base, "crypto-init", {
            "/etc/sysctl.conf": (
                "# boot policy\ncrypto.max_request_bytes=17\nbroken\n"
                "crypto.unknown=1\ncrypto.max_request_bytes=33\n", 0o644),
            "/etc/saeos/devices": ("# no device permission changes in this fixture\n", 0o644),
            "/etc/saeos/ttys": ("/dev/ttyS0 vt100 autologin\n", 0o644),
        })
        env = {**os.environ, "INITRAMFS": str(image), "CMDLINE": "loglevel=warn"}
        command = [*sys.argv[1:], "-m", "2G", "-cpu", "max", "-nic", "none",
                   "-display", "none", "-monitor", "none"]
        vm = subprocess.Popen(command, env=env, stdin=subprocess.PIPE,
                              stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                              start_new_session=True)
        pending = b""

        def expect(marker):
            nonlocal pending
            deadline = time.monotonic() + 45
            while marker not in pending:
                remaining = deadline - time.monotonic()
                if remaining <= 0 or not select.select([vm.stdout], [], [], remaining)[0]:
                    raise AssertionError(f"missing {marker!r}: {pending[-3000:]!r}")
                data = os.read(vm.stdout.fileno(), 32768)
                if not data:
                    raise AssertionError(f"guest stopped before {marker!r}: {pending[-3000:]!r}")
                pending += data
                if len(pending) > 1024 * 1024:
                    raise AssertionError("guest output limit")
            _, pending = pending.split(marker, 1)

        try:
            expect(b"init: /etc/sysctl.conf:3: invalid assignment:")
            expect(b"init: /etc/sysctl.conf:4: crypto.unknown:")
            expect(b"init: sysctl configuration incomplete")
            expect(b"saeos:/home/sae$ ")
            vm.stdin.write(b"sysctl crypto.max_request_bytes\r")
            vm.stdin.flush()
            expect(b"crypto.max_request_bytes = 33")
            print("crypto-init-test: PASS", flush=True)
        finally:
            if vm.poll() is None:
                os.killpg(vm.pid, signal.SIGTERM)
                try:
                    vm.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    os.killpg(vm.pid, signal.SIGKILL)
                    vm.wait()


if __name__ == "__main__":
    main()
