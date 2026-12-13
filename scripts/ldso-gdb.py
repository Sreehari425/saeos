"""Observe the guest ELF rendezvous with GDB over a temporary QEMU socket."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time

kernel, tests = sys.argv[1:3]
namespaces = "--namespaces" in sys.argv[3:]
image = Path(tests) / ("namespaces" if namespaces else "inspect")
commands = """
set pagination off
set confirm off
set architecture i386:x86-64
target remote SOCKET
hbreak ready_for_debugger
continue
delete breakpoints
python
def read(addr, n=8):
    return int.from_bytes(gdb.selected_inferior().read_memory(addr, n), 'little')
dynamic = int(gdb.parse_and_eval("(unsigned long)&_DYNAMIC"))
debug = next(read(dynamic+i+8) for i in range(0,4096,16) if read(dynamic+i)==21)
assert debug and read(debug,4)==1 and read(debug+32)
def maps(record=debug):
    p = read(record+8)
    prev = 0
    result = []
    while p:
        assert len(result)<128 and read(p+32)==prev
        name = read(p+8)
        result.append(gdb.Value(name).cast(gdb.lookup_type("char").pointer()).string())
        prev, p = p, read(p+24)
    return result
initial = maps()
assert "/lib/libc.so.1" in initial and "/lib/plugin.so" not in initial
gdb.execute("hbreak *%#x"%read(debug+16))
for expected, present in [(1,False),(0,True),(2,True),(0,False)]:
    gdb.execute("continue")
    print("expected",expected,"actual", read(debug+24,4),maps())
    assert read(debug+24,4)==expected
    assert ("/lib/plugin.so" in maps())==present
    gdb.execute("disable 2")
    gdb.execute("stepi")
    gdb.execute("enable 2")
assert maps()==initial
end
delete breakpoints
detach
"""
if namespaces:
    commands = commands.replace("ready_for_debugger", "ns_debug_start")
    start = commands.index("for expected, present")
    end = commands.index("assert maps()==initial")
    commands = commands[:start] + """
def children():
    result = []
    node = read(debug+40)
    while node:
        assert len(result)<16 and read(node,4)==2 and read(node+16)==read(debug+16)
        names = maps(node)
        assert names[0]=="/test/ns.so" and "/lib/libc.so.1" in names
        result.append(read(read(node+8)))
        node = read(node+40)
    assert len(set(result))==len(result)
    return result
# Each new graph first publishes its private list, then joins the base chain.
for phase, count in [(0,0),(0,0),(1,0),(0,1),(0,1),(0,1),(1,1),(0,2),
                     (2,2),(0,1),(2,1),(0,0)]:
    gdb.execute("continue")
    print("base phase",read(debug+24,4),"public roots",children())
    assert read(debug+24,4)==phase and len(children())==count
    if count:
        assert read(debug,4)==2
    gdb.execute("disable 2")
    gdb.execute("stepi")
    gdb.execute("enable 2")
""" + commands[end:]

with tempfile.TemporaryDirectory(prefix="saeos-gdb-") as tmp:
    socket = Path(tmp) / "remote"
    script = Path(tmp) / "check.gdb"
    script.write_text(commands.replace("SOCKET", str(socket)))
    env = dict(os.environ, INITRAMFS=f"{tests}/dynamic.cpio", CMDLINE=f"init=/test/{image.name}")
    with subprocess.Popen(["./scripts/runner-bios-x86_64.sh", kernel, "-S", "-gdb",
                           f"unix:{socket},server=on,wait=off", "-display", "none",
                           "-device", "isa-debug-exit,iobase=0xf4,iosize=0x04",
                           "-m", "1G", "-smp", "1"], env=env) as proc:
        try:
            for _ in range(200):
                if socket.exists() or proc.poll() is not None:
                    break
                time.sleep(0.05)
            subprocess.run(["gdb", "-nx", "-q", "-batch", "-x", script, image],
                           check=True, timeout=90)
            if proc.wait(timeout=30) != 33:
                sys.exit("guest failed after GDB detach")
        finally:
            if proc.poll() is None:
                proc.terminate()
print("GDB loader rendezvous PASS")
