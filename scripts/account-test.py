#!/usr/bin/env python3
"""Verify console login, account changes, and root recovery in QEMU."""

import os
from pathlib import Path
import re
import select
import shutil
import socket
import subprocess
import sys
import tempfile
import time


class Guest:
    def __init__(self, runner, image, cmdline="", monitor=None, shared=True, qemu_args=()):
        self.monitor = monitor
        if shared:
            cmdline = f"saeos.tty=shared {cmdline}".strip()
        self.process = subprocess.Popen(
            [*runner, "-m", "2G", "-display", "none", "-monitor",
             f"unix:{monitor},server,nowait" if monitor else "none",
             "-audiodev", "none,id=snd", "-device", "AC97,audiodev=snd", *qemu_args],
            env={**os.environ, "INITRAMFS": str(image), "CMDLINE": cmdline},
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
        )
        self.pending = b""
        self.log = bytearray()

    def __enter__(self):
        return self

    def __exit__(self, error_type, _error, _traceback):
        self.process.terminate()
        try:
            self.process.communicate(timeout=5)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.communicate()
        if error_type:
            sys.stderr.write(self.log.decode(errors="replace"))

    def read(self, timeout):
        if not select.select([self.process.stdout], [], [], timeout)[0]:
            return False
        chunk = os.read(self.process.stdout.fileno(), 65536)
        if not chunk:
            raise AssertionError(f"QEMU stopped unexpectedly ({self.process.poll()})")
        self.log.extend(chunk)
        self.pending += chunk
        return True

    def expect(self, marker, timeout=45):
        deadline = time.monotonic() + timeout
        while marker not in self.pending:
            if not self.read(max(0, deadline - time.monotonic())):
                raise AssertionError(f"missing output {marker!r}")
        output, self.pending = self.pending.split(marker, 1)
        return output

    def send(self, data):
        for byte in data:
            self.process.stdin.write(bytes([byte]))
            self.process.stdin.flush()
            time.sleep(0.01)

    def command(self, text, prompt):
        self.send(text.encode() + b"\r")
        return self.expect(prompt).replace(b"\r", b"")

    def keyboard(self, keys):
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as monitor:
            monitor.connect(str(self.monitor))
            for key in keys:
                monitor.sendall(f"sendkey {key} 30\n".encode())
                time.sleep(0.075)

    def keyboard_interrupt(self):
        self.keyboard(["ctrl-c"])

    def type_keyboard(self, text):
        punctuation = {
            " ": "spc", "\n": "ret", "-": "minus", "/": "slash",
            ">": "shift-dot", '"': "shift-apostrophe", "$": "shift-4",
            "?": "shift-slash", "=": "equal",
        }
        self.keyboard(punctuation.get(char, f"shift-{char.lower()}" if char.isupper() else char)
                      for char in text)


def line(output, expected):
    if not re.search(rb"^" + re.escape(expected) + rb"$", output, re.MULTILINE):
        raise AssertionError(f"missing line {expected!r} in {output!r}")


def expect_failed_logins(runner, image, diagnostic):
    with Guest(runner, image) as guest:
        guest.expect(diagnostic)
        guest.expect(diagnostic)
        assert b"saeos:" not in guest.log, "an invalid account opened a shell"


def overlay(directory, base, name, files, home="", modes=None):
    manifest = []
    for index, (target, contents) in enumerate(files.items()):
        source = f"{name}-{index}"
        (directory / source).write_text(contents)
        mode = (modes or {}).get(target, 0o644)
        manifest.append(f"[[file]]\nsource = '{source}'\ntarget = '{target}'\nmode = {mode:#o}\n")
    if home:
        manifest.append(f"[[directory]]\ntarget = '{home}'\nmode = 0o700\nuid = 1321\ngid = 1321\n")
    manifest_path = directory / f"{name}.toml"
    manifest_path.write_text("\n".join(manifest))
    additions = directory / f"{name}-additions.cpio"
    subprocess.run(["target/debug/mkinitramfs", "build", manifest_path, "-o", additions], check=True)
    result = directory / f"{name}.cpio"
    with result.open("wb") as output:
        for path in (base, additions):
            with path.open("rb") as source:
                shutil.copyfileobj(source, output)
    return result


def sign_in(guest, prompt):
    guest.command("sae", b"Password: ")
    output = guest.command("1234", prompt)
    assert b"1234" not in output, "password was echoed"


def password_login(runner, image, prompt, identity):
    with Guest(runner, image) as guest:
        guest.expect(b"login: ")
        for username, secret in (("sae", "wrong-fixture-password"), ("root", "1234")):
            guest.command(username, b"Password: ")
            output = guest.command(secret, b"Login incorrect")
            assert secret.encode() not in output, "password was echoed"
            assert prompt not in output, "rejected login opened a shell"
            guest.expect(b"login: ")

        sign_in(guest, prompt)
        output = guest.command("id", prompt)
        line(output, b"id")  # Terminal echo is enabled again.
        line(output, identity)
        assert b"Permission denied" in guest.command("cat /etc/shadow", prompt)
        output = guest.command("exit 0", b"login: ")
        assert prompt not in output, "password mode returned to an autologin shell"


def console_interrupts(guest, prompt):
    guest.command("export CONSOLE_TEST=same-shell", prompt)
    for action in ("sleep", "spin", "read", "wait"):
        guest.command(f"/test/bin/usertest foreground {action}", b"foreground ready")
        # Let the test reach its syscall or spin loop after printing readiness.
        time.sleep(0.15)
        if action == "read":
            guest.keyboard_interrupt()
        else:
            guest.send(b"\x03")
        assert b"killed by SIGINT" in guest.expect(prompt, timeout=5)
        line(guest.command("echo $?", prompt), b"130")

    guest.send(b"echo discarded")
    guest.expect(b"echo discarded")
    guest.send(b"\x03")
    assert b"^C" in guest.expect(prompt, timeout=5)
    line(guest.command("echo $?", prompt), b"130")
    line(guest.command('echo "$CONSOLE_TEST"', prompt), b"same-shell")
    assert b"No such file or directory" in guest.command("cat < /missing", prompt)
    line(guest.command("echo still-foreground", prompt), b"still-foreground")


def expect_file(guest, prompt, path, expected):
    deadline = time.monotonic() + 6
    while True:
        output = guest.command(f"cat {path}", prompt)
        if re.search(rb"^" + re.escape(expected) + rb"$", output, re.MULTILINE):
            return
        if time.monotonic() >= deadline:
            raise AssertionError(f"missing {expected!r} in {path}: {output!r}")
        time.sleep(0.1)


def keyboard_sign_in(guest):
    guest.type_keyboard("sae\n")
    # login flushes typeahead when it switches from username to password.
    time.sleep(0.25)
    guest.type_keyboard("1234\n")
    # The password verifier runs before the shell starts reading.
    time.sleep(1.5)


def split_terminals(runner, image, monitor, prompt, identity):
    with Guest(runner, image, "loglevel=warn", monitor=monitor, shared=False) as guest:
        guest.expect(prompt)
        line(guest.command("id", prompt), identity)
        line(guest.command('echo "$TERM"', prompt), b"vt100")
        guest.command("export SERIAL_SESSION=original", prompt)

        # This would create a file if tty1 were already a shell. At the
        # login prompt it is an unknown username. Cancel its password read.
        guest.type_keyboard("echo autologin > tty1-before\n")
        time.sleep(0.25)
        assert b"No such file" in guest.command("cat tty1-before", prompt)
        guest.type_keyboard("partial-secret")
        guest.keyboard_interrupt()
        time.sleep(1.1)

        keyboard_sign_in(guest)
        guest.type_keyboard('echo "$TERM" > tty1-term\n')
        expect_file(guest, prompt, "tty1-term", b"linux")
        assert b"echo autologin > tty1-before" not in guest.log
        assert b"partial-secret" not in guest.log
        assert b'echo "$TERM" > tty1-term' not in guest.log
        assert b"1234" not in guest.log

        guest.type_keyboard("/test/bin/usertest foreground tty1-sleep\n")
        expect_file(guest, prompt, "tty1-ready", b"ready")
        guest.command("/test/bin/usertest foreground sleep", b"foreground ready")
        time.sleep(0.15)
        guest.send(b"\x03")
        assert b"killed by SIGINT" in guest.expect(prompt, timeout=5)
        line(guest.command('echo "$SERIAL_SESSION $?"', prompt), b"original 130")

        # If serial Ctrl-C had also stopped the graphical sleep, its shell
        # would be ready to execute this command before the keyboard Ctrl-C.
        guest.type_keyboard("echo premature > tty1-premature\n")
        assert b"No such file" in guest.command("cat tty1-premature", prompt)
        guest.keyboard_interrupt()
        time.sleep(0.15)
        guest.type_keyboard('echo "$?" > tty1-status\n')
        expect_file(guest, prompt, "tty1-status", b"130")
        assert b"No such file" in guest.command("cat tty1-premature", prompt)

        guest.type_keyboard("logout\n")
        line(guest.command('echo "$SERIAL_SESSION"', prompt), b"original")
        time.sleep(0.3)
        keyboard_sign_in(guest)
        guest.type_keyboard("echo back > tty1-back\n")
        expect_file(guest, prompt, "tty1-back", b"back")

        guest.command("logout", b"login: ")
        guest.command("sae", b"Password: ")
        guest.send(b"serial-secret\x03")
        assert b"serial-secret" not in guest.expect(b"Login incorrect")
        guest.expect(b"login: ")
        guest.type_keyboard("echo still-here > tty1-still\n")
        sign_in(guest, prompt)
        expect_file(guest, prompt, "tty1-still", b"still-here")


def main(base, runner):
    with tempfile.TemporaryDirectory(prefix="saeos-accounts-") as temporary:
        directory = Path(temporary)
        alternative = overlay(directory, base, "renamed", {
            "/etc/passwd": "root:!:0:0:root:/:/bin/sh\nvisitor:!:1321:1321::/home/visitor:/bin/sh\n",
            "/etc/group": "root:!:0:\naudio:!:39:\ndisplay:!:54:\nvisitors:!:1321:\n",
            "/etc/saeos/console-user": "visitor\n",
            "/etc/saeos/devices": "/dev/fb0 display 0660\n/dev/dsp audio 0660\n",
        }, "/home/visitor")
        autologin = overlay(directory, base, "autologin", {"/etc/saeos/console-mode": "autologin\n"})
        invalid = overlay(directory, autologin, "invalid", {"/etc/saeos/console-user": "root\n"})
        malformed = overlay(directory, autologin, "malformed", {"/etc/passwd": "invalid account record\n"})
        shadow = Path("userspace/tests/shadow.fixture").read_text()
        password_image = overlay(directory, base, "password", {
            "/etc/saeos/console-mode": "password\n",
            "/etc/shadow": shadow,
        }, modes={"/etc/shadow": 0o600})

        prompt = b"saeos:/home/sae$ "
        identity = b"uid=1000(sae) gid=1000(sae) groups=1000(sae),10(wheel),29(sound),44(video)"
        with Guest(runner, base, monitor=directory / "console.sock") as guest:
            guest.expect(prompt)
            line(guest.command("id", prompt), identity)
            output = guest.command('echo "$HOME $USER $LOGNAME $SHELL $PATH $TERM"', prompt)
            line(output, b"/home/sae sae sae /bin/sh /bin:/sbin linux")
            line(guest.command("echo owned > note; cat note", prompt), b"owned")
            output = guest.command("echo forbidden > /etc/hello; cat /etc/hello", prompt)
            assert b"Permission denied" in output
            line(output, b"Hello from the SaeOS initramfs!")
            output = guest.command("/test/bin/usertest account-devices allowed", prompt)
            line(output, b"usertest: account devices PASS")
            output = guest.command("/bin/login --autologin", prompt)
            line(output, b"login: autologin requires UID 0")
            line(guest.command("echo $?", prompt), b"1")
            console_interrupts(guest, prompt)
            output = guest.command("logout", b"login: ")
            assert prompt not in output, "logout started another autologin shell"
            sign_in(guest, prompt)
            line(guest.command("id", prompt), identity)
            assert b"Permission denied" in guest.command("cat /etc/shadow", prompt)
            guest.command("logout", b"login: ")

        with Guest(runner, autologin) as guest:
            guest.expect(prompt)
            guest.command("exit 127", prompt)
            line(guest.command("id", prompt), identity)

        password_login(runner, password_image, prompt, identity)

        with Guest(runner, base, "init=/test/bin/usertest -- console-renew") as guest:
            guest.expect(b"usertest: console renewal PASS")

        with Guest(runner, base, "init=/test/bin/usertest -- login-refresh") as guest:
            guest.expect(prompt)
            line(guest.command("id", prompt), identity)
            guest.command("exit 0", prompt)
            line(guest.command("id", prompt), identity.removesuffix(b",44(video)"))
            guest.command("exit 0", b"usertest: login refresh PASS")

        prompt = b"saeos:/home/visitor$ "
        with Guest(runner, alternative) as guest:
            guest.expect(prompt)
            line(guest.command("id", prompt), b"uid=1321(visitor) gid=1321(visitors) groups=1321(visitors)")
            output = guest.command("/test/bin/usertest account-devices denied", prompt)
            line(output, b"usertest: account devices PASS")

        expect_failed_logins(runner, invalid, b'login: automatic console login is disabled for UID 0 ("root")')
        expect_failed_logins(runner, malformed, b"login: cannot load accounts and groups (Invalid argument)")

        prompt = b"saeos:/$ "
        with Guest(runner, invalid, "init=/bin/sh", shared=False) as guest:
            guest.expect(prompt)
            line(guest.command("id", prompt), b"uid=0(root) gid=0(root) groups=0(root)")
            # Root can switch to sae via su without a password.
            line(guest.command("su - sae -c id", prompt), identity)

        # Verify su authentication from non-root (reject wrong password, accept valid shadow hash).
        root_shadow = Path("userspace/tests/shadow.fixture").read_text()
        sae_hash = next(l.split(":", 1)[1] for l in root_shadow.splitlines() if l.startswith("sae:"))
        su_image = overlay(directory, base, "su-root", {
            "/etc/shadow": f"sae:{sae_hash}\nroot:{sae_hash}\n",
        }, modes={"/etc/shadow": 0o600})
        prompt = b"saeos:/home/sae$ "
        with Guest(runner, su_image) as guest:
            guest.expect(prompt)
            guest.send(b"su -c id\r")
            guest.expect(b"Password: ")
            guest.send(b"wrong\r")
            output = guest.expect(prompt)
            assert b"Authentication failure" in output, output
            guest.send(b"su -c id\r")
            guest.expect(b"Password: ")
            guest.send(b"1234\r")
            output = guest.expect(prompt).replace(b"\r", b"")
            line(output, b"uid=0(root) gid=0(root) groups=0(root)")

        prompt = b"saeos:/home/sae$ "
        split_terminals(runner, base, directory / "split.sock", prompt, identity)

    print(f"account-test: PASS ({runner[0]})")


def usb_keyboard(base, runner):
    controller = ("-device", "qemu-xhci,id=xhci")
    prompt = b"saeos:/home/sae$ "
    with tempfile.TemporaryDirectory(prefix="saeos-usb-keyboard-") as temporary:
        monitor = Path(temporary) / "qemu.sock"
        login_image = overlay(Path(temporary), base, "usb-password", {
            "/etc/saeos/console-mode": "password\n",
            "/etc/shadow": Path("userspace/tests/shadow.fixture").read_text(),
        }, modes={"/etc/shadow": 0o600})
        for extra in ((), ("-device", "usb-mouse,bus=xhci.0,usb_version=1")):
            with Guest(runner, login_image, qemu_args=controller + extra) as guest:
                guest.expect(b"login: ")
                if b"no supported USB keyboard found" not in guest.log:
                    guest.expect(b"no supported USB keyboard found")
                assert b"USB keyboard ready" not in guest.log

        keyboard = ("-device", "usb-kbd,bus=xhci.0,usb_version=1,id=keyboard")
        with Guest(runner, login_image, monitor=monitor, qemu_args=controller + keyboard) as guest:
            guest.expect(b"login: ")
            if b"USB keyboard ready" not in guest.log:
                guest.expect(b"USB keyboard ready")
            guest.type_keyboard("sae\n")
            guest.expect(b"Password: ")
            guest.type_keyboard("1234\n")
            assert b"1234" not in guest.expect(prompt)

            guest.type_keyboard("echo x")
            guest.keyboard(["backspace"])
            guest.type_keyboard("USBKey\n")
            line(guest.expect(prompt).replace(b"\r", b""), b"USBKey")

            guest.type_keyboard("/test/bin/usertest foreground sleep\n")
            guest.expect(b"foreground ready")
            guest.keyboard_interrupt()
            assert b"killed by SIGINT" in guest.expect(prompt, timeout=5)
            guest.type_keyboard("echo $?\n")
            line(guest.expect(prompt).replace(b"\r", b""), b"130")

            # Every key press and release completes a transfer. Cross the
            # producer and event ring boundaries, then verify another command.
            payload = "a" * 130
            guest.type_keyboard(f"echo {payload}\n")
            line(guest.expect(prompt).replace(b"\r", b""), payload.encode())
            with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as hmp:
                hmp.connect(str(monitor))
                hmp.sendall(b"device_del keyboard\n")
            guest.expect(b"USB keyboard disconnected")

        # With split terminals the USB-only kernel must create tty1 and route
        # keyboard input there, while the serial shell remains independent.
        with Guest(runner, base, monitor=monitor, shared=False,
                   qemu_args=controller + keyboard) as guest:
            guest.expect(prompt)
            if b"USB keyboard ready" not in guest.log:
                guest.expect(b"USB keyboard ready")
            keyboard_sign_in(guest)
            guest.type_keyboard('echo "$TERM" > usb-keyboard-term\n')
            expect_file(guest, prompt, "usb-keyboard-term", b"linux")

    print(f"usb-keyboard-test: PASS ({runner[0]})")


if __name__ == "__main__":
    if sys.argv[1] == "--usb-keyboard":
        usb_keyboard(Path(sys.argv[2]), sys.argv[3:])
    else:
        main(Path(sys.argv[1]), sys.argv[2:])
