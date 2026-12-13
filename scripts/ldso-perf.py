"""Run the same guest workload on both releases and enforce the ABI update gate."""
import csv
import os
from pathlib import Path
import re
from statistics import geometric_mean, median
import subprocess
import sys

CASES = ("minimal", "stdlib", "require", "first", "repeat")
METRICS = ("median_ns", "p95_ns", "lookups", "resolver_ns", "allocations",
           "resolver_allocs", "scopes", "reused", "bloom", "candidates",
           "comparisons", "mismatches", "validation_ns")
OUT = Path("target")


def run(make, release):
    env = dict(os.environ, LDSO_HISTORICAL=str(int(release == "v12")))
    log = OUT / f"ldso-{release}-perf.log"
    # The parent make already built the developer image. Only switch the
    # runtime and bootstrap in a temporary manifest for the baseline.
    command = [make, "-o", "initramfs-dev", "ldso-bench",
               "LUA_TEST_FLAGS=-DDYNAMIC_LUA -DLDSO_BENCH -DLDSO_PERF"]
    with log.open("w") as stream:
        proc = subprocess.Popen(command, env=env, stdout=subprocess.PIPE,
                                stderr=subprocess.STDOUT, text=True, errors="replace")
        for line in proc.stdout:
            stream.write(line)
            print(line, end="", flush=True)
        if proc.wait():
            sys.exit(f"{release} guest benchmark failed, see {log}")
    return log


def parse(log):
    samples = {}
    firmware = key = None
    for line in log.read_text().splitlines():
        if "scripts/native-lua-test.py " in line:
            firmware = "UEFI" if "runner-uefi" in line else "BIOS"
        sample = re.search(r"ldso-bench (\w+) (eager|lazy) n=30 ", line)
        if sample:
            if key:
                sys.exit("missing diagnostic launch")
            key = (firmware, *sample.groups())
            timing = line
        if key and "statistics: final " in line:
            data = {k: int(v) for k, v in re.findall(r"(\w+)=(\d+)", timing + " " + line)}
            samples.setdefault(key, []).append(data)
            key = None
    if len(samples) != 20 or any(len(rows) != 3 for rows in samples.values()):
        sys.exit(f"incomplete benchmark data in {log}")
    return {k: {m: median(row[m] for row in rows) if m in rows[0] else ""
                for m in METRICS} for k, rows in samples.items()}


def compare(old, new):
    failed = []
    with (OUT / "ldso-v1.3-benchmark.csv").open("w") as out:
        writer = csv.writer(out)
        writer.writerow(["firmware", "case", "mode", "release", *METRICS])
        for k in old:
            for name, data in (("v1.2", old), ("v1.3", new)):
                writer.writerow([*k, name, *data[k].values()])
    for fw in ("BIOS", "UEFI"):
        for mode in ("lazy", "eager"):
            ratios = []
            for case in CASES[2:] if mode == "lazy" else CASES:
                k = fw, case, mode
                ratio = new[k]["median_ns"] / old[k]["median_ns"]
                ratios.append(ratio)
                if mode == "lazy" and ratio > 1.05:
                    failed.append(k)
            overall = geometric_mean(ratios)
            print(f"{fw} {mode} time change {(overall - 1)*100:+.2f}%")
            if overall > (0.90 if mode == "lazy" else 1.05):
                failed.append((fw, mode))
    if failed:
        sys.exit(f"performance gate failed {failed}")
    print("DynaSae performance gate PASS")


if __name__ == "__main__":
    compare(parse(run(sys.argv[1], "v12")), parse(run(sys.argv[1], "v13")))
