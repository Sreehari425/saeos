# Building SaeOS

## Native builds

GNU Make drives the native build and QEMU runners. No Nix installation
is required. Install GNU Make, GNU coreutils, Bash, Python 3.11+, NASM,
GNU binutils and the Rust nightly in [`rust-toolchain.toml`](../rust-toolchain.toml)
with rust-src and the `x86_64-unknown-none` and `x86_64-unknown-uefi` targets.
For interactive use, install QEMU, e2fsprogs for disk creation and, for UEFI, OVMF. Set `OVMF_PATH` if
the firmware is outside the standard search paths.

```sh
make defconfig      # Start from the standard configuration on a new checkout
make                # Stage the UEFI boot tree
make run            # Build and boot UEFI
make run BOOT=bios  # Build and boot BIOS
```

### Native boot images

Plain `make` and `make image` assemble a UEFI boot tree. Use `BOOT=bios` for
Multiboot. The explicit `make bios` and `make uefi` targets build just the
corresponding kernel regardless of `BOOT`. Cargo retains its original debug
artifacts for GDB.

```sh
make -j4 image-bios image-uefi
make image GNU_CORE_UTILS=y
make install-image BOOT=uefi DESTDIR=/tmp/saeos-uefi
```

| Directory | Files relative to the image root |
|---|---|
| `target/images/bios/` | `saeos.elf`, `saeos.bin`, `initramfs.cpio` |
| `target/images/uefi/` | `EFI/BOOT/BOOTX64.EFI`, `saeos/initramfs.cpio` |

`install-image` builds the selected image and copies those files directly
into a non-root destination. Existing unrelated files are preserved. Pass
the same options when installing, including `GNU_CORE_UTILS=y` if desired.
Use a fresh destination for distribution. Only the kernel files and the
selected standard or GNU archive are copied. Guest disks, SSH credentials,
firmware state and test fixtures stay separate.

Run `scripts/test-images.sh` with the ISO prerequisites and `grub-file` to
verify both layouts, the ISO archive and installation. Prefix it with
`GNU_CORE_UTILS=y` to check the GNU variant.

### Interactive machines

Use `make menuconfig` to customize drivers. Launching warns about missing
drivers and preserves
your choices. Enable VirGL explicitly before selecting `GPU=virgl`.

- `make run` boots the base image immediately. It uses Cargo’s `dev` profile.
- `make dev` boots the development tools with the dev-kernel profile.
- `make debug` waits for `make gdb` on localhost port 1234. Set the same
  `BOOT` value in both terminals. For an unoptimized development image
  that starts immediately, use `make dev BUILD=debug`.

Choose `IMAGE=base|dev|gpu|wayland|sway|openssl` independently. The GPU
image starts a shared root shell. Wayland and Sway need UEFI and a display.
Use `SSHD=true` with the base image and E1000 after `make prep-sshd`.

Defaults are `BOOT=uefi MEM=2G SMP=1 GPU=virtio NET=e1000 RNG=true` and a
persistent 4 GiB VirtIO disk at `target/disk.img`. KVM is auto-detected.
`MEM` takes precedence over the legacy `RUN_MEM`. Select `GPU=gop` for
firmware graphics alone or `GPU=virgl` for the multi-adapter GL setup.

Extra `QEMU_ARGS` come last. Disable managed devices with `DISK=none`,
`NET=none`, `GPU=none` or `RNG=false` before supplying replacements.
For example:

```sh
make run MEM=1G SMP=2 RNG=false QEMU_ARGS="-device virtio-rng-pci"
```

Add a sound card you can hear with `SOUND`, naming a QEMU audio backend
(`pipewire`, `pa`, `alsa`, `sdl`, ...):

```sh
make run BOOT=bios BUILD=debug SOUND=pipewire                 # AC'97
make run BOOT=bios BUILD=debug SOUND=pipewire SOUND_CARD=hda  # Intel HD Audio
```

QEMU uses KVM when the host has `/dev/kvm`; `KVM=false` turns it off
(every run and test target takes it), and `KVM=true` insists on it.

To play Bad Apple!!, convert the video once (needs `ffmpeg`;
`BAD_APPLE_SRC` is a directory holding `video.mp4`, by default
`../bad-apple-terminal/data`). The result goes into the git-ignored
`initramfs/badapple/`; then run `badapple` in the shell:

```sh
make badapple-data BAD_APPLE_SRC=path/to/data
make run BOOT=bios BUILD=debug SOUND=pipewire
```

## A bootable ISO

Install GRUB with its i386-pc modules, xorriso, dosfstools and mtools.
`make iso` writes a hybrid BIOS/UEFI image to `target/saeos.iso`.
`make iso GNU_CORE_UTILS=y` builds and embeds the GNU archive for both
firmware paths. Use `make iso CMDLINE="loglevel=debug"` to embed kernel
arguments. The standalone flake also offers `nix build .#iso`.

```sh
make iso
sudo dd if=target/saeos.iso of=/dev/sdX bs=4M conv=fsync   # check sdX first: it is overwritten
```

On real hardware, turn Secure Boot off (the kernel is not signed). Under
UEFI from a CD, the initramfs must stay under about 30 MiB (El Torito's
limit); from a USB stick any size boots. `make iso-test` boots an ISO in
QEMU all four ways.

## Booting a test PC over the network

`make netboot` publishes the configured kernel and standard initramfs to
`target/saeos-netboot`. Plug the test PC into the same LAN as the build machine.
The build machine can use Wi-Fi if the access point forwards the wired client's
PXE requests to it. Choose the boot mode that matches the firmware boot entry.

- `BOOT_TYPE=bios` is the default. Select **Legacy LAN / PXE**. GRUB loads the
  kernel over TFTP and the initramfs over HTTP.
- `BOOT_TYPE=uefi` supports x86-64 UEFI IPv4 PXE. Select **UEFI IPv4 Network**
  with Secure Boot disabled for the unsigned SaeOS image. Firmware loads iPXE
  over TFTP, and iPXE loads the kernel, initramfs, and command line over HTTP.
  On the first UEFI server start or test, the build machine downloads the pinned
  iPXE archive into `target/downloads` and verifies its checksum.

Build, publish, and start the server with one command on the build machine.

```sh
make netboot-serve BOOT_TYPE=uefi NETBOOT_IFACE=wlp2s0 NETBOOT_NETWORK=192.168.1.0 \
  NETBOOT_MAC=02:00:00:00:00:01 CMDLINE='loglevel=debug saeos.tty=shared'
```

Replace the example values with the build machine's LAN interface, its IPv4
network address, and the test PC's Ethernet MAC shown by its PXE screen or
router. The server uses `sudo` to open the PXE ports and logs requests in that
terminal. The router continues assigning addresses, and the bench PC receives
its boot file from the build machine. Both modes use the build machine's address
on the selected interface and default to HTTP port 8090. Set
`NETBOOT_HTTP_PORT` to use another port. Press Ctrl-C to stop both servers.

For each build, rerun `make netboot` in another terminal with the server's
`BOOT_TYPE` and the desired `CMDLINE`, then reboot the test PC. The server uses
the same directory and needs no restart for a new build. To serve a different
boot mode, restart `make netboot-serve` with the new `BOOT_TYPE`. `NETBOOT_ROOT`
overrides the staging directory for both targets.
Previous payloads are retained for in-progress boots. To reclaim their space,
stop the server and clear the staging directory before publishing again.

If the firmware tries PXE but the server sees no request, run
`sudo tcpdump -ni wlp2s0 -vv 'udp and (port 67 or port 68 or port 4011)'`
with the actual interface and look for `PXEClient` as the test PC boots. If
the access point separates Wi-Fi from Ethernet, connect both machines to the
same wired LAN for the first test. Run `make netboot-test BOOT_TYPE=bios KVM=false`
or `make netboot-test BOOT_TYPE=uefi KVM=false` to exercise the chosen PXE path
on an isolated QEMU network.

## USB keyboard validation

Enable **USB keyboard input** in `make menuconfig` to use a directly
connected low- or full-speed USB boot keyboard on an xHCI root port. Attach
it before boot. The graphical console uses a US layout. To try it in QEMU,
use `-device qemu-xhci,id=xhci -device usb-kbd,bus=xhci.0,usb_version=1`.
`make usb-keyboard-test` exercises BIOS and UEFI with PS/2 input disabled.

`make usb-keyboard-iso` builds `target/saeos-usb-keyboard.iso` with USB input
enabled and PS/2 input disabled. Use the USB media instructions above, then
cold-boot in UEFI mode with the keyboard plugged directly into a port on
the PC. Log in on the graphical console, run `echo USBKey`, and check that
Ctrl-C interrupts `sleep 30` and that `echo $?` prints `130`. Record the PC
model, firmware version, keyboard model, and physical port used.

## Static C SDK and build tools

`make c-sdk` stages the x86-64 SaeOS C SDK in `target/saeos-sdk`. It
requires host Clang, LLD, and LLVM archive tools in addition to the pinned
Rust toolchain. The compiler wrapper selects the SaeOS sysroot and startup
object.

```sh
target/saeos-sdk/saeos-cc -std=c11 -O2 hello.c -o target/hello
```

The SDK includes a static archive, a C startup object, a linker script, and
headers. Its runtime uses the C locale and UTC. The supported interfaces are
the ones declared in the SDK headers. Formatted I/O currently supports the
integer, string, and character conversions used by the ports, plus fixed-point
output and pointer formatting.

Rust programs linking C libraries can enable `libsaeos`'s `c-runtime` Cargo
feature. This exposes the C library while retaining the Rust entry point,
allocator, and thread-local `errno`. Link the external library archives only;
do not also link the SDK's `crt1.o` or `libc.a`. The `c-sdk` feature includes
`c-runtime` and selects the C `main` startup ABI for standalone C programs.
Both startup paths initialize C environment access, and normal process exit
runs C exit handlers before flushing C streams. `_exit` still skips cleanup.

`make c-runtime-test KVM=false` verifies mixed Rust/C runtime use and normal
exit cleanup on BIOS and UEFI with four CPUs, using a separate build directory.
This is a prerequisite for an OpenSSL-backed Rust client; it does not provide
the OpenSSL port or HTTPS itself.

`make headers_install` dynamically generates all C SDK headers into
`target/saeos-sdk/include` from `#[c_api(...)]`-annotated Rust items in
`userspace/libsaeos` and `shared/graphics/display_public.rs` via `mkheaders`
(no `.h` files are committed to the repository). `make headers_check` generates
the headers and compiles every header under Clang `-std=c11 -Wall -Wextra -Werror`.

`make initramfs-dev` builds `target/initramfs-dev.cpio` with the SDK headers
under `/usr/include`, `libc.a` and `crt1.o` under `/usr/lib`, and the linker
script at `/usr/lib/saeos/user.ld`. See [Native C development and Lua](native-builds.md)
for the complete developer image and its in-guest tools.

`make nasm-port make-port` builds the two guest tools in
`target/saeos-ports/bin`. `make c-sdk-test` boots the C startup, file, and
process tests in QEMU.
`make nasm-port-test` compares guest NASM 3.02's kernel assembly outputs with
host NASM 3.02. `make make-port-test` runs GNU Make 4.4.1 and a recursive
pipe jobserver in SaeOS, then checks incremental builds and failure handling.
The port builds use checksum-verified release archives in
`target/saeos-ports/distfiles`, downloading them on the first build when
needed. The guest requires RTC support for build timestamps.

For the opt-in OpenSSL development image and HTTPS client, see
[OpenSSL and HTTPS](openssl.md).

## Configuration

SaeOS uses a small, declarative kernel configuration system.
The generated `.config` file controls
which kernel features are enabled for a particular build.

```sh
make menuconfig    # Configure interactively
make defconfig     # Use the normal default configuration
make randconfig    # Replace .config with randomized Boolean options
make tinyconfig    # Use a minimal configuration
make olddefconfig  # Refresh an existing configuration
make savedefconfig # Save the current minimal configuration
```

The checked-in configuration templates live in [`configs/`](../configs/).

### Reproducing a random configuration

Run `make randconfig` to assign each Boolean independently with equal
probability, including test-only options. This replaces the active configuration,
backs up the previous one to `.config.old` and refreshes `.config.cargo.toml`.
The printed seed reproduces the same selection on the same option set.

```sh
make randconfig KCONFIG_SEED=0xDEADBEEF
make check
```

Seeds are unsigned 32-bit decimal or hexadecimal integers. Cargo resolves
feature dependencies. Random configurations can fail compilation or boot.
To restore the backup, copy `.config.old` to `.config` and run `make olddefconfig`.

## Optional Nix environment

The flake provides the pinned Rust toolchain and the required build tools.
Plain `nix build` now selects UEFI. Use `nix build .#bios` for the former default.
Packages use `make defconfig` and the same Make installation and ISO targets
as native builds. For Kani, Verus and Lean, enter `nix develop .#verification`.

Build and run the BIOS image:

```sh
nix build .#bios
nix run .#bios
```

Build and run the UEFI image:

```sh
nix build .#uefi
nix run .#uefi
```

Plain `nix run` now boots UEFI. Both interfaces use [runtime.toml](../runtime.toml)
for firmware and hardware defaults, including 2 GiB of memory and one CPU.
Each creates a persistent 4 GiB sparse `target/disk.img` relative to the
launch directory, even outside a checkout. Set `DISK=none` to disable it.
Named firmware apps take precedence over `BOOT`. Environment variables
override the shared settings. For example:

```sh
MEM=4G SMP=4 nix run
CMDLINE="loglevel=debug" nix run .#bios
NET=none DISK=none nix run .#uefi -- -display none
```

Disable managed devices before adding replacements. The launcher splits
`QEMU_ARGS` using shell quoting without evaluating commands, then appends
arguments after `--` verbatim. Set `SAEOS_PRINT_COMMAND=1` to inspect the
runner command without starting QEMU or creating a disk.

Git flakes use the default kernel configuration. Use `make run` for your
local configuration and working tree. You can enter the pinned environment
with `nix develop` and run the same Make commands there.

Make cleanup targets leave Nix result links alone. For optional host-wide
Nix maintenance, `nix-collect-garbage -d` removes old profile generations
and collects unreachable store paths. This affects rollback options
outside SaeOS too.
