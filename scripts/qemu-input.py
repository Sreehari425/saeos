#!/usr/bin/env python3
"""Type into a running QEMU guest once a marker appears in its log.

usage: qemu-input.py LOG MARKER keys MONITOR_SOCKET "h e l l o ret ..."
       qemu-input.py LOG MARKER serial FIFO "text with \\r and \\x7f escapes"
       qemu-input.py LOG '' screendumps QMP_SOCKET 'MARKER|/path/to/screen.ppm[|DEVICE[|HEAD]]...'

`keys` sends QEMU key names (`sendkey`, so the guest sees PS/2 scancodes)
through the monitor socket; `serial` writes bytes to the FIFO that feeds
the guest's serial port; `screendumps` saves each requested screen as a
PPM image once its marker appears. Waiting for the marker keeps the input
from arriving before the program reads it (UEFI firmware reads serial too).
"""
import json
import socket
import sys
import subprocess
import time

log_path, marker, mode, target, payload = sys.argv[1:6]


def wait_for_marker(marker):
    deadline = time.monotonic() + 120
    while time.monotonic() < deadline:
        with open(log_path, "rb") as log:
            contents = log.read()
        if marker.encode() in contents:
            return
        if b"qemu-exit: " in contents:
            break
        time.sleep(0.05)
    sys.exit(f"qemu-input: marker {marker!r} never appeared")


def connect(path):
    for _ in range(100):
        monitor = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        try:
            monitor.connect(path)
            return monitor
        except OSError:
            monitor.close()
            time.sleep(0.1)
    sys.exit(f"qemu-input: cannot reach the monitor at {path}")


def qmp(stream, command, **arguments):
    stream.write(json.dumps({"execute": command, "arguments": arguments}).encode() + b"\n")
    stream.flush()
    for line in stream:
        reply = json.loads(line)
        if "error" in reply:
            sys.exit(f"qemu-input: {command}: {reply['error']['desc']}")
        if "return" in reply:
            return
    sys.exit(f"qemu-input: QEMU disconnected during {command}")


if mode in ("keys", "serial"):
    wait_for_marker(marker)
    time.sleep(0.3)

if mode == "keys":
    monitor = connect(target)
    monitor.settimeout(0.2)
    for key in payload.split():
        monitor.sendall(f"sendkey {key}\n".encode())
        time.sleep(0.05)
        try:
            monitor.recv(65536)
        except socket.timeout:
            pass
    monitor.close()
elif mode == "serial":
    data = payload.encode().decode("unicode_escape").encode("latin-1")
    with open(target, "wb", buffering=0) as fifo:
        for byte in data:
            fifo.write(bytes([byte]))
            time.sleep(0.01)
elif mode == "dbus-resize":
    for line in payload.splitlines():
        mark, size = line.split("|", 1)
        console, width, height = size.split()
        wait_for_marker(mark)
        subprocess.run(
            ["gdbus", "call", "--session", "--dest", "org.qemu",
             "--object-path", f"/org/qemu/Display1/Console_{console}",
             "--method", "org.qemu.Display1.Console.SetUIInfo",
             "0", "0", "0", "0", width, height],
            check=True,
        )
elif mode == "key-steps":
    with connect(target) as monitor:
        monitor.settimeout(0.2)
        for line in payload.splitlines():
            marker, keys = line.split("|", 1)
            wait_for_marker(marker)
            time.sleep(0.3)
            for key in keys.split():
                monitor.sendall(f"sendkey {key}\n".encode())
                time.sleep(0.15)
                try:
                    monitor.recv(65536)
                except socket.timeout:
                    pass
elif mode == "screendumps":
    with connect(target) as monitor, monitor.makefile("rwb") as stream:
        monitor.settimeout(5)
        qmp(stream, "qmp_capabilities")
        previous_marker = None
        for line in payload.splitlines():
            if not line:
                continue
            marker, filename, *output = line.split("|")
            if len(output) > 2 or (len(output) == 2 and not output[0]):
                sys.exit(f"qemu-input: invalid output selector {output!r}")
            if marker != previous_marker:
                wait_for_marker(marker)
                previous_marker = marker
            arguments = {"filename": filename}
            if output and output[0]:
                head = 0
                if len(output) == 2:
                    try:
                        head = int(output[1])
                        if head < 0:
                            raise ValueError
                    except ValueError:
                        sys.exit(f"qemu-input: invalid head {output[1]!r}")
                arguments.update(device=output[0], head=head)
            qmp(stream, "screendump", **arguments)
else:
    sys.exit(f"qemu-input: unknown mode {mode}")
