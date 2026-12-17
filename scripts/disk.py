"""Publish a complete SaeOS GPT/EXT2 disk atomically, even on concurrent starts."""

import os
import re
import struct
import subprocess
import tempfile
import zlib
from uuid import UUID
from pathlib import Path


def prepare(path, size, replace=False):
    disk = Path(path)
    if disk.is_file() and not replace:
        return
    if disk.is_symlink() or (disk.exists() and not disk.is_file()):
        raise ValueError(f"refusing to format {disk}")
    if not re.fullmatch(r"[1-9][0-9]*[KMGkmg]?", size):
        raise ValueError("DISK_SIZE must be bytes or a size such as 4G")
    suffix = size[-1].upper()
    length = (
        int(size[:-1]) * 1024 ** " KMG".index(suffix) if suffix in "KMG" else int(size)
    )
    if length < 4 * 1024**2 or length % 512:
        raise ValueError("DISK_SIZE must be sector aligned and at least 4M")
    disk.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=disk.parent) as tmp:
        image = Path(tmp) / "disk.img"
        format_image(image, length)
        if replace:
            os.replace(image, disk)
        else:
            try:
                os.link(image, disk)
            except FileExistsError:
                if not disk.is_file():
                    raise


def format_image(img, size):
    total_lba = size // 512
    first_lba = 2048
    last_lba = total_lba - 2049
    entries = bytearray(128 * 128)
    # Linux filesystem data partition, encoded in GPT byte order.
    entries[:16] = UUID("0fc63daf-8483-4772-8e79-3d69d8477de4").bytes_le
    entries[16] = 1
    struct.pack_into("<QQ", entries, 32, first_lba, last_lba)
    ecrc = zlib.crc32(entries) & 0xFFFFFFFF
    hdr = bytearray(512)
    hdr[0:8] = b"EFI PART"
    struct.pack_into("<II", hdr, 8, 0x00010000, 92)
    struct.pack_into("<QQQQ", hdr, 24, 1, total_lba - 1, 34, total_lba - 34)
    struct.pack_into("<QIII", hdr, 72, 2, 128, 128, ecrc)
    hcrc = zlib.crc32(hdr[:92]) & 0xFFFFFFFF
    struct.pack_into("<I", hdr, 16, hcrc)
    with img.open("wb") as f:
        f.truncate(size)
        f.seek(512)
        f.write(hdr)
        f.seek(1024)
        f.write(entries)
    subprocess.run(
        [
            "mkfs.ext2",
            "-F",
            "-b",
            "4096",
            "-E",
            f"offset={first_lba*512},root_owner=1000:1000",
            "-q",
            img,
            str((last_lba - first_lba + 1) // 8),
        ],
        check=True,
    )
