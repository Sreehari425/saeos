# Persistent VirtIO disk image auto-created on first `make run*` and mounted at
# /mnt/virtio via /etc/fstab. Override path/size (`DISK=foo.img DISK_SIZE=8G`)
# or disable (`DISK=` or `DISK=none`). Run `make mkdisk` to recreate it fresh.
DISK ?= target/disk.img
DISK_SIZE ?= 4G
DISK_ENABLED = $(if $(filter-out none false,$(DISK)),$(DISK),)
DISK_ARGS = $(if $(DISK_ENABLED),-drive file=$(DISK_ENABLED)$(COMMA)format=raw$(COMMA)if=none$(COMMA)id=d0 -device virtio-blk-pci$(COMMA)drive=d0$(COMMA)disable-legacy=on)
DISK_DEP = $(if $(DISK_ENABLED),ensure-disk,)
# Create a GPT-partitioned 4 KiB EXT2 playground disk (`DISK=target/disk.img`, mounted on /mnt/virtio via /etc/fstab).
ensure-disk:
	@if [ -n "$(DISK_ENABLED)" ] && [ ! -f "$(DISK_ENABLED)" ]; then \
		$(MAKE) mkdisk DISK='$(DISK_ENABLED)' DISK_SIZE='$(DISK_SIZE)'; \
	fi

mkdisk:
	python3 -c 'import struct, zlib, subprocess, os; img = "$(or $(DISK_ENABLED),target/disk.img)"; size_str = "$(DISK_SIZE)"; mult = {"K":1024,"M":1024**2,"G":1024**3}; n = int(size_str[:-1])*mult[size_str[-1].upper()] if size_str[-1].upper() in mult else int(size_str); total_lba = n // 512; first_lba = 2048; last_lba = total_lba - 2049; os.makedirs(os.path.dirname(img) or ".", exist_ok=True); open(img, "wb").truncate(total_lba * 512); entries = bytearray(128*128); entries[0:16] = bytes([0xAF,0x3D,0xC6,0x0F,0x83,0x84,0x72,0x47,0x8E,0x79,0x3D,0x69,0xD8,0x47,0x7D,0xE4]); entries[16] = 1; struct.pack_into("<QQ", entries, 32, first_lba, last_lba); ecrc = zlib.crc32(entries) & 0xffffffff; hdr = bytearray(512); hdr[0:8] = b"EFI PART"; struct.pack_into("<II", hdr, 8, 0x00010000, 92); struct.pack_into("<QQQQ", hdr, 24, 1, total_lba - 1, 34, total_lba - 34); struct.pack_into("<QIII", hdr, 72, 2, 128, 128, ecrc); hcrc = zlib.crc32(hdr[:92]) & 0xffffffff; struct.pack_into("<I", hdr, 16, hcrc); f = open(img, "r+b"); f.seek(512); f.write(hdr); f.seek(1024); f.write(entries); f.close(); subprocess.run(["mkfs.ext2", "-F", "-b", "4096", "-E", f"offset={first_lba*512},root_owner=1000:1000", "-q", img, str((last_lba - first_lba + 1)//8)], check=True); print(f"Created GPT EXT2 disk: {img} ({size_str})")'
