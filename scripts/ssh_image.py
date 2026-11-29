#!/usr/bin/env python3
"""Build a private QEMU SSH image using stable local development credentials."""

import argparse
import fcntl
import getpass
import os
from pathlib import Path
import secrets
import shlex
import shutil
import subprocess
import sys
import tempfile
import warnings


def overlay(directory, base, name, files):
    manifest = []
    for index, (target, (contents, mode)) in enumerate(files.items()):
        source = directory / f"{name}-{index}"
        source.write_text(contents)
        source.chmod(0o600)
        manifest.append(f"[[file]]\nsource = '{source.name}'\ntarget = '{target}'\nmode = {mode:#o}\n")
    manifest_path = directory / f"{name}.toml"
    manifest_path.write_text("\n".join(manifest))
    additions = directory / f"{name}-overlay.cpio"
    subprocess.run(["target/debug/mkinitramfs", "build", manifest_path, "-o", additions], check=True)
    additions.chmod(0o600)
    image = directory / f"{name}.cpio"
    with open(image, "wb", opener=lambda path, flags: os.open(path, flags, 0o600)) as output:
        for path in (base, additions):
            with path.open("rb") as source:
                shutil.copyfileobj(source, output)
    return image


def key(directory, name):
    path = directory / name
    subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", path], check=True)
    return path


def public(path):
    return subprocess.check_output(["ssh-keygen", "-y", "-f", path], text=True)


def password_hash(password):
    return subprocess.check_output(
        ["argon2", secrets.token_hex(16), "-id", "-k", "19456", "-t", "2", "-p", "1",
         "-l", "32", "-e"], input=password,
    ).decode().strip()


def read_password(directory, set_password):
    legacy = directory / "sae-password"
    if not set_password and legacy.is_file():
        password = legacy.read_bytes().removesuffix(b"\n")
    else:
        with warnings.catch_warnings():
            warnings.simplefilter("error", getpass.GetPassWarning)
            try:
                password = getpass.getpass("New SaeOS password for sae: ").encode()
                confirmation = getpass.getpass("Confirm SaeOS password: ").encode()
            except (EOFError, getpass.GetPassWarning):
                raise ValueError("run make prep-sshd from an interactive terminal") from None
        if password != confirmation:
            raise ValueError("passwords do not match")
    if not 1 <= len(password) <= 256 or b"\n" in password or password == b"1234":
        raise ValueError("choose a non-demo password of 1 to 256 bytes")
    return password


def dev_shadow(directory, set_password):
    saved = directory / "shadow"
    if not set_password and saved.is_file():
        return saved.read_text()
    record = password_hash(read_password(directory, set_password))
    return f"root:!\nsae:{record}\n_sshd:!\n"


def client_config(known_hosts):
    path = str(known_hosts.resolve()).replace("\\", "\\\\").replace('"', '\\"').replace("%", "%%")
    return (
        "Host saeos\n"
        "    HostName 127.0.0.1\n"
        "    Port 2222\n"
        "    User sae\n"
        "    PreferredAuthentications password\n"
        "    HostKeyAlias saeos-dev\n"
        f'    UserKnownHostsFile "{path}"\n'
        "    StrictHostKeyChecking yes\n"
    )


def build_dev_image(base, directory, set_password=False):
    directory.mkdir(mode=0o700, parents=True, exist_ok=True)
    directory.chmod(0o700)
    with (directory / ".lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        write_dev_image(base, directory, set_password)


def write_dev_image(base, directory, set_password):
    shadow = dev_shadow(directory, set_password)
    for name in ("host_ed25519_key", "client_ed25519_key"):
        if not (directory / name).exists():
            key(directory, name)
    host = directory / "host_ed25519_key"
    client = directory / "client_ed25519_key"

    files = {
        "/etc/shadow": (shadow, 0o600),
        "/etc/saeos/sshd/host_ed25519_key": (host.read_text(), 0o600),
        "/etc/saeos/sshd/authorized_keys/sae": (public(client), 0o644),
    }
    known_hosts = directory / "known_hosts"
    ssh_config = directory / "ssh_config"
    with tempfile.TemporaryDirectory(prefix="build-", dir=directory) as temporary:
        work = Path(temporary)
        image = overlay(work, base, "initramfs", files)
        (work / "shadow").write_text(shadow)
        (work / "known_hosts").write_text(f"saeos-dev {public(host)}")
        (work / "ssh_config").write_text(client_config(known_hosts))
        (work / "shadow").replace(directory / "shadow")
        (work / "known_hosts").replace(known_hosts)
        (work / "ssh_config").replace(ssh_config)
        image.replace(directory / "initramfs.cpio")
    print(f"SSH image ready. Connect from the host with ssh -F {shlex.quote(str(ssh_config))} saeos")


if __name__ == "__main__":
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--set-password", action="store_true")
    parser.add_argument("base", type=Path)
    parser.add_argument("directory", type=Path)
    args = parser.parse_args()
    try:
        build_dev_image(args.base, args.directory, args.set_password)
    except KeyboardInterrupt:
        sys.exit("ssh-dev-image: cancelled")
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        sys.exit(f"ssh-dev-image: {error}")
