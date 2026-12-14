#!/usr/bin/env python3
"""Generate an initramfs manifest that replaces overlapping SaeOS coreutils
with dynamically linked GNU Coreutils 9.7 and the DynaSae runtime."""

import argparse
import json
from pathlib import Path
import tomllib

ROOT = Path(__file__).resolve().parent.parent

# SaeOS Rust coreutils binaries replaced by GNU Coreutils 9.7.
REPLACED_BINS = {
    "/bin/ls",
    "/bin/cat",
    "/bin/echo",
    "/bin/mkdir",
    "/bin/rm",
    "/bin/mv",
    "/bin/ln",
    "/bin/sync",
    "/bin/stat",
    "/bin/true",
    "/bin/false",
    "/bin/sleep",
    "/bin/id",
}

REPLACED_DEV_BINS = REPLACED_BINS | {"/bin/sha256sum", "/bin/tar"}


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--dev", action="store_true", help="Overlay on target/dev-image.toml")
    parser.add_argument("-o", "--output", help="Output manifest path")
    args = parser.parse_args()

    base_path = ROOT / ("target/dev-image.toml" if args.dev else "initramfs.toml")
    image = tomllib.loads(base_path.read_text())

    skip_targets = REPLACED_DEV_BINS if args.dev else REPLACED_BINS
    kept_files = []
    existing_targets = set()
    for item in image.get("file", []):
        if item.get("test", False):
            continue
        target = item["target"]
        if target in skip_targets:
            continue
        if not args.dev and "source" in item:
            item["source"] = str(ROOT / item["source"])
        kept_files.append(item)
        existing_targets.add(target)
    image["file"] = kept_files

    if not args.dev:
        for group_name, items in image.items():
            if group_name == "file":
                continue
            for item in items:
                if "source" in item:
                    item["source"] = str(ROOT / item["source"])

    def add_file(source: Path, target: str, mode: int = 0o644):
        if target in existing_targets:
            return
        image["file"].append(dict(source=str(source), target=target, mode=mode))
        existing_targets.add(target)

    # Ensure /tmp exists for GNU utilities that use temporary files (e.g. sort).
    dirs = image.setdefault("directory", [])
    if not any(d.get("target") == "/tmp" for d in dirs):
        dirs.append(dict(target="/tmp", mode=0o777))

    # Inject DynaSae dynamic loader + libc.so.1 + ldd (already present on --dev).
    runtime = ROOT / "target/saeos-sdk/lib"
    loader = runtime / "ld-saeos-x86_64.so.1"
    add_file(loader, "/lib/ld-saeos-x86_64.so.1", 0o755)
    add_file(loader, "/lib/ld.so", 0o755)
    add_file(loader, "/bin/ldd", 0o755)
    add_file(runtime / "libc.so.1", "/lib/libc.so.1", 0o755)

    # Inject dynamically linked GNU Coreutils 9.7 binaries.
    gnu_root = ROOT / "target/saeos-ports/coreutils-bin"
    gnu_bin = gnu_root / "bin"
    if not gnu_bin.is_dir():
        raise SystemExit(f"missing {gnu_bin} (run make coreutils-port first)")

    for entry in sorted(gnu_bin.iterdir()):
        if entry.is_file():
            add_file(entry, f"/bin/{entry.name}", 0o755)

    libstdbuf = gnu_root / "libexec/coreutils/libstdbuf.so"
    if libstdbuf.is_file():
        add_file(libstdbuf, "/usr/libexec/coreutils/libstdbuf.so", 0o755)

    copying = gnu_root / "COPYING"
    if copying.is_file():
        add_file(copying, "/usr/share/licenses/coreutils/COPYING", 0o644)

    # Inject dynamically linked Phase 1 GNU utilities (diffutils, patch, gzip,
    # gawk, which, time, bc, ed, m4, findutils, tar, cpio).
    phase1_root = ROOT / "target/saeos-ports/gnu-utils-bin"
    phase1_bin = phase1_root / "bin"
    if not phase1_bin.is_dir():
        raise SystemExit(f"missing {phase1_bin} (run make gnu-utils-port first)")

    for entry in sorted(phase1_bin.iterdir()):
        if entry.is_file():
            add_file(entry, f"/bin/{entry.name}", 0o755)

    phase1_licenses = phase1_root / "licenses"
    if phase1_licenses.is_dir():
        for pkg_dir in sorted(phase1_licenses.iterdir()):
            lic = pkg_dir / "COPYING"
            if lic.is_file():
                add_file(lic, f"/usr/share/licenses/{pkg_dir.name}/COPYING", 0o644)

    # Inject dynamically linked OpenDoas (setuid root) and default /etc/doas.conf.
    doas_root = ROOT / "target/saeos-ports/opendoas"
    doas_bin = doas_root / "bin/doas"
    if not doas_bin.is_file():
        raise SystemExit(f"missing {doas_bin} (run make doas-port first)")
    add_file(doas_bin, "/bin/doas", 0o4755)
    add_file(ROOT / "configs/doas.conf", "/etc/doas.conf", 0o600)
    doas_license = doas_root / "LICENSE"
    if doas_license.is_file():
        add_file(doas_license, "/usr/share/licenses/opendoas/LICENSE", 0o644)

    lines = []
    for kind, items in image.items():
        for item in items:
            lines.append(f"[[{kind}]]")
            for key, value in item.items():
                lines.append(f"{key} = {json.dumps(value)}")
            lines.append("")

    out_path = (
        Path(args.output)
        if args.output
        else ROOT / ("target/dev-gnu-image.toml" if args.dev else "target/initramfs-gnu.toml")
    )
    out_path.write_text("\n".join(lines))


if __name__ == "__main__":
    main()
