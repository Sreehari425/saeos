#!/usr/bin/env python3
"""Serve the pinned upstream source to SaeOS over a local HTTPS connection."""

import argparse
import hashlib
import http.server
import json
import os
from pathlib import Path
import ssl
import subprocess
import tempfile
import threading


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("runner")
    parser.add_argument("kernel")
    parser.add_argument("archive", type=Path)
    parser.add_argument("--kvm", action="store_true")
    args = parser.parse_args()
    root = Path(__file__).resolve().parent.parent
    recipe = root / "userspace/c-sdk/llvm"
    pin, name = (recipe / "lua.sha256").read_text().split()
    data = args.archive.read_bytes()
    if hashlib.sha256(data).hexdigest() != pin:
        raise ValueError("Lua fixture checksum mismatch")

    class Handler(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            if self.path != f"/{name}":
                self.send_error(404)
                return
            self.send_response(200)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

    with tempfile.TemporaryDirectory(prefix="saeos-native-lua-") as directory:
        work = Path(directory)
        cert, key = work / "cert.pem", work / "key.pem"
        subprocess.run(
            ["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes",
             "-days", "2", "-subj", "/CN=SaeOS Lua test",
             "-addext", "subjectAltName=IP:10.0.2.2",
             "-addext", "basicConstraints=critical,CA:TRUE",
             "-out", cert, "-keyout", key],
            check=True, capture_output=True,
        )
        manifest = work / "fixture.toml"
        with manifest.open("w") as stream:
            for source, guest, mode in [
                (cert, "/test/fixture-ca.pem", 0o644),
                (recipe / "lua-check.lua", "/test/lua-check.lua", 0o644),
                (root / "target/native-toolchain/native-test", "/test/native-test", 0o755),
            ]:
                stream.write(
                    f"[[file]]\nsource={json.dumps(str(source))}\n"
                    f"target={json.dumps(guest)}\nmode={mode}\n"
                )
        image = work / "native-test.cpio"
        dev = root / "target/dev-image.toml"
        historical = os.environ.get("LDSO_HISTORICAL")
        if historical not in (None, "v12", "v13", "v14"):
            raise ValueError("invalid historical loader")
        if historical:
            # Keep the kernel, compiler, guest settings and benchmark driver identical.
            text = dev.read_text()
            for path in ["target/saeos-sdk/lib/ld-saeos-x86_64.so.1",
                         "target/saeos-sdk/lib/libc.so.1", "userspace/c-sdk/lua.sh"]:
                original = str(root / path)
                if original not in text:
                    raise ValueError(f"missing dev image input {path}")
                text = text.replace(original, str(root / "target" / historical / Path(path).name))
            dev = work / "historical.toml"
            dev.write_text(text)
        subprocess.run(
            ["cargo", "run", "--quiet", "-p", "mkinitramfs", "--", "build",
             dev, "--add-manifest", manifest, "-o", image],
            cwd=root, check=True,
        )
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        context.load_cert_chain(cert, key)
        with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
            server.socket = context.wrap_socket(server.socket, server_side=True)
            worker = threading.Thread(target=server.serve_forever, daemon=True)
            worker.start()
            host_url = f"https://10.0.2.2:{server.server_port}/{name}"
            env = dict(os.environ, INITRAMFS=str(image), QEMU_TEST_TIMEOUT="600",
                       CMDLINE=("loglevel=warn net=static net.addr=10.0.2.15/24 "
                                f"net.gateway=10.0.2.2 init=/test/native-test -- {host_url}"),
                       QEMU_TEST_EXPECT=("saeos native C toolchain: PASS\n"
                                         "saeos Lua standard libraries: PASS\n"
                                         "saeos native Lua bytecode: PASS"))
            if os.environ.get("DYNAMIC_LUA_TEST"):
                env["QEMU_TEST_EXPECT"] += "\nsaeos Lua preload demos PASS\nsaeos Lua lazy binding PASS\nsaeos dynamic Lua plugins PASS"
                if historical != "v12":
                    env["QEMU_TEST_EXPECT"] += "\nsaeos Lua ABI versions PASS"
                if not historical:
                    env["QEMU_TEST_EXPECT"] += "\nsaeos Lua namespaces PASS"
                if historical in (None,"v14"):
                    env["QEMU_TEST_EXPECT"] += "\nsaeos Lua auditing and introspection PASS"
            if os.environ.get("NAMESPACE_BENCH"):
                env["QEMU_TEST_EXPECT"] += "\nnamespace benchmark suite PASS"
                env["QEMU_TEST_TIMEOUT"] = "2400"
            elif os.environ.get("LDSO_BENCH"):
                env["QEMU_TEST_EXPECT"] += "\nldso-bench PASS"
                env["QEMU_TEST_TIMEOUT"] = "1800"
            try:
                command = ["./scripts/run-qemu-test.sh", args.runner, args.kernel,
                           "-m", "4G", "-cpu", "host" if args.kvm else "max",
                           "-nic", "user,model=e1000,ipv6=off",
                           "-object", "rng-random,id=devrng,filename=/dev/urandom",
                           "-device", "virtio-rng-pci,rng=devrng,disable-legacy=on"]
                if args.kvm:
                    command += ["-accel", "kvm"]
                subprocess.run(command, cwd=root, env=env, check=True)
            finally:
                server.shutdown()
                worker.join()


if __name__ == "__main__":
    main()
