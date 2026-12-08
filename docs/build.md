# Building SaeOS

## Nix (recommended)

The flake provides the pinned Rust toolchain and the required build tools.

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

To enter the development shell:

```sh
nix develop
```

## Using the local toolchain

You need Rust nightly as specified in [`rust-toolchain.toml`](../rust-toolchain.toml),
NASM, GNU binutils, QEMU, and GNU Make. The Rust targets used by the kernel are
`x86_64-unknown-none` and `x86_64-unknown-uefi`.

```sh
make bios       # Build the BIOS kernel
make uefi       # Build the UEFI kernel
make run        # Build and boot the BIOS kernel in QEMU
make run-uefi   # Build and boot the UEFI kernel in QEMU
```

For a faster debug-oriented build that uses the [QEMU runner scripts](../scripts/):

```sh
make run-debug
make run-uefi-debug
```

Pass extra QEMU arguments with `QEMU_ARGS`:

```sh
make run-uefi QEMU_ARGS="-m 1G -smp 2"
```

Add a sound card you can hear with `SOUND`, naming a QEMU audio backend
(`pipewire`, `pa`, `alsa`, `sdl`, ...):

```sh
make run-debug SOUND=pipewire                 # AC'97
make run-debug SOUND=pipewire SOUND_CARD=hda  # Intel HD Audio
```

QEMU uses KVM when the host has `/dev/kvm`; `KVM=false` turns it off
(every run and test target takes it), and `KVM=true` insists on it.

To play Bad Apple!!, convert the video once (needs `ffmpeg`;
`BAD_APPLE_SRC` is a directory holding `video.mp4`, by default
`../bad-apple-terminal/data`). The result goes into the git-ignored
`initramfs/badapple/`; then run `badapple` in the shell:

```sh
make badapple-data BAD_APPLE_SRC=path/to/data
make run-debug SOUND=pipewire
```

## A bootable ISO

`make iso` writes `target/saeos.iso`, which boots under BIOS (through
GRUB) and UEFI, as a CD or written to a USB stick; `nix build .#iso` builds
the same from the flake. The command line is built in
(`make iso CMDLINE="loglevel=debug"`).

```sh
make iso
sudo dd if=target/saeos.iso of=/dev/sdX bs=4M conv=fsync   # check sdX first: it is overwritten
```

On real hardware, turn Secure Boot off (the kernel is not signed). Under
UEFI from a CD, the initramfs must stay under about 30 MiB (El Torito's
limit); from a USB stick any size boots. `make iso-test` boots an ISO in
QEMU all four ways.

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

`make headers_install` dynamically generates all C SDK headers into
`target/saeos-sdk/include` from `#[c_api(...)]`-annotated Rust items in
`userspace/libsaeos` and `shared/graphics/display_public.rs` via `mkheaders`
(no `.h` files are committed to the repository). `make headers_check` generates
the headers and compiles every header under Clang `-std=c11 -Wall -Wextra -Werror`.

`make initramfs-dev` builds `target/initramfs-dev.cpio` with the SDK headers
under `/usr/include`, `libc.a` and `crt1.o` under `/usr/lib`, and the linker
script at `/usr/lib/saeos/user.ld`. Boot the developer image with `make run-dev`
and run `cat /usr/include/stdio.h` at the SaeOS prompt.

`make nasm-port make-port` builds the two guest tools in
`target/saeos-ports/bin`. `make c-sdk-test` boots the C startup, file, and
process tests in QEMU.
`make nasm-port-test` compares guest NASM 3.02's kernel assembly outputs with
host NASM 3.02. `make make-port-test` runs GNU Make 4.4.1 and a recursive
pipe jobserver in SaeOS, then checks incremental builds and failure handling.
The port builds use checksum-verified release archives in
`target/saeos-ports/distfiles`, downloading them on the first build when
needed. The guest requires RTC support for build timestamps.

## Configuration

SaeOS uses a small, declarative kernel configuration system.
The generated `.config` file controls
which kernel features are enabled for a particular build.

```sh
make menuconfig    # Configure interactively
make defconfig     # Use the normal default configuration
make tinyconfig    # Use a minimal configuration
make olddefconfig  # Refresh an existing configuration
make savedefconfig # Save the current minimal configuration
```

The checked-in configuration templates live in [`configs/`](../configs/).
