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
    env = os.environ.copy()
    env.pop("LDSO_HISTORICAL", None)
    if release in ("v12", "v13", "v14"):
        env["LDSO_HISTORICAL"] = release
    flag = "LDSO_AUDIT_BENCH" if release == "audit" else "LDSO_PERF"
    log = OUT / f"ldso-{release}-perf.log"
    # The parent make already built the developer image. Only switch the
    # runtime and bootstrap in a temporary manifest for the baseline.
    command = [make, "-o", "initramfs-dev", "ldso-bench",
               f"LUA_TEST_FLAGS=-DDYNAMIC_LUA -DLDSO_BENCH -D{flag}"]
    if release == "namespaces":
        env["NAMESPACE_BENCH"] = "1"
        command[-1] = "LUA_TEST_FLAGS=-DDYNAMIC_LUA -DNAMESPACE_BENCH"
    with log.open("w") as stream:
        proc = subprocess.Popen(command, env=env, stdout=subprocess.PIPE,
                                stderr=subprocess.STDOUT, text=True, errors="replace")
        for line in proc.stdout:
            stream.write(line)
            print(line, end="", flush=True)
        if proc.wait():
            sys.exit(f"{release} guest benchmark failed, see {log}")
    return log


AUDIT = ("accepted", "opens", "closes", "searches", "binds", "redirects",
         "bootstrap_ns", "callback_ns", "maps", "inspections", "indexes")
MODES = ("off", "noop", "count", "two", "redirect")


def parse(log, audit=False):
    samples = {}
    firmware = key = mode = None
    micro = {}
    for line in log.read_text().splitlines():
        if "scripts/native-lua-test.py " in line:
            firmware = "UEFI" if "runner-uefi" in line else "BIOS"
        if audit and "ldso-audit-mode " in line:
            mode = line.split()[-1]
        short = re.search(r"ldso-micro (\w+) (\w+) ", line)
        if audit and short:
            micro[firmware, *short.groups()] = dict(re.findall(r"(\w+)=(\d+)", line))
        if key and "audit-stats: " in line:
            timing += " " + line
        sample = re.search(r"ldso-bench (\w+) (eager|lazy) n=30 ", line)
        if sample:
            if key:
                sys.exit("missing diagnostic launch")
            key = (firmware, *sample.groups())
            if audit:
                key += (mode,)
            timing = line
        if key and "statistics: final " in line:
            data = {k: int(v) for k, v in re.findall(r"(\w+)=(\d+)", timing + " " + line)}
            samples.setdefault(key, []).append(data)
            key = None
    if audit:
        if key or len(samples) != 100 or len(micro) != 20:
            sys.exit(f"incomplete audit data in {log}")
        with (OUT / "ldso-v1.4-audit.csv").open("w") as out:
            writer = csv.writer(out)
            writer.writerow(["firmware", "case", "binding", "audit", *METRICS, *AUDIT])
            for k, (row,) in samples.items():
                if row["accepted"] != (0, 1, 1, 2, 1)[MODES.index(k[-1])]:
                    sys.exit(f"unexpected auditor count for {k}")
                writer.writerow([*k, *(row[m] for m in METRICS + AUDIT)])
        with (OUT / "ldso-v1.4-micro.csv").open("w") as out:
            writer = csv.writer(out)
            writer.writerow(["firmware", "audit", "binding", *next(iter(micro.values()))])
            for k, row in micro.items():
                writer.writerow([*k, *row.values()])
        return
    if len(samples) != 20 or any(len(rows) != 3 for rows in samples.values()):
        sys.exit(f"incomplete benchmark data in {log}")
    return {k: {m: median(row[m] for row in rows) if m in rows[0] else ""
                for m in METRICS} for k, rows in samples.items()}


def compare(old, new, legacy=False):
    baseline, current = ("v1.2", "v1.3") if legacy else ("v1.4", "v1.5")
    failed = []
    with (OUT / f"ldso-{current}-benchmark.csv").open("w") as out:
        writer = csv.writer(out)
        writer.writerow(["firmware", "case", "mode", "release", *METRICS])
        for k in old:
            for name, data in ((baseline, old), (current, new)):
                writer.writerow([*k, name, *data[k].values()])
    for fw in ("BIOS", "UEFI"):
        for mode in ("lazy", "eager"):
            ratios = []
            for case in CASES[2:] if legacy and mode == "lazy" else CASES:
                k = fw, case, mode
                ratio = new[k]["median_ns"] / old[k]["median_ns"]
                ratios.append(ratio)
                if (legacy and mode == "lazy" and ratio > 1.05) or (not legacy and ratio > 1.10):
                    failed.append(k)
            overall = geometric_mean(ratios)
            print(f"{fw} {mode} time change {(overall - 1)*100:+.2f}%")
            if overall > (0.90 if legacy and mode == "lazy" else 1.05):
                failed.append((fw, mode))
    if failed:
        sys.exit(f"performance gate failed {failed}")
    print("DynaSae performance gate PASS")


def namespaces(log):
    firmware = None
    data = {"time": [], "memory": [], "stats": []}
    for line in log.read_text().splitlines():
        if "scripts/native-lua-test.py " in line:
            firmware = "UEFI" if "runner-uefi" in line else "BIOS"
        match = re.search(r"ns-(time|memory) (\w+) (\d+) ", line)
        values = dict(re.findall(r"(\w+)=(\d+)", line))
        if match:
            kind, mode, count = match.groups()
            row = dict(firmware=firmware, mode=mode, namespaces=count)
            if kind == "time":
                row["operation"] = line[match.end():].split()[0]
            data[kind].append({**row, **values})
        elif "namespace-stats:" in line:
            data["stats"].append(dict(firmware=firmware, **values))
    for kind, expected in (("time", 528), ("memory", 60), ("stats", 2)):
        rows = data[kind]
        if len(rows) != expected or {r["firmware"] for r in rows} != {"BIOS", "UEFI"}:
            sys.exit(f"incomplete namespace {kind} measurements ({len(rows)}) in {log}")
        with (OUT / f"ldso-v1.5-namespace-{kind}.csv").open("w") as out:
            writer = csv.DictWriter(out, fieldnames=list(rows[0]), lineterminator="\n")
            writer.writeheader()
            writer.writerows(rows)


if __name__ == "__main__":
    if "--namespaces" in sys.argv:
        namespaces(run(sys.argv[1], "namespaces"))
    elif "--audit" in sys.argv:
        parse(run(sys.argv[1], "audit"), audit=True)
    elif "--legacy" in sys.argv:
        compare(parse(run(sys.argv[1], "v12")), parse(run(sys.argv[1], "v13")), legacy=True)
    else:
        compare(parse(run(sys.argv[1], "v14")), parse(run(sys.argv[1], "v15")))
