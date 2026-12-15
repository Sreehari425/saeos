"""Freeze the C ABI independently of changes in generated SDK headers."""
from pathlib import Path
import subprocess
import sys

lib = Path(sys.argv[1])
compat = lib.parent / "compat/v1.2"
compat.mkdir(parents=True, exist_ok=True)
nodes = {}
abis = ("SAEOS_1.0", "SAEOS_1.1", "SAEOS_1.2", "SAEOS_1.3", "SAEOS_1.4", "SAEOS_1.5", "SAEOS_1.6", "SAEOS_1.7", "SAEOS_1.8", "SAEOS_1.9", "SAEOS_1.10", "SAEOS_1.11", "SAEOS_1.12")
for abi in abis:
    names = (Path("userspace/c-sdk") / abi).read_text().splitlines()
    for name in names:
        if name in nodes:
            sys.exit(f"duplicate ABI entry {name}")
        nodes[name] = abi
baseline = [k for k, v in nodes.items() if v == "SAEOS_1.0"]
diff = nodes.keys() ^ set((lib / "exports").read_text().splitlines())
if diff or len(baseline) != 464 or nodes.get("dlvsym") != "SAEOS_1.1":
    sys.exit(f"SDK export manifest mismatch {diff}")


def exports(names):
    return "".join(f"  {name};\n" for name in names)


if "--audit" not in sys.argv:
    body = "{ global:\n" + exports(baseline) + "local: *; };\n"
    (lib / "compat.map").write_text(body)
    script = "SAEOS_1.0 " + body
    for parent, abi in zip(abis, abis[1:]):
        script += abi + " { global:\n" + exports(k for k in nodes if nodes[k] == abi)
        script += "} " + parent + ";\n"
    (lib / "libc.map").write_text(script + "SAEOS_RUNTIME_3 {};\nSAEOS_RUNTIME_4 {};\nSAEOS_RUNTIME_5 {};\n")
else:
    for directory, expected in [(lib, {f"{k}@@{v}" for k, v in nodes.items()}),
                                (compat, set(baseline))]:
        obj = directory / "libc.so.1"
        symbols = subprocess.check_output(["nm", "-D", "--defined-only", obj], text=True)
        diff = expected ^ {line.split()[-1] for line in symbols.splitlines()}
        if diff:
            sys.exit(f"{obj}: unexpected ABI difference {sorted(diff)}")
        versions = subprocess.check_output(["readelf", "-WV", obj], text=True)
        if directory == lib and not all(f"SAEOS_RUNTIME_{i}" in versions for i in (3, 4, 5)):
            sys.exit("missing ABI capability")
        if directory == compat and "No version information" not in versions:
            sys.exit("compatibility libc must be unversioned")
