#!/usr/bin/env python3
"""Serve one fixed DNS name and ICMP Echo on a private QEMU Ethernet link."""

import os
import signal
import socket
import struct
import subprocess
import sys

GUEST = bytes.fromhex("525400123456")
PEER = bytes.fromhex("525400654321")
DNS = bytes([192, 0, 2, 53])
TARGET = bytes([192, 0, 2, 2])
QUESTION = b"\x04ping\x04test\x00\x00\x01\x00\x01"


def checksum(data):
    if len(data) % 2:
        data += b"\0"
    total = sum(word for (word,) in struct.iter_unpack("!H", data))
    while total > 0xFFFF:
        total = (total & 0xFFFF) + (total >> 16)
    return total ^ 0xFFFF


def ipv4(src, dest, protocol, payload):
    header = struct.pack("!BBHHHBBH4s4s", 0x45, 0, 20 + len(payload),
                         0, 0x4000, 64, protocol, 0, src, dest)
    header = header[:10] + struct.pack("!H", checksum(header)) + header[12:]
    return GUEST + PEER + b"\x08\x00" + header + payload


def answer(frame):
    if len(frame) < 14 or frame[6:12] != GUEST:
        return None
    kind, packet = frame[12:14], frame[14:]
    if kind == b"\x08\x06" and len(packet) >= 28 and packet[6:8] == b"\0\x01":
        ip = packet[24:28]
        if ip in (DNS, TARGET):
            return (GUEST + PEER + kind + packet[:6] + b"\0\x02"
                    + PEER + ip + GUEST + packet[14:18])
    if kind != b"\x08\x00" or len(packet) < 20 or packet[0] != 0x45:
        return None
    total = struct.unpack_from("!H", packet, 2)[0]
    if not 20 <= total <= len(packet) or checksum(packet[:20]):
        return None
    protocol, src, dest = packet[9], packet[12:16], packet[16:20]
    payload = packet[20:total]
    if protocol == 17 and dest == DNS and len(payload) >= 20:
        source_port, port, udp_len, _ = struct.unpack_from("!HHHH", payload)
        request = payload[8:]
        if port != 53 or udp_len != len(payload) or request[12:] != QUESTION:
            return None
        if checksum(src + dest + struct.pack("!BBH", 0, 17, udp_len) + payload):
            return None
        records = b"\xc0\x0c" + struct.pack("!HHIH", 1, 1, 30, 4) + TARGET
        response = request[:2] + struct.pack("!HHHHH", 0x8180, 1, 1, 0, 0) + QUESTION + records
        udp = struct.pack("!HHHH", 53, source_port, 8 + len(response), 0) + response
        return ipv4(DNS, src, 17, udp)
    if protocol == 1 and dest == TARGET and len(payload) >= 8:
        if payload[:2] != b"\x08\0" or checksum(payload):
            return None
        echo = bytes(4) + payload[4:]
        echo = echo[:2] + struct.pack("!H", checksum(echo)) + echo[4:]
        return ipv4(TARGET, src, 1, echo)
    return None


def serve(link):
    # QEMU's stream socket backend prefixes each Ethernet frame with a BE u32.
    with link.makefile("rb") as stream:
        while size_bytes := stream.read(4):
            if len(size_bytes) != 4:
                raise ValueError("incomplete frame length")
            size = struct.unpack("!I", size_bytes)[0]
            if not 14 <= size <= 1518:
                raise ValueError(f"invalid Ethernet frame size {size}")
            frame = stream.read(size)
            if len(frame) != size:
                raise ValueError("incomplete frame")
            response = answer(frame)
            if response is not None:
                link.sendall(struct.pack("!I", len(response)) + response)


def main(argv):
    if not argv:
        sys.exit("usage: net-peer.py RUNNER [QEMU options ...]")
    host, guest = socket.socketpair()
    with host, guest:
        fd = guest.fileno()
        command = argv + [
            "-netdev", f"socket,id=saenet,fd={fd}",
            "-device", "e1000,netdev=saenet,mac=52:54:00:12:34:56",
        ]
        with subprocess.Popen(command, pass_fds=(fd,), start_new_session=True) as child:
            guest.close()
            try:
                host.settimeout(30)
                serve(host)
            except (OSError, ValueError) as error:
                print(f"net-peer: {error}", file=sys.stderr)
                if child.poll() is None:
                    os.killpg(child.pid, signal.SIGTERM)
                return 1
            return child.wait()


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
