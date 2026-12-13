"""Exercise metadata that LLD does not emit, plus malformed, stripped ELFs."""
from pathlib import Path
import re
import struct
import subprocess
import sys

root = Path(sys.argv[1])


def section(path, name):
    sections = subprocess.check_output(["readelf", "-WS", path], text=True)
    return int(re.search(rf"\] {re.escape(name)}\s+\S+\s+\S+\s+(\w+)", sections)[1], 16)


def elf_hash(text):
    value = 0
    for c in text:
        value = (value << 4) + c
        high = value & 0xf0000000
        value = (value ^ (high >> 24)) & ~high
    return value


def stripped(data):
    # Erase e_shoff, e_shentsize, e_shnum, e_shstrndx.
    data[40:48] = bytes(8)
    data[58:64] = bytes(6)
    return data


provider = root / "libversions.so"
definitions = section(provider, ".gnu.version_d")
data = bytearray(provider.read_bytes())
struct.pack_into("<H", data, definitions, 0xffff)
(root / "bad-version.so").write_bytes(data)

# LLD accepts a parent clause but omits its Verdaux record. Add one in a
# reserved, read-only slot in the same PT_LOAD, then remove the sections.
data = bytearray(provider.read_bytes())
slot = section(provider, ".parent")
nodes = {}
at = definitions
while True:
    _, _, _, count, hashed, aux, link = struct.unpack_from("<HHHHIII", data, at)
    nodes[hashed] = (at, at + aux, count)
    if not link:
        break
    at += link
child, aux, count = nodes[elf_hash(b"TEST_2")]
if count == 1:
    parent = nodes[elf_hash(b"TEST_1")][1]
    struct.pack_into("<H", data, child + 6, 2)
    struct.pack_into("<I", data, aux + 4, slot - aux)
    data[slot:slot+8] = data[parent:parent+8]
(root / "parent.so").write_bytes(stripped(data))

# Change the version of a lazy import. The strong form must fail on open,
# and the weak form must open without invoking the missing function.
client = root / "ver-client.so"
data = bytearray(client.read_bytes())
needs = section(client, ".gnu.version_r")
strings = section(client, ".dynstr")
off = data.index(b"TEST_1\0", strings)
entry = data.index(struct.pack("<I", elf_hash(b"TEST_1")), needs)
assert struct.unpack_from("<I", data, entry + 8)[0] == off - strings
data[off:off+6] = b"TEST_9"
struct.pack_into("<I", data, entry, elf_hash(b"TEST_9"))
(root / "strong.so").write_bytes(stripped(data))
struct.pack_into("<H", data, entry + 4, 2)
(root / "weak.so").write_bytes(data)

# A provider with no version nodes must fail validation before a PLT call.
(root / "older.so").write_bytes((root / "plugin.so").read_bytes())
assert "R_X86_64_COPY" in subprocess.check_output(["readelf", "-Wr", root / "copy"], text=True)
