#!/usr/bin/env python3
"""Exercise the opt-in SaeOS server with the host's OpenSSH client."""

import contextlib
import errno
import fcntl
import os
from pathlib import Path
import pty
import re
import secrets
import select
import signal
import socket
import struct
import subprocess
import sys
import tempfile
import termios
import time

from ssh_image import key, overlay, password_hash, public


PROMPT = b"saeos:/home/sae$ "
NETWORK = "loglevel=warn net=static net.addr=10.0.2.15/24 net.gateway=10.0.2.2"


def provision(directory, base):
    host, client, wrong = [key(directory, name) for name in ("host", "client", "wrong")]
    password = secrets.token_urlsafe(24)
    hash_record = password_hash(password.encode())
    config = Path("initramfs/etc/saeos/sshd/config").read_text()
    files = {
        "/etc/shadow": (f"sae:{hash_record}\nroot:{hash_record}\n_sshd:!\n", 0o600),
        "/etc/saeos/sshd/config": (config + "allow root publickey,password\n", 0o644),
        "/etc/saeos/sshd/host_ed25519_key": (host.read_text(), 0o600),
        "/etc/saeos/sshd/authorized_keys/sae": (public(client), 0o644),
        "/etc/saeos/sshd/authorized_keys/root": (public(client), 0o644),
    }
    image = overlay(directory, base, "ssh", files)
    files["/etc/shadow"] = (Path("configs/console.shadow").read_text(), 0o600)
    demo = overlay(directory, base, "demo", files)
    known = directory / "known_hosts"
    known.write_text(f"saeos-ssh-test {public(host)}")
    known.with_name("wrong_known_hosts").write_text(f"saeos-ssh-test {public(wrong)}")
    return image, demo, client, wrong, known, password


def reserve_port():
    with socket.socket() as reservation:
        reservation.bind(("127.0.0.1", 0))
        return reservation.getsockname()[1]


class Reader:
    def __init__(self, fd, label):
        self.fd = fd
        self.label = label
        self.pending = b""

    def expect(self, marker, timeout=15):
        deadline = time.monotonic() + timeout
        while marker not in self.pending:
            left = deadline - time.monotonic()
            if left <= 0 or not select.select([self.fd], [], [], left)[0]:
                raise AssertionError(f"{self.label}: no {marker!r}, tail {self.pending[-4000:]!r}")
            try:
                chunk = os.read(self.fd, 32768)
            except OSError as error:
                if error.errno != errno.EIO:
                    raise
                chunk = b""
            if not chunk:
                raise AssertionError(f"{self.label}: closed waiting for {marker!r}, tail {self.pending[-4000:]!r}")
            self.pending += chunk
            if len(self.pending) > 1024 * 1024:
                raise AssertionError(f"{self.label}: output limit while waiting for {marker!r}")
        consumed, self.pending = self.pending.split(marker, 1)
        return consumed + marker


@contextlib.contextmanager
def guest(runner, image, *, enabled=True, entropy=True, expect=None):
    port = reserve_port()
    argv = [*runner, "-m", "2G", "-display", "none", "-monitor", "none",
            "-cpu", "max" if entropy else "max,-rdrand",
            "-netdev", f"user,id=sshnet,ipv6=off,hostfwd=tcp:127.0.0.1:{port}-:22",
            "-device", "e1000,netdev=sshnet,mac=52:54:00:12:34:56"]
    cmdline = NETWORK + (" saeos.sshd=on" if enabled else "")
    env = {**os.environ, "INITRAMFS": str(image), "CMDLINE": cmdline}
    with subprocess.Popen(argv, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          stderr=subprocess.STDOUT, start_new_session=True) as vm:
        reader = Reader(vm.stdout.fileno(), "guest serial")
        try:
            reader.expect(expect or (b"sshd: listening on 10.0.2.15:22" if enabled else PROMPT), timeout=40)
            yield vm, reader, port
        except BaseException:
            # Preserve the server side of a failed regression before teardown.
            while select.select([vm.stdout], [], [], 0)[0]:
                chunk = os.read(vm.stdout.fileno(), 32768)
                if not chunk:
                    break
                reader.pending = (reader.pending + chunk)[-32768:]
            print(f"guest serial failure tail: {reader.pending!r}", file=sys.stderr, flush=True)
            raise
        finally:
            if vm.poll() is None:
                os.killpg(vm.pid, signal.SIGTERM)
                try:
                    vm.wait(timeout=6)
                except subprocess.TimeoutExpired:
                    os.killpg(vm.pid, signal.SIGKILL)
                    vm.wait()


def ssh_options(port, known, identity, *, user="sae", method="publickey", trace=None):
    debug = ["-v", "-E", str(trace)] if trace is not None else []
    return ["ssh", *debug, "-F", "/dev/null", "-tt", "-p", str(port),
            "-o", f"UserKnownHostsFile={known}", "-o", "HostKeyAlias=saeos-ssh-test",
            "-o", "StrictHostKeyChecking=yes", "-o", "ConnectTimeout=8",
            "-o", "IdentitiesOnly=yes", "-o", f"PreferredAuthentications={method}",
            "-o", "NumberOfPasswordPrompts=1", "-o", "RekeyLimit=64K",
            "-i", str(identity), f"{user}@127.0.0.1"]


@contextlib.contextmanager
def client(options):
    main, slave = pty.openpty()
    try:
        resize(main, 28, 92)
        env = {**os.environ, "TERM": "xterm"}
        def controlling_terminal():
            os.setsid()
            fcntl.ioctl(0, termios.TIOCSCTTY, 0)
        with subprocess.Popen(options, env=env, stdin=slave, stdout=slave, stderr=slave,
                              preexec_fn=controlling_terminal) as ssh:
            os.close(slave)
            slave = None
            try:
                yield ssh, Reader(main, "OpenSSH"), main
            finally:
                if ssh.poll() is None:
                    ssh.kill()
                    ssh.wait(timeout=10)
    finally:
        os.close(main)
        if slave is not None:
            os.close(slave)


def resize(fd, rows, cols):
    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))


def command(reader, fd, text, marker=PROMPT):
    os.write(fd, text.encode() + b"\n")
    return reader.expect(marker)


def pts_entries(reader, fd):
    return re.findall(rb"^(\d+)\r?$", command(reader, fd, "ls /dev/pts"), re.MULTILINE)


def rejected(port, known, identity, user):
    options = ssh_options(port, known, identity, user=user)
    run = subprocess.run(options, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                         stderr=subprocess.STDOUT, timeout=15)
    assert run.returncode == 255 and b"Permission denied" in run.stdout, run.stdout


def no_ssh(port):
    # QEMU accepts the host connection before its guest-side handshake. With
    # a cold ARP cache the first SYN can wait for retransmission (observed at
    # 6.5 s). Retry with fresh connections, but require an actual refusal or
    # closure: a silent or unreachable guest must never count as a pass.
    deadline = time.monotonic() + 8
    while (left := deadline - time.monotonic()) > 0:
        try:
            with socket.create_connection(("127.0.0.1", port), timeout=min(2, left)) as connection:
                left = deadline - time.monotonic()
                if left <= 0:
                    break
                connection.settimeout(min(2, left))
                data = connection.recv(255)
                # Even one byte may be the start of a fragmented SSH banner.
                assert not data, f"unexpected listener data: {data!r}"
                return
        except (ConnectionResetError, ConnectionRefusedError):
            return
        except TimeoutError:
            continue
    raise AssertionError("SSH absence probe timed out without a refusal or closure")


def unexpected_first_message(port):
    with socket.create_connection(("127.0.0.1", port), timeout=3) as connection:
        connection.settimeout(4)
        # SSH_MSG_IGNORE is a valid transport message but is outside the
        # allowed first-exchange sequence on this strictly ordered server.
        ignore = struct.pack(">IBBI", 12, 6, 2, 0) + bytes(6)
        connection.sendall(b"SSH-2.0-SaeOSFixture\r\n" + ignore)
        count = 0
        try:
            while data := connection.recv(8192):
                count += len(data)
                assert count <= 16384
        except ConnectionResetError:
            pass


def basic(port, known, client_key, wrong, password):
    unexpected_first_message(port)
    rejected(port, known, wrong, "sae")
    rejected(port, known, client_key, "root")
    options = ssh_options(port, known.with_name("wrong_known_hosts"), client_key)
    bad_host = subprocess.run(options, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=12)
    assert bad_host.returncode == 255 and b"Host key verification failed" in bad_host.stdout, bad_host.stdout
    command_login = subprocess.run(ssh_options(port, known, client_key) + ["id"],
                                   stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                                   stderr=subprocess.STDOUT, timeout=12)
    assert command_login.returncode == 255 and b"exec request failed" in command_login.stdout, command_login.stdout
    with client(ssh_options(port, known, client_key, method="password")) as (ssh, reader, fd):
        reader.expect(b"password:")
        os.write(fd, b"bad-fixture-password\n")
        assert ssh.wait(timeout=10) == 255, "bad password authenticated"
    with client(ssh_options(port, known, client_key, user="root", method="password")) as (ssh, reader, fd):
        reader.expect(b"password:")
        os.write(fd, password.encode() + b"\n")
        assert ssh.wait(timeout=10) == 255, "UID 0 authenticated"
    with client(ssh_options(port, known, client_key, method="password")) as (ssh, reader, fd):
        reader.expect(b"password:")
        os.write(fd, password.encode() + b"\n")
        assert password.encode() not in reader.expect(PROMPT)
        command(reader, fd, "exit 17", b"closed")
        assert ssh.wait(timeout=8) == 17
    with client(ssh_options(port, known, client_key)) as (ssh, reader, fd):
        reader.expect(PROMPT)
        identity = command(reader, fd, "id")
        assert all(value in identity for value in (b"uid=1000(sae)", b"gid=1000(sae)", b"video", b"sound")), identity
        directory = command(reader, fd, "pwd")
        assert b"/home/sae" in directory, directory
        assert b"Permission denied" in command(reader, fd, "cat /etc/shadow")
        os.write(fd, b"sleep 30\n")
        reader.expect(b"sleep 30")
        time.sleep(0.25)
        os.write(fd, b"\x03")
        reader.expect(PROMPT, timeout=5)
        status = command(reader, fd, "echo $?")
        assert re.search(rb"\r?\n130\r?\n", status), status
        command(reader, fd, "exit 42", b"closed")
        assert ssh.wait(timeout=8) == 42


def relay(reader, fd):
    length = 128 * 1024
    todo = memoryview(b"X" * length)
    received = bytearray(reader.pending)
    reader.pending = b""
    os.set_blocking(fd, False)
    try:
        deadline = time.monotonic() + 20
        while todo or len(received) < length:
            left = deadline - time.monotonic()
            if left <= 0:
                raise AssertionError(f"PTY relay stalled ({len(todo)} unsent, {len(received)} received)")
            readable, writable, _ = select.select([fd], [fd] if todo else [], [], left)
            if writable:
                try:
                    todo = todo[os.write(fd, todo[:8192]):]
                except BlockingIOError:
                    pass
            if readable:
                try:
                    received.extend(os.read(fd, 32768))
                except BlockingIOError:
                    pass
                except OSError as error:
                    raise AssertionError(
                        f"PTY relay closed ({len(todo)} unsent, {len(received)} received): "
                        f"tail={bytes(received[-256:])!r}"
                    ) from error
        assert received[:length] == b"Y" * length, received[:128]
        reader.pending = bytes(received[length:])
    finally:
        os.set_blocking(fd, True)
    reader.expect(b"relay done")
    reader.expect(PROMPT)


def advanced(port, known, identity):
    options = ssh_options(port, known, identity)
    trace = known.with_name("relay-openssh.log")
    relay_options = ssh_options(port, known, identity, trace=trace)
    with client(options) as (_, first, a), client(relay_options) as (second, other, b):
        first.expect(PROMPT)
        other.expect(PROMPT)
        command(other, b, "/test/bin/usertest ssh-window", b"initial: 92x28")
        resize(b, 41, 117)
        other.expect(b"resized: 117x41")
        other.expect(PROMPT)
        # A fresh connection has room for exactly two more workers.
        with contextlib.ExitStack() as stack:
            for _ in range(2):
                connection = stack.enter_context(socket.create_connection(("127.0.0.1", port), timeout=2))
                connection.settimeout(3)
                with connection.makefile("rb") as wire:
                    assert wire.readline(255) == b"SSH-2.0-SaeOS\r\n"
            no_ssh(port)
            assert b"/home/sae" in command(first, a, "pwd")
        # Repeated full-duplex transfers exercise immediate successive rekeys:
        # queued channel data can exhaust the next 64 KiB key budget at once.
        for _ in range(3):
            before = trace.read_text().count("SSH2_MSG_NEWKEYS received")
            command(other, b, "/test/bin/usertest ssh-relay", b"relay ready\n")
            try:
                relay(other, b)
            except BaseException:
                print(f"OpenSSH relay trace:\n{trace.read_text()[-12000:]}", file=sys.stderr, flush=True)
                raise
            assert trace.read_text().count("SSH2_MSG_NEWKEYS received") > before, "relay never rekeyed"
        os.write(b, b"sleep 30\n")
        other.expect(b"sleep 30")
        time.sleep(0.25)
        second.kill()
        second.wait(timeout=6)
        # Inspect devfs from the surviving session and allow hangup/reaping.
        deadline = time.monotonic() + 8
        while True:
            entries = pts_entries(first, a)
            if len(entries) == 1:
                break
            assert time.monotonic() < deadline, entries
            time.sleep(0.15)
        assert b"/home/sae" in command(first, a, "pwd")


def numbering(port, known, identity):
    options = ssh_options(port, known, identity)
    with client(options) as (ssh, first, a):
        first.expect(PROMPT)
        assert pts_entries(first, a) == [b"0"]
        for _ in range(2):
            with client(options) as (second, other, b):
                other.expect(PROMPT)
                assert pts_entries(first, a) == [b"0", b"1"]
                command(other, b, "exit", b"closed")
                assert second.wait(timeout=8) == 0
            deadline = time.monotonic() + 8
            while (entries := pts_entries(first, a)) != [b"0"]:
                assert time.monotonic() < deadline, entries
                time.sleep(0.15)
        command(first, a, "exit", b"closed")
        assert ssh.wait(timeout=8) == 0


def main(argv):
    base = Path(os.environ["INITRAMFS"])
    with tempfile.TemporaryDirectory(prefix="saeos-ssh-") as temporary:
        directory = Path(temporary)
        image, demo, identity, wrong, known, password = provision(directory, base)
        with guest(argv, image) as (_, _, port):
            basic(port, known, identity, wrong, password)
            advanced(port, known, identity)
        with guest(argv, image) as (_, _, port):
            numbering(port, known, identity)
        for attempt in range(3):
            with guest(argv, image, enabled=False) as (_, _, port):
                no_ssh(port)
            print(f"ssh-test: disabled listener cold-start probe {attempt + 1}/3 PASS", flush=True)
        with guest(argv, demo, expect=b"sshd: service configuration (Operation not permitted") as (_, _, port):
            no_ssh(port)
        with guest(argv, image, entropy=False, expect=b"sshd: server stopped (No such device") as (_, _, port):
            no_ssh(port)
    print("ssh-test: OpenSSH authentication, rekey, and PTY sessions PASS", flush=True)


if __name__ == "__main__":
    main(sys.argv[1:])
