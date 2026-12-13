#!/usr/bin/env python3
"""Build a release (or debug) SaeOS kernel and benchmark EXT2 + virtio-blk across KVM boots."""

import argparse
import os
import re
import subprocess
import sys
import tempfile
from pathlib import Path
from statistics import median

METRICS_RE = re.compile(
    r"storage-bench-metrics lookups_ms=(\d+) seq_write_ms=(\d+) seq_read_ms=(\d+) rand4k_ms=(\d+) llvm_sim_ms=(\d+)"
)

TEST_FEATURES = (
    "serial,apic,apic-timer,pit,tsc,keyboard,ac97,hda,bochs-vbe,"
    "procfs,kernel-shell,iommu,smp,virtio-rng,virtio-blk,vga-text,user-test"
)


def run_cmd(cmd, **kwargs):
    print("+", " ".join(cmd), flush=True)
    subprocess.run(cmd, check=True, **kwargs)


def main():
    parser = argparse.ArgumentParser(description="SaeOS EXT2 + virtio-blk storage benchmark")
    parser.add_argument("--smp", type=int, default=4, help="Guest vCPU / virtio-blk queue count")
    parser.add_argument("--mem", default="2G", help="Guest RAM (default: 2G)")
    parser.add_argument("--runs", type=int, default=1, help="Number of benchmark runs")
    parser.add_argument("--debug", action="store_true", help="Benchmark debug kernel instead of release")
    parser.add_argument("--iommu", action="store_true", help="Enable Intel VT-d strict IOMMU")
    args = parser.parse_args()

    profile = "debug" if args.debug else "release"
    run_cmd(["make", "initramfs-test"])
    build_cmd = [
        "cargo", "build", "-p", "saeos",
        "--target", "x86_64-unknown-none",
        "--features", TEST_FEATURES,
    ]
    if not args.debug:
        build_cmd.append("--release")
    run_cmd(build_cmd)

    kernel = Path(f"target/x86_64-unknown-none/{profile}/saeos")
    initramfs = Path("target/initramfs-test.cpio")
    accel = ["-accel", "kvm"] if Path("/dev/kvm").exists() else []

    samples = []
    with tempfile.TemporaryDirectory(prefix="saeos-storage-bench-") as tmp:
        img = Path(tmp) / "bench.img"
        for idx in range(1, args.runs + 1):
            print(f"\n=== Run {idx}/{args.runs} ({profile}, smp={args.smp}, iommu={args.iommu}) ===", flush=True)
            img.unlink(missing_ok=True)
            run_cmd(["truncate", "-s", "256M", str(img)])
            run_cmd(["mkfs.ext2", "-F", "-b", "4096", "-q", str(img)])

            qemu_args = [
                *accel,
                "-m", args.mem,
                "-smp", str(args.smp),
                "-nic", "none",
                "-drive", f"file={img},format=raw,if=none,id=d0",
            ]
            if args.iommu:
                qemu_args += [
                    "-machine", "q35,kernel-irqchip=split",
                    "-device", "intel-iommu,intremap=on",
                    "-device", f"virtio-blk-pci,drive=d0,disable-legacy=on,iommu_platform=on,num-queues={args.smp}",
                ]
            else:
                qemu_args += [
                    "-device", f"virtio-blk-pci,drive=d0,disable-legacy=on,num-queues={args.smp}",
                ]

            env = dict(
                os.environ,
                INITRAMFS=str(initramfs),
                CMDLINE="loglevel=info init=/test/bin/usertest -- storage-bench /dev/vda",
                QEMU_TEST_EXPECT="usertest: storage-bench PASS",
                QEMU_TEST_TIMEOUT="180",
            )
            proc = subprocess.run(
                ["./scripts/run-qemu-test.sh", "./scripts/runner-bios-x86_64.sh", str(kernel), *qemu_args],
                env=env,
                stdout=subprocess.PIPE,
                stderr=subprocess.STDOUT,
                text=True,
                errors="replace",
            )
            for line in proc.stdout.splitlines():
                if any(k in line for k in ("virtio-blk:", "IOMMU", "storage-bench", "PASS", "FAIL")):
                    print(line, flush=True)
            if proc.returncode != 0:
                print(proc.stdout)
                sys.exit(proc.returncode)

            match = METRICS_RE.search(proc.stdout)
            if not match:
                print("Missing storage-bench-metrics line!", file=sys.stderr)
                sys.exit(1)
            samples.append(tuple(int(x) for x in match.groups()))
            run_cmd(["e2fsck", "-f", "-n", str(img)])

    lookups = median(s[0] for s in samples)
    seq_w = median(s[1] for s in samples)
    seq_r = median(s[2] for s in samples)
    rand4k = median(s[3] for s in samples)
    llvm_sim = median(s[4] for s in samples)

    print("\n=== Storage Benchmark Summary (median) ===")
    print(f"Profile: {profile}, SMP: {args.smp}, IOMMU: {args.iommu}")
    print(f"  10k header lookups (80% ENOENT): {lookups:.0f} ms ({10_000_000 / max(lookups, 1):.0f} ops/s)")
    print(f"  32 MiB seq write + fsync:        {seq_w:.0f} ms ({32_000 / max(seq_w, 1):.1f} MiB/s)")
    print(f"  32 MiB seq read:                 {seq_r:.0f} ms ({32_000 / max(seq_r, 1):.1f} MiB/s)")
    print(f"  4k random 4 KiB pread/pwrite:    {rand4k:.0f} ms ({4_000_000 / max(rand4k, 1):.0f} IOPS)")
    print(f"  4-thread LLVM sim + 16MiB mmap:  {llvm_sim:.0f} ms")


if __name__ == "__main__":
    main()
