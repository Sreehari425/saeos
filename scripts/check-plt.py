"""Check SDK test artifacts against the loader's x86-64 PLT contract."""
from pathlib import Path
import struct
import subprocess
import sys


def inspect(path, lazy):
    def readelf(option):
        return subprocess.check_output(["readelf", "-W", option, path], text=True)

    dynamic = readelf("-d")
    if ("BIND_NOW" in dynamic) == lazy:
        raise SystemExit(f"{path}: unexpected binding policy")
    segments = [line.split() for line in readelf("-l").splitlines()]
    relro = next(row for row in segments if row and row[0] == "GNU_RELRO")
    start = int(relro[2], 16)
    end = (start + int(relro[5], 16) + 4095) & ~4095
    start &= ~4095
    sections = {}
    for line in readelf("-S").splitlines():
        if "] " in line:
            fields = line.partition("] ")[2].split()
            if fields and fields[0] in (".plt", ".got.plt"):
                sections[fields[0]] = [int(n, 16) for n in fields[2:5]]
    got, offset, size = sections[".got.plt"]
    plt = sections[".plt"][0]
    entries = [int(line.split()[0], 16) for line in readelf("-r").splitlines()
               if "R_X86_64_JUMP_SLOT" in line]
    if not entries or entries != list(range(got + 24, got + size, 8)):
        raise SystemExit(f"{path}: invalid PLT relocation order")
    image = path.read_bytes()
    for i, address in enumerate(entries):
        if (start <= address < end) == lazy:
            raise SystemExit(f"{path}: incorrect PLT protection at {address:#x}")
        if lazy and struct.unpack_from("<Q", image, offset + address - got)[0] != plt + 16*(i+1) + 6:
            raise SystemExit(f"{path}: invalid unresolved GOT entry")


tests = Path(sys.argv[1])
inspect(tests / "dynamic", False)
inspect(tests / "lazy", True)
inspect(tests / "client.so", True)
print("SDK PLT and RELRO layout PASS")

# The SDK must give the loader a writable DT_DEBUG slot before RELRO.
for name in ("dynamic", "lazy", "inspect", "audit-client", "fixed"):
    path = tests / name
    dyn = subprocess.check_output(["readelf", "-Wd", path], text=True)
    ph = subprocess.check_output(["readelf", "-Wl", path], text=True)
    if "(DEBUG)" not in dyn or not any("W" in row for row in ph.splitlines()
                                      if row.strip().startswith("DYNAMIC")):
        sys.exit(f"{path}: missing writable DT_DEBUG")
