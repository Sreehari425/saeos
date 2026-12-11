#!/usr/bin/env python3
"""OpenSSL integration tests: loopback-only host peers, no public network."""

import argparse
import datetime
import os
from pathlib import Path
import socket
import ssl
import subprocess
import threading
import time

ROOT = Path(__file__).resolve().parent.parent
FIXTURE = ROOT / "target/openssl-fixture"
BODY = b"SAEOS verified HTTPS fixture.\n" * 1024


def command(*args):
    subprocess.run(
        args, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL
    )


def prepare():
    FIXTURE.mkdir(parents=True, exist_ok=True)
    command(
        "openssl",
        "req",
        "-x509",
        "-newkey",
        "rsa:2048",
        "-nodes",
        "-keyout",
        str(FIXTURE / "ca.key"),
        "-out",
        str(FIXTURE / "ca.pem"),
        "-days",
        "2",
        "-subj",
        "/CN=SAEOS test root",
        "-addext",
        "basicConstraints=critical,CA:TRUE",
        "-addext",
        "keyUsage=critical,keyCertSign,cRLSign",
        "-addext",
        "subjectKeyIdentifier=hash",
    )
    command(
        "openssl",
        "req",
        "-new",
        "-newkey",
        "rsa:2048",
        "-nodes",
        "-keyout",
        str(FIXTURE / "server.key"),
        "-out",
        str(FIXTURE / "server.csr"),
        "-subj",
        "/CN=saeos.test",
    )
    (FIXTURE / "ext.cnf").write_text(
        "subjectAltName=DNS:saeos.test,IP:10.0.2.2\nextendedKeyUsage=serverAuth\nbasicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature,keyEncipherment\nsubjectKeyIdentifier=hash\nauthorityKeyIdentifier=keyid,issuer\n"
    )
    command(
        "openssl",
        "x509",
        "-req",
        "-in",
        str(FIXTURE / "server.csr"),
        "-CA",
        str(FIXTURE / "ca.pem"),
        "-CAkey",
        str(FIXTURE / "ca.key"),
        "-CAcreateserial",
        "-days",
        "1",
        "-extfile",
        str(FIXTURE / "ext.cnf"),
        "-out",
        str(FIXTURE / "server.pem"),
    )
    command(
        "openssl",
        "pkey",
        "-in",
        str(FIXTURE / "server.key"),
        "-pubout",
        "-out",
        str(FIXTURE / "server.pub"),
    )
    (FIXTURE / "index").write_text("")
    (FIXTURE / "serial").write_text("1000")
    (FIXTURE / "index.attr").write_text("unique_subject = no\n")
    (FIXTURE / "sign.cnf").write_text(f"""[ca]
default_ca=test
[test]
database={FIXTURE}/index
new_certs_dir={FIXTURE}
certificate={FIXTURE}/ca.pem
private_key={FIXTURE}/ca.key
serial={FIXTURE}/serial
default_md=sha256
policy=policy
x509_extensions=server
[policy]
commonName=supplied
[server]
subjectAltName=IP:10.0.2.2
extendedKeyUsage=serverAuth
basicConstraints=critical,CA:FALSE
keyUsage=critical,digitalSignature,keyEncipherment
subjectKeyIdentifier=hash
authorityKeyIdentifier=keyid,issuer
""")
    now = datetime.datetime.now(datetime.timezone.utc)
    for name, start, end in [
        ("expired", now - datetime.timedelta(days=3), now - datetime.timedelta(days=2)),
        ("future", now + datetime.timedelta(days=1), now + datetime.timedelta(days=2)),
    ]:
        command(
            "openssl",
            "ca",
            "-batch",
            "-config",
            str(FIXTURE / "sign.cnf"),
            "-in",
            str(FIXTURE / "server.csr"),
            "-out",
            str(FIXTURE / f"{name}.pem"),
            "-startdate",
            start.strftime("%Y%m%d%H%M%SZ"),
            "-enddate",
            end.strftime("%Y%m%d%H%M%SZ"),
        )
    (FIXTURE / "wrong.cnf").write_text(
        "subjectAltName=DNS:wrong.test\nextendedKeyUsage=serverAuth\nbasicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature,keyEncipherment\nsubjectKeyIdentifier=hash\nauthorityKeyIdentifier=keyid,issuer\n"
    )
    command(
        "openssl",
        "x509",
        "-req",
        "-in",
        str(FIXTURE / "server.csr"),
        "-CA",
        str(FIXTURE / "ca.pem"),
        "-CAkey",
        str(FIXTURE / "ca.key"),
        "-CAserial",
        str(FIXTURE / "ca.srl"),
        "-days",
        "1",
        "-extfile",
        str(FIXTURE / "wrong.cnf"),
        "-out",
        str(FIXTURE / "wrong.pem"),
    )
    command(
        "openssl",
        "req",
        "-new",
        "-newkey",
        "ec",
        "-pkeyopt",
        "ec_paramgen_curve:P-256",
        "-nodes",
        "-keyout",
        str(FIXTURE / "ecdsa.key"),
        "-out",
        str(FIXTURE / "ecdsa.csr"),
        "-subj",
        "/CN=saeos.test",
    )
    command(
        "openssl",
        "x509",
        "-req",
        "-in",
        str(FIXTURE / "ecdsa.csr"),
        "-CA",
        str(FIXTURE / "ca.pem"),
        "-CAkey",
        str(FIXTURE / "ca.key"),
        "-CAserial",
        str(FIXTURE / "ca.srl"),
        "-days",
        "1",
        "-extfile",
        str(FIXTURE / "ext.cnf"),
        "-out",
        str(FIXTURE / "ecdsa.pem"),
    )
    (FIXTURE / "message").write_bytes(b"abc")
    (FIXTURE / "request").write_bytes(b"GET /body HTTP/1.0\r\n\r\n")
    (FIXTURE / "empty.pem").write_text("")
    lines = []
    # Test-only files are packaged separately, never into the distributable image.
    for name in [
        "ca.pem",
        "server.pem",
        "server.key",
        "server.pub",
        "message",
        "request",
        "empty.pem",
    ]:
        lines += [
            "[[file]]",
            f'source = "{FIXTURE/name}"',
            f'target = "/test/{name}"',
            "mode = 384",
            "",
        ]
    lines += [
        "[[file]]",
        f'source = "{ROOT}/target/saeos-ports/openssl-test"',
        'target = "/test/openssl-test"',
        "mode = 493",
        "",
    ]
    for name in [
        "sha_test",
        "aesgcmtest",
        "errtest",
        "x509_time_test",
        "threadstest",
        "entropy-test",
        "network-test",
        "allocation-test",
    ]:
        lines += [
            "[[file]]",
            f'source = "{ROOT}/target/saeos-ports/{"" if name in ("entropy-test", "network-test", "allocation-test") else "upstream-tests/"}{name}"',
            f'target = "/test/{name}"',
            "mode = 493",
            "",
        ]
    source = ROOT / "target/saeos-ports/src/openssl-saeos-3.5.10/test"
    for name in ["rsakey.pem", "store/8489a545.0"]:
        lines += [
            "[[file]]",
            f'source = "{source}/recipes/90-test_threads_data/{name}"',
            f'target = "/test/threads/{name}"',
            "mode = 384",
            "",
        ]
    lines += [
        "[[file]]",
        f'source = "{source}/default.cnf"',
        'target = "/test/threads/default.cnf"',
        "mode = 384",
        "",
    ]
    (FIXTURE / "manifest.toml").write_text("\n".join(lines))
    subprocess.run(
        [
            "cargo",
            "run",
            "--quiet",
            "-p",
            "mkinitramfs",
            "--",
            "build",
            "target/openssl-image.toml",
            "--add-manifest",
            str(FIXTURE / "manifest.toml"),
            "-o",
            str(FIXTURE / "initramfs.cpio"),
        ],
        cwd=ROOT,
        check=True,
    )


class Server:
    def __init__(self, version, certificate="server", behavior="normal"):
        self.behavior = behavior
        self.certificate = certificate
        self.socket = socket.socket()
        self.socket.bind(("127.0.0.1", 0))
        self.socket.listen()
        self.socket.settimeout(0.2)
        self.port = self.socket.getsockname()[1]
        self.stop = threading.Event()
        self.errors = []
        self.names = []
        self.ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        self.ctx.minimum_version = version
        self.ctx.maximum_version = version
        self.ctx.load_cert_chain(
            FIXTURE / f"{certificate}.pem",
            FIXTURE / ("ecdsa.key" if certificate == "ecdsa" else "server.key"),
        )
        self.ctx.set_servername_callback(
            lambda stream, name, context: self.names.append(name)
        )
        self.thread = threading.Thread(target=self.run, daemon=True)
        self.thread.start()

    def run(self):
        while not self.stop.is_set():
            try:
                conn, _ = self.socket.accept()
            except socket.timeout:
                continue
            except OSError:
                break
            threading.Thread(target=self.serve, args=(conn,), daemon=True).start()

    def serve(self, conn):
        try:
            if self.behavior == "stall":
                time.sleep(35)
                return
            with self.ctx.wrap_socket(conn, server_side=True) as stream:
                stream.settimeout(10)
                request = b""
                while b"\r\n\r\n" not in request:
                    part = stream.recv(1024)
                    if not part:
                        return
                    request += part
                    if len(request) > 8192:
                        raise ValueError("excess request")
                header = (
                    b"HTTP/1.0 200 OK\r\n\r\n"
                    if self.behavior == "eof"
                    else f"HTTP/1.0 200 OK\r\nContent-Length: {len(BODY)}\r\n\r\n".encode()
                )
                # Tiny writes exercise record fragmentation and the 16 KiB TCP buffers.
                response = header + (
                    BODY[:-16] if self.behavior == "truncated" else BODY
                )
                for offset in range(0, len(response), 503):
                    stream.sendall(response[offset : offset + 503])
                if self.behavior == "eof":
                    stream.unwrap().close()
        except (ssl.SSLError, ConnectionError, TimeoutError):
            pass  # Invalid trust is expected.
        except Exception as error:
            self.errors.append(error)
        finally:
            conn.close()

    def close(self):
        self.stop.set()
        self.socket.close()
        self.thread.join(timeout=2)


class EchoServer:
    def __init__(self):
        self.socket = socket.socket()
        self.socket.bind(("127.0.0.1", 0))
        self.socket.listen()
        self.socket.settimeout(0.2)
        self.port = self.socket.getsockname()[1]
        # Bound but never listening: avoid a race over an unused port.
        self.refused = socket.socket()
        self.refused.bind(("127.0.0.1", 0))
        self.refused_port = self.refused.getsockname()[1]
        self.blocked = socket.socket()
        self.blocked.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 1024)
        self.blocked.bind(("127.0.0.1", 0))
        self.blocked.listen()
        self.blocked.settimeout(0.2)
        self.blocked_port = self.blocked.getsockname()[1]
        self.stop = threading.Event()
        self.thread = threading.Thread(target=self.run, daemon=True)
        self.blocked_thread = threading.Thread(target=self.hold, daemon=True)
        self.thread.start()
        self.blocked_thread.start()

    def hold(self):
        while not self.stop.is_set():
            try:
                conn, _ = self.blocked.accept()
            except socket.timeout:
                continue
            except OSError:
                return
            with conn:
                self.stop.wait(60)

    def run(self):
        while not self.stop.is_set():
            try:
                conn, _ = self.socket.accept()
            except socket.timeout:
                continue
            except OSError:
                return
            with conn:
                conn.settimeout(0.2)
                while not self.stop.is_set():
                    try:
                        data = conn.recv(4096)
                        if not data:
                            break
                        conn.sendall(data)
                    except socket.timeout:
                        continue
                    except OSError:
                        break

    def close(self):
        self.stop.set()
        self.socket.close()
        self.refused.close()
        self.blocked.close()
        self.thread.join(timeout=2)
        self.blocked_thread.join(timeout=2)


def run_guest(
    args,
    init,
    expected,
    network=True,
    no_entropy=False,
    host_client=False,
    virtio=False,
):
    env = dict(os.environ)
    env["INITRAMFS"] = str(FIXTURE / "initramfs.cpio")
    env["CMDLINE"] = (
        f"loglevel=warn net=static net.addr=10.0.2.15/24 net.gateway=10.0.2.2 init={init}"
    )
    env["QEMU_TEST_TIMEOUT"] = "180"
    env["QEMU_TEST_EXPECT"] = expected
    options = [
        "-m",
        "2G",
        "-smp",
        "4",
        "-cpu",
        "max,-rdrand" if no_entropy or virtio else "max",
    ]
    if network:
        options += [
            "-netdev",
            "user,id=saenet,ipv6=off",
            "-device",
            "e1000,netdev=saenet",
        ]
    else:
        options += ["-nic", "none"]
    if virtio:
        options += [
            "-object",
            "rng-random,id=tlsrng,filename=/dev/urandom",
            "-device",
            "virtio-rng-pci,rng=tlsrng,disable-legacy=on",
        ]
    port = None
    if host_client:
        with socket.socket() as reserved:
            reserved.bind(("127.0.0.1", 0))
            port = reserved.getsockname()[1]
        options[options.index("user,id=saenet,ipv6=off")] = (
            f"user,id=saenet,ipv6=off,hostfwd=tcp:127.0.0.1:{port}-:4040"
        )
    if args.no_kvm:
        options += ["-accel", "tcg"]
    cmd = ["./scripts/run-qemu-test.sh", args.runner, args.kernel, *options]
    if not host_client:
        subprocess.run(cmd, cwd=ROOT, env=env, check=True)
        return
    errors = []

    def client():
        ctx = ssl.create_default_context(cafile=str(FIXTURE / "ca.pem"))
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline:
            try:
                with socket.create_connection(("127.0.0.1", port), timeout=2) as conn:
                    with ctx.wrap_socket(conn, server_hostname="saeos.test") as stream:
                        stream.sendall(b"GET / HTTP/1.0\r\n\r\n")
                        data = b""
                        while chunk := stream.recv(8192):
                            data += chunk
                        if b"HTTP/1.0 200 ok" not in data:
                            raise ValueError("wrong TLS server response")
                        stream.unwrap().close()
                return
            except (ConnectionError, TimeoutError):
                time.sleep(0.1)
            except Exception as error:
                errors.append(error)
                return
        errors.append(ValueError("guest TLS server did not accept connection"))

    worker = None
    with subprocess.Popen(
        cmd, cwd=ROOT, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT
    ) as process:
        for line in process.stdout:
            print(line.decode(errors="replace"), end="", flush=True)
            if b"openssl: starting guest server" in line and worker is None:
                worker = threading.Thread(target=client, daemon=True)
                worker.start()
        status = process.wait()
    if worker:
        worker.join(timeout=35)
    if status or worker is None or worker.is_alive() or errors:
        raise ValueError(f"guest server failed: status={status}, errors={errors}")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("runner")
    parser.add_argument("kernel")
    parser.add_argument("--no-kvm", action="store_true")
    parser.add_argument("--no-clock", action="store_true")
    args = parser.parse_args()
    prepare()
    if args.no_clock:
        server = Server(ssl.TLSVersion.TLSv1_3)
        try:
            run_guest(
                args,
                f"/test/openssl-test -- no-clock {server.port}",
                "HTTPS requires a wall clock\nopenssl: unavailable wall clock PASS",
            )
        finally:
            server.close()
        return
    echo = EchoServer()
    try:
        run_guest(
            args,
            f"/test/network-test -- {echo.port} {echo.refused_port} {echo.blocked_port}",
            "openssl: network failure paths PASS",
        )
    finally:
        echo.close()
    for version in [ssl.TLSVersion.TLSv1_2, ssl.TLSVersion.TLSv1_3]:
        server = Server(
            version, "ecdsa" if version == ssl.TLSVersion.TLSv1_3 else "server"
        )
        bad = [Server(version, name) for name in ["expired", "future", "wrong"]] + [
            Server(version, behavior="truncated"),
            Server(version, behavior="stall"),
        ]
        eof = Server(version, behavior="eof")
        try:
            run_guest(
                args,
                f"/test/openssl-test -- {server.port} {eof.port} "
                + " ".join(str(s.port) for s in bad),
                "openssl: pthread and concurrent crypto PASS\nopenssl: verified HTTPS PASS\nopenssl: ALL PASS",
                virtio=(version == ssl.TLSVersion.TLSv1_3),
            )
            if server.errors:
                raise ValueError(server.errors)
            if "saeos.test" not in server.names:
                raise ValueError("DNS SNI was not sent")
        finally:
            server.close()
            eof.close()
            for s in bad:
                s.close()
    run_guest(
        args,
        "/test/openssl-test -- server",
        "openssl: guest server PASS",
        host_client=True,
    )
    run_guest(
        args,
        "/test/openssl-test -- no-rng",
        "openssl: unavailable entropy PASS",
        network=False,
        no_entropy=True,
    )


if __name__ == "__main__":
    main()
