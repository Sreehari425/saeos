#!/usr/bin/env python3
"""Boot the developer image and summarize guest process timings across fresh VMs."""

import argparse
from collections import defaultdict
import os
from pathlib import Path
import platform
import re
import shutil
from statistics import median
import subprocess
import tempfile


TIMING = re.compile(r"^process-bench ([a-z-]+) (cold|warm|single) (\d+) (\d+)$")
PERF_PREFIX = "process-perf: "


def host_cpu():
    try:
        for line in Path("/proc/cpuinfo").read_text().splitlines():
            name, _, value = line.partition(":")
            if name.strip() == "model name":
                return value.strip()
    except OSError:
        pass
    return platform.processor() or platform.machine()


def run_sample(args, image, kernel, qemu_args, index):
    print(f"\nBoot {index}/{args.runs}", flush=True)
    env = dict(
        os.environ,
        INITRAMFS=str(image),
        CMDLINE=f"loglevel=warn saeos.perf init=/test/process-bench -- {args.mode}",
        QEMU_TEST_EXPECT="^process-bench: PASS",
        QEMU_TEST_TIMEOUT=os.environ.get("QEMU_TEST_TIMEOUT", "3600"),
    )
    command = ["./scripts/run-qemu-test.sh", args.runner, str(kernel), *qemu_args]
    timings = {}
    perf = {}
    with subprocess.Popen(
        command, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
        text=True, errors="replace",
    ) as child:
        for raw in child.stdout:
            print(raw, end="", flush=True)
            line = raw.strip()
            match = TIMING.fullmatch(line)
            if match:
                name, phase, count, elapsed = match.groups()
                key = (name, phase, int(count))
                if key in timings:
                    raise ValueError(f"duplicate measurement: {line}")
                timings[key] = int(elapsed)
            elif line.startswith(PERF_PREFIX):
                perf = {key: int(value) for key, value in
                        (field.split("=", 1) for field in line[len(PERF_PREFIX):].split())}
    if child.returncode:
        raise subprocess.CalledProcessError(child.returncode, command)
    return timings, perf


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--initramfs", type=Path, required=True)
    parser.add_argument("--overlay", type=Path, required=True)
    parser.add_argument("--profile", required=True)
    parser.add_argument("--mode", choices=("quick", "full"), default="full")
    parser.add_argument("--runs", type=int, default=3)
    parser.add_argument("runner")
    parser.add_argument("kernel", type=Path)
    parser.add_argument("qemu_args", nargs=argparse.REMAINDER)
    args = parser.parse_args()
    if args.runs < 1:
        parser.error("--runs must be positive")
    if not args.initramfs.is_file():
        parser.error(f"developer image does not exist: {args.initramfs}")
    if not args.kernel.is_file():
        parser.error(f"kernel image does not exist: {args.kernel}")
    qemu_args = args.qemu_args
    if qemu_args[:1] == ["--"]:
        qemu_args = qemu_args[1:]

    version = subprocess.check_output(["qemu-system-x86_64", "--version"], text=True)
    print(f"Host {platform.platform()} | {host_cpu()} | {os.cpu_count()} logical CPUs")
    print(version.splitlines()[0])
    print(f"Profile {args.profile} | {args.mode} mode | {args.runs} boots")
    print(f"Base image {args.initramfs} | QEMU args {qemu_args}", flush=True)

    quick = args.mode == "quick"
    counts = {"fork-exit-wait": 10 if quick else 1000,
              "true": 10 if quick else 1000,
              "clang-version": 2 if quick else 100,
              "compile": 2 if quick else 100,
              "link": 2 if quick else 100}
    expected = {(name, phase, count if phase == "warm" else 1)
                for name, count in counts.items() for phase in ("cold", "warm")}
    if not quick:
        expected.add(("bash-configure", "single", 1))
    samples = defaultdict(list)
    counters = defaultdict(list)
    with tempfile.TemporaryDirectory(prefix="saeos-process-bench-") as directory:
        image = Path(directory) / "initramfs.cpio"
        kernel = Path(directory) / f"kernel{args.kernel.suffix}"
        shutil.copyfile(args.kernel, kernel)
        shutil.copyfile(args.initramfs, image)
        with image.open("ab") as output, args.overlay.open("rb") as overlay:
            shutil.copyfileobj(overlay, output)
        for index in range(1, args.runs + 1):
            timings, perf = run_sample(args, image, kernel, qemu_args, index)
            if timings.keys() != expected:
                raise ValueError(f"boot {index} emitted unexpected timings: {sorted(timings)}")
            if not perf or (counters and perf.keys() != counters.keys()):
                raise ValueError(f"boot {index} emitted unexpected process counters: {perf}")
            for key, elapsed in timings.items():
                samples[key].append(elapsed)
            for name, value in perf.items():
                counters[name].append(value)

    print("\nCold = first invocation per boot, warm = subsequent invocations in the same VM")
    if quick:
        print("Quick mode skips Bash configure")
    else:
        print("Bash configure runs once per VM, after source verification and extraction")
    print(f"{'Workload':<17} {'Phase':<7} {'Count':>5} {'Median ms':>12} {'Median ms/op':>14}")
    for (name, phase, count), durations in samples.items():
        milliseconds = median(durations) / 1_000_000
        print(f"{name:<17} {phase:<7} {count:>5} {milliseconds:>12.3f} {milliseconds / count:>14.3f}")
    print("\nMedian guest counters across boots")
    for name, values in counters.items():
        print(f"  {name:<15} {median(values)}")


if __name__ == "__main__":
    main()
