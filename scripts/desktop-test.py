#!/usr/bin/env python3
"""Drive authenticated local VT sessions through QEMU's keyboard and monitor."""
from pathlib import Path
import json
import os
import re
import runpy
import select
import sys
import tempfile
import time

BaseGuest = runpy.run_path(str(Path(__file__).with_name("account-test.py")))["Guest"]
image, firmware, suite, *runner = sys.argv[1:]
directory = Path(image).resolve().parent
prompt = b"saeos:/home/sae$ "


class Guest(BaseGuest):
    def __init__(self, runner, image, monitor):
        for suffix in (".in", ".out"):
            os.mkfifo(str(monitor) + suffix)
        self.commands = os.open(str(monitor) + ".in", os.O_RDWR)
        self.replies = os.open(str(monitor) + ".out", os.O_RDWR)
        super().__init__(runner, image, "loglevel=warn", shared=False,
                         qemu_args=("-monitor", f"pipe:{monitor}"))

    def __exit__(self, *args):
        super().__exit__(*args)
        os.close(self.commands)
        os.close(self.replies)

    def hmp(self, command):
        if command:
            os.write(self.commands, (command + "\n").encode())
        result = b""
        while not result.endswith(b"(qemu) "):
            if not select.select([self.replies], [], [], 5)[0]:
                raise RuntimeError(result)
            result += os.read(self.replies, 8192)

    def keyboard(self, keys):
        for key in keys:
            self.hmp(f"sendkey {key} 30")
            time.sleep(0.085)


def capture(vm, name, device):
    path = directory / f"{firmware}-{name}.ppm"
    path.unlink(missing_ok=True)
    if firmware.startswith("gop"):
        device = ""
    vm.hmp(f"screendump {path} {device}")
    _, dims, _, pixels = path.read_bytes().split(b"\n", 3)
    global width, height
    width, height = map(int, dims.split())
    assert len(pixels) == width*height*3
    return pixels


def expect_screen(vm, vt, color):
    for _ in range(30):
        time.sleep(0.25)
        pixels = capture(vm, f"tty{vt}", "saeos-gpu-a")
        if pixels.count(bytes.fromhex(color)) >= 150000:
            return
    capture(vm, "console", "")
    raise AssertionError(f"tty{vt} missing {color}")


def screen(vm, name, predicate, timeout=90):
    start = time.monotonic()
    while time.monotonic() - start < timeout:
        time.sleep(0.45)
        pixels = capture(vm, name, "saeos-gpu-a")
        if predicate(pixels):
            print(f"{firmware} {name} ready after {time.monotonic()-start:.2f}s", flush=True)
            return
    capture(vm, "failed-console", "")
    raise AssertionError(f"Timed out waiting for {name}")


def login(vm, vt):
    vm.keyboard([f"ctrl-alt-f{vt}"])
    if firmware.startswith("gop"):
        screen(vm, f"login{vt}", lambda p: p.count(bytes.fromhex("aaaaaa")) > 40
               and p.count(bytes(3)) > width*height*0.8, 30)
    time.sleep(0.5)
    vm.type_keyboard("sae\n" if vt == 1 else "guest\n")
    time.sleep(0.4)
    vm.type_keyboard("1234\n")
    time.sleep(4 if firmware.startswith("gop") else 2)


def sway(vm, vt):
    login(vm, vt)
    if suite not in ("login", "published"):
        vm.type_keyboard(f"probe seat > /tmp/seat{vt}\n")
        time.sleep(0.7)
        assert b"probe PASS" in vm.command(f"cat /tmp/seat{vt}", prompt)
    vm.type_keyboard("sway\n")
    screen(vm, f"empty{vt}", lambda p: p.count(bytes.fromhex("101826")) > width*height*0.88)


def terminal(vm, vt):
    vm.keyboard(["meta_l-ret"])
    screen(vm, f"foot{vt}", lambda p: p.count(bytes.fromhex("152032")) > 300000)
    time.sleep(0.5)
    vm.type_keyboard(f"id > /tmp/identity{vt}\nid\n")
    time.sleep(1)
    identity = vm.command(f"cat /tmp/identity{vt}", prompt)
    user = "sae" if vt == 1 else "guest"
    account = f"{999+vt}({user})"
    expected = f"uid={account} gid={account} groups={account}"
    if suite not in ("login", "published"):
        expected += "\n"
    assert expected.encode() in identity, identity
    screen(vm, f"session{vt}", lambda p: p.count(bytes.fromhex("e4ecff")) > 250, 12)


def ipc(vm, args):
    listing = vm.command("ls /run/user/1000", prompt)
    name = re.search(rb"sway-ipc\.1000\.\d+\.sock", listing)
    assert name, listing
    command = "swaymsg -r -s /run/user/1000/" + name[0].decode() + " " + args
    result = vm.command(command, prompt).split(b"\n", 1)[1]
    assert result.startswith((b"[", b"{")), result
    return json.loads(result)


def exit_session(vm, vt, key="meta_l-shift-e"):
    if key:
        vm.keyboard([key])
    time.sleep(4)
    vm.type_keyboard(f"echo back > /tmp/back{vt}\n")
    time.sleep(0.5)
    if firmware.startswith("gop"):
        capture(vm, f"restored{vt}", "")
    if b"\nback\n" not in vm.command(f"cat /tmp/back{vt}", prompt):
        capture(vm, "exit-console", "")
        raise AssertionError(f"tty{vt} shell did not resume")


def split_terminal(pixels):
    # A second shell prompt occupies the top right of the output.
    return sum(pixels[3*(y*width+width//2):3*(y*width+3*width//4)].count(bytes.fromhex("e4ecff"))
               for y in range(24)) > 20


def measure_pty(vm, name):
    vm.type_keyboard(f"probe size > /tmp/{name}\n")
    time.sleep(1)
    report = vm.command(f"cat /tmp/{name}", prompt)
    match = re.search(rb"size (\d+) (\d+)\nprobe PASS", report)
    assert match, report
    return tuple(map(int, match.groups()))


def check_job_control(vm):
    vm.type_keyboard("sleep 60\n")
    time.sleep(0.5)
    vm.keyboard_interrupt()
    time.sleep(0.5)
    vm.type_keyboard("echo resumed > /tmp/resumed\n")
    time.sleep(0.5)
    assert b"\nresumed\n" in vm.command("cat /tmp/resumed", prompt)


def test_sway(vm):
    sway(vm, 1)
    if suite == "sway":
        for color in ["ff3366", "33cc99"]:
            assert ipc(vm, f"exec saeos-wl-demo --solid --color {color}")[0]["success"]
            screen(vm, color, lambda p: p.count(bytes.fromhex(color)) > 100000)
        screen(vm, "tiled", lambda p: all(p.count(bytes.fromhex(c)) > 140000
                                       for c in ["ff3366", "33cc99"]))
        tree = ipc(vm, "-t get_tree")
        assert tree["type"] == "root"
        workspaces = [ws for out in tree["nodes"] for ws in out["nodes"]
                      if ws["type"] == "workspace" and ws["name"] == "1"]
        assert len(workspaces) == 1 and len(workspaces[0]["nodes"]) == 2
        left, right = (node["rect"] for node in workspaces[0]["nodes"])
        assert left["x"] + left["width"] <= right["x"]
        assert len(ipc(vm, "-t get_workspaces")) == 1
        vm.keyboard(["meta_l-2"])
        screen(vm, "workspace2", lambda p: p.count(bytes.fromhex("101826")) > width*height*0.88)
        vm.keyboard(["meta_l-1"])
        screen(vm, "workspace1", lambda p: p.count(bytes.fromhex("ff3366")) > 140000)
    else:
        terminal(vm, 1)
        if suite in ("login", "published"):
            exit_session(vm, 1)
            return
        if suite == "foot":
            full = measure_pty(vm, "wide")
            check_job_control(vm)
        vm.keyboard(["meta_l-ret"])
        screen(vm, "tiled-foot", lambda p: p.count(bytes.fromhex("152032")) > width*height*0.9
               and split_terminal(p))
        time.sleep(1)
        if suite == "foot":
            small = measure_pty(vm, "narrow")
            assert small[0] < full[0] and small[1] == full[1], (full, small)
        vm.type_keyboard("echo second\n")
        time.sleep(1)
        capture(vm, "tiled-foot", "saeos-gpu-a")
        if suite == "sessions":
            sway(vm, 2)
            terminal(vm, 2)
            denied = vm.command("ls /run/user/1001", prompt)
            assert b"wayland-" not in denied and b"sway-ipc" not in denied, denied
            assert b"probe PASS" in vm.command("probe deny /run/user/1001/wayland-1", prompt)
            vm.type_keyboard("echo $SWAYSOCK > /tmp/guestipc\n")
            time.sleep(0.5)
            sock = vm.command("cat /tmp/guestipc", prompt)
            path = re.search(rb"/run/user/1001/sway-ipc\.1001\.\d+\.sock", sock)
            assert path, sock
            assert b"probe PASS" in vm.command("probe deny " + path[0].decode(), prompt)
            for i in range(20):
                vt = i % 2 + 1
                vm.keyboard([f"ctrl-alt-f{vt}"])
                screen(vm, f"resume{vt}", lambda p: p.count(bytes.fromhex("152032")) > 300000
                       and (split_terminal(p)) == (vt == 1), 15)
            exit_session(vm, 2)
            vm.keyboard(["ctrl-alt-f1"])
            screen(vm, "survivor", lambda p: p.count(bytes.fromhex("152032")) > 300000)
    exit_session(vm, 1)
    if suite == "sway":
        # Reacquiring the same VT also checks that children have released the
        # old seat. A leaked 1024x768 scanout consumes at least 3072 KiB.
        baseline = free_kib(vm)
        for cycle in range(3):
            assert b"sway-ipc" not in vm.command("ls /run/user/1000", prompt)
            vm.type_keyboard("echo running > /tmp/back1\nsway\n")
            screen(vm, "restart", lambda p: p.count(bytes.fromhex("101826")) > width*height*0.88)
            listing = vm.command("ls /run/user/1000", prompt)
            pids = re.findall(rb"sway-ipc\.1000\.(\d+)\.sock", listing)
            assert len(pids) == 1, listing
            if cycle == 2:
                assert b"probe PASS" in vm.command("probe crash " + pids[0].decode(), prompt)
                exit_session(vm, 1, None)
            else:
                exit_session(vm, 1)
            lost = baseline - free_kib(vm)
            print(f"{firmware} cycle {cycle+1} guest memory delta {lost} KiB", flush=True)
            assert lost < 3072, "possible scanout leak"


def free_kib(vm):
    info = vm.command("cat /proc/meminfo", prompt)
    return int(re.search(rb"MemFree:\s+(\d+)", info)[1])


def tinywl(vm):
    colors = ["ff3366", "33cc99"]
    for vt in (1, 2):
        login(vm, vt)
        vm.type_keyboard(f'tinywl -s "saeos-wl-demo --solid --color {colors[vt-1]}"\n')
        expect_screen(vm, vt, colors[vt-1])
    for i in range(20):
        vt = i % 2 + 1
        vm.keyboard([f"ctrl-alt-f{vt}"])
        expect_screen(vm, vt, colors[vt-1])
    exit_session(vm, 2, "alt-esc")
    vm.keyboard(["ctrl-alt-f1"])
    expect_screen(vm, 1, colors[0])
    exit_session(vm, 1, "alt-esc")


def benchmark(vm):
    def cpu_time():
        pid = (directory / f"{firmware}.pid").read_text().strip()
        fields = Path(f"/proc/{pid}/stat").read_text().split()
        return (int(fields[13]) + int(fields[14])) / os.sysconf("SC_CLK_TCK")

    login(vm, 1)
    before = free_kib(vm)
    vm.type_keyboard("sway\n")
    screen(vm, "idle", lambda p: p.count(bytes.fromhex("101826")) > width*height*0.88)
    time.sleep(2)
    cost = (before - free_kib(vm)) / 1024
    start = time.monotonic()
    cpu = cpu_time()
    time.sleep(5)
    usage = 100 * (cpu_time() - cpu) / (time.monotonic() - start)
    print(f"{width}x{height}: idle guest delta {cost:.1f} MiB, QEMU CPU {usage:.1f}%", flush=True)
    assert ipc(vm, "exec saeos-wl-demo --solid --color ff3366")[0]["success"]
    screen(vm, "demo", lambda p: p.count(bytes.fromhex("ff3366")) > 140000)
    # Measure end-to-end refresh including emulation and screendump latency.
    start = time.monotonic()
    for i in range(10):
        vm.hmp(f"sendkey meta_l-{1 if i % 2 else 2} 30")
        time.sleep(0.04)
        while time.monotonic() - start < 60:
            pixels = capture(vm, "flip", "saeos-gpu-a")
            if len(pixels) == width * height * 3 and (
                pixels.count(bytes.fromhex("ff3366")) > 140000 if i % 2
                else pixels.count(bytes.fromhex("101826")) > width * height * 0.99
            ):
                break
            time.sleep(0.01)
        else:
            raise AssertionError("workspace switch timed out")
    print(f"mean workspace redraw {(time.monotonic()-start)*100:.1f} ms", flush=True)
    exit_session(vm, 1)


if suite == "bench":
    runner.extend(["-pidfile", str(directory / f"{firmware}.pid")])

with tempfile.TemporaryDirectory() as temp:
    with Guest(runner, image, Path(temp) / "monitor") as vm:
        if firmware == "gop-pxe":
            vm.expect(b"Start PXE over IPv4", 120)
            vm.expect(b"Using firmware GOP framebuffer", 240)
            vm.expect(b"GOP software presentation", 60)
            vm.hmp("set_link net0 off")
        if suite == "login":
            vm.expect(b"login: ")
            vm.command("sae", b"Password: ")
            assert b"1234" not in vm.command("1234", prompt)
        else:
            vm.expect(prompt)
            if suite != "published":
                assert b"groups=1000(sae)\n" in vm.command("id", prompt)
        vm.hmp("")
        if suite == "tinywl":
            tinywl(vm)
        elif suite == "bench":
            benchmark(vm)
        else:
            test_sway(vm)
        print(f"{firmware} {suite} PASS", flush=True)
