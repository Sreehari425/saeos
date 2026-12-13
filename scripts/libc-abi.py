"""Freeze the C ABI independently of changes in generated SDK headers."""
from pathlib import Path
import subprocess
import sys

lib = Path(sys.argv[1])
compat = lib.parent / "compat/v1.2"
compat.mkdir(parents=True, exist_ok=True)
nodes = {}
for abi in ("SAEOS_1.0", "SAEOS_1.1"):
    names = (Path("userspace/c-sdk") / abi).read_text().splitlines()
    for name in names:
        if name in nodes:
            sys.exit(f"duplicate ABI entry {name}")
        nodes[name] = abi
baseline = [k for k, v in nodes.items() if v == "SAEOS_1.0"]
diff = nodes.keys() ^ set((lib / "exports").read_text().splitlines())
if diff or len(baseline) != 464:
    sys.exit(f"SDK export manifest mismatch {diff}")


def exports(names):
    return "".join(f"  {name};\n" for name in names)


if "--audit" not in sys.argv:
    body = "{ global:\n" + exports(baseline) + "local: *; };\n"
    (lib / "compat.map").write_text(body)
    (lib / "libc.map").write_text(
        "SAEOS_1.0 " + body + "SAEOS_1.1 { global:\n"
        + exports(k for k in nodes if k not in baseline)
        + "} SAEOS_1.0;\nSAEOS_RUNTIME_3 {};\n")
else:
    for directory, expected in [(lib, {f"{k}@@{v}" for k, v in nodes.items()}),
                                (compat, set(baseline))]:
        obj = directory / "libc.so.1"
        symbols = subprocess.check_output(["nm", "-D", "--defined-only", obj], text=True)
        diff = expected ^ {line.split()[-1] for line in symbols.splitlines()}
        if diff:
            sys.exit(f"{obj}: unexpected ABI difference {sorted(diff)}")
        versions = subprocess.check_output(["readelf", "-WV", obj], text=True)
        if directory == lib and "SAEOS_RUNTIME_3" not in versions:
            sys.exit("missing ABI capability")
        if directory == compat and "No version information" not in versions:
            sys.exit("compatibility libc must be unversioned")
