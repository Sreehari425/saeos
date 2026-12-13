"""Audit the interpreter before it can become part of a guest image."""
from pathlib import Path
import subprocess
import sys

lib = Path(sys.argv[1])
loader = lib / "ld-saeos-x86_64.so.1"


def readelf(option):
    return subprocess.check_output(["readelf", "-W", option, loader], text=True)


segments = readelf("-l")
dynamic = readelf("-d")
if "JMPREL" in dynamic or "BIND_NOW" not in dynamic or "GNU_RELRO" not in segments:
    sys.exit("interpreter must be eager with RELRO and no PLT dependencies")
if "INTERP" in segments or "NEEDED" in dynamic:
    sys.exit("interpreter must be self-contained")
if any("RWE" in line for line in segments.splitlines()):
    sys.exit("executable stack or writable code")
for line in readelf("-r").splitlines():
    if "R_X86_64_" in line and line.split()[2] != "R_X86_64_RELATIVE":
        sys.exit(f"unsupported bootstrap relocation {line}")
symbols = subprocess.check_output(
    ["nm", "-D", "--defined-only", lib / "libc.so.1"], text=True
)
missing = set((lib / "exports").read_text().splitlines()) - {
    line.split()[-1] for line in symbols.splitlines()
}
if missing:
    sys.exit(f"missing libc exports {sorted(missing)}")
