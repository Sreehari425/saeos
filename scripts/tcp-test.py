#!/usr/bin/env python3
"""Run TCP integration checks against local HTTP and echo peers."""

import contextlib
import http.server
import os
import signal
import socket
import subprocess
import sys
import threading

BODY = b"SAEOS TCP fixture.\n" * 512
ECHO = bytes(range(256)) * 48


class HTTP(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path != "/body":
            self.send_error(404)
            return
        self.send_response(200)
        self.send_header("Content-Length", str(len(BODY)))
        self.end_headers()
        self.wfile.write(BODY)

    def log_message(self, *_):
        pass


def echo(port):
    with socket.create_connection(("127.0.0.1", port), timeout=10) as stream:
        stream.sendall(ECHO)
        stream.shutdown(socket.SHUT_WR)
        data = bytearray()
        while chunk := stream.recv(4096):
            data.extend(chunk)
            if len(data) > len(ECHO):
                raise ValueError("echo returned excess bytes")
        if data != ECHO:
            raise ValueError(f"echo mismatch ({len(data)} bytes)")


def main(argv):
    with http.server.ThreadingHTTPServer(("127.0.0.1", 0), HTTP) as server, \
            contextlib.closing(socket.socket()) as reserved:
        reserved.bind(("127.0.0.1", 0))
        closed_port = reserved.getsockname()[1]
        with socket.socket() as forwarding:
            forwarding.bind(("127.0.0.1", 0))
            echo_port = forwarding.getsockname()[1]
        threading.Thread(target=server.serve_forever, daemon=True).start()
        env = dict(os.environ)
        env["CMDLINE"] = (
            "loglevel=warn net=static net.addr=10.0.2.15/24 net.gateway=10.0.2.2 "
            f"init=/test/bin/usertest -- tcp {server.server_port} {closed_port}"
        )
        env["QEMU_TEST_TIMEOUT"] = "40"
        env["QEMU_TEST_EXPECT"] = "usertest: tcp PASS"
        command = argv + [
            "-netdev", f"user,id=saenet,ipv6=off,hostfwd=tcp:127.0.0.1:{echo_port}-:4040",
            "-device", "e1000,netdev=saenet,mac=52:54:00:12:34:56",
        ]
        with subprocess.Popen(command, env=env, start_new_session=True,
                              stdout=subprocess.PIPE, stderr=subprocess.STDOUT) as child:
            try:
                echoed = False
                for line in child.stdout:
                    sys.stdout.buffer.write(line)
                    sys.stdout.buffer.flush()
                    if b"usertest: tcp listening" in line:
                        echo(echo_port)
                        echoed = True
                status = child.wait()
                if status == 0 and not echoed:
                    raise ValueError("guest never reached the echo test")
                return status
            except (OSError, ValueError) as error:
                print(f"tcp-test: {error}", file=sys.stderr)
                if child.poll() is None:
                    os.killpg(child.pid, signal.SIGTERM)
                return 1
            finally:
                server.shutdown()


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
