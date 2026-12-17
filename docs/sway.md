# Sway and foot on SaeOS

## Boot and log in

Run `make dev IMAGE=sway` from the repository root. This builds a separate UEFI
initramfs, boots QEMU with one vCPU, 2 GiB of memory and E1000 networking.
Use `SMP=2 NET=none` for the isolated two-CPU setup.
The first build downloads LLVM sources to build the SaeOS compiler builtins and
libc++ headers. It does not build a guest compiler.

1. Select the VGA text console in QEMU. Log in as `sae` with password `1234`.
2. Type `sway`. Select the VirtIO GPU in the QEMU View menu to see the
   dark blue empty workspace. The VGA console and GPU are separate QEMU displays.
3. Press **Super+Enter** twice. Each foot window starts a native `/bin/sh`.
   Try `id`, `pwd` and `swaymsg -t get_tree`.
4. Press **Ctrl+Alt+F2**, select the text console, log in as `guest` with
   password `1234` and run `sway`. Return to the GPU view. Open a terminal.
5. Switch between desktops with **Ctrl+Alt+F1** and **Ctrl+Alt+F2**.
   **Super+Shift+E** exits the active compositor. Return to VGA for its shell.

Both passwords are public development fixtures derived from
[console.shadow](../configs/console.shadow). Keep this image local. The
interactive image preserves the existing groups of `sae`. The test image
removes all supplementary groups and uses the existing serial console policy
for the test driver. Both local VTs require passwords in both images.

![Two foot terminals on tty1 after returning from tty2](images/sway-sae.png)

![Guest's separate terminal on tty2 in the same QEMU run](images/sway-guest.png)

## Keys

| Shortcut | Action |
| --- | --- |
| Super+Enter | Start standalone foot |
| Super+Shift+Q | Close focused window |
| Super+H/J/K/L | Focus left/down/up/right |
| Super+Shift+H/J/K/L | Move window |
| Super+1–9 | Select workspace |
| Super+Shift+1–9 | Move window to workspace |
| Super+F | Toggle fullscreen |
| Super+R | Resize with H/J/K/L, then Enter or Escape |
| Super+Shift+C | Reload /etc/sway/config |
| Super+Shift+E | Exit |
| Ctrl+Alt+F1/F2 | Switch VT in the kernel |

## Build and architecture

Start with the [build tools](build.md). The desktop additionally uses Clang,
LLD, LLVM tools, CMake, Meson, Ninja, pkg-config, patch, gperf,
wayland-scanner, glib-mkenums, Python 3, ncurses tic, tar, xz and bzip2.
Use OVMF for UEFI. Set `OVMF_PATH` to a complete firmware image if needed.

| Make target | Result |
| --- | --- |
| sway-fetch | Download and SHA-256 verify archives |
| sway-ports | Build target programs and libraries under target/desktop/sysroot |
| initramfs-sway | Create target/desktop/initramfs-sway.cpio |
| dev IMAGE=sway | Boot that image interactively |
| wayland-rootless-test | Exercise two tinywl sessions |
| sway-test | Launch colored clients, inspect pixels and IPC, switch workspaces, restart and force termination |
| foot-test | Check identity, terminal size, process group, Ctrl+C and tiling |
| sway-session-test | Exercise two users, private sockets and 20 VT switches |
| sway-login-test | Verify the interactive password image and open foot as sae |
| desktop-test | Run all five suites on BIOS and UEFI |
| sway-bench | Measure BIOS QEMU at 1024×768 and 1920×1080 |

Use `make wayland-abi-test` for the underlying socket, PTY, pthread and UTF-8
checks. Set `KVM=false` for CPU emulation. Set `SAEOS_PORT_JOBS=4` to limit
build parallelism. For a clean desktop build, start with an empty
`target/desktop`. The standard image and tinywl use the original Wayland sysroot.

Sway 1.10.1 uses the native wlroots 0.18.2 backend, Wayland 1.23.1 and Pixman.
The compositor draws its background with a scene rectangle. The desktop sysroot
adds wayland-protocols 1.41. Clients use shared memory. The backend copies the
rendered image into VirtIO-GPU 2D scanout buffers. Each buffer has its own host
backing, so switching buffers requires uploading the complete frame.

Login creates a private 0700 runtime directory under /run/user for the UID.
Wayland and sway-ipc sockets live there across concurrent logins. The directory
persists until reboot. The foreground job acquires a seat on its controlling VT.
The kernel returns close-on-exec seat and GPU descriptors. VT handoff suspends
presentation and input, releases pressed keys and buttons, and damages the whole
output on return. Changing the VT foreground job revokes the seat. The raw
modeset device remains root-only. The explicit SAEOS_GPU_DEV path is reserved
for privileged diagnostics.

The [source list](../userspace/c-sdk/desktop/sources) and
[checksums](../userspace/c-sdk/desktop/distfiles.sha256) pin desktop dependencies.
The [Wayland fetcher](../userspace/c-sdk/wayland/fetch.sh) and
[LLVM builder](../userspace/c-sdk/llvm/build.sh) pin the base stack and compiler
sources. Source patches are alongside the desktop build script. The image carries
upstream desktop notices in /usr/share/licenses. Redistributors should provide
the corresponding sources and patches under each project's license.

The port uses a subset of GIO for Pango, header-only button names and input
enums, and limited path expansion for configuration files. Use literal or
home-relative paths. There is no XWayland, Mesa, libinput service, bar, wallpaper
helper or desktop bus. The only supported desktop layout is one GPU output.
Foot uses DejaVu Sans Mono, C.UTF-8 and TERM=foot. It disables the large
preallocated SHM pool and uses the compositor's cursor support.

## Troubleshooting

- A blank solid background on the GPU is expected before Super+Enter. If a
  shortcut goes to the host, grab keyboard input in QEMU.
- Start from an authenticated local VT. The serial console cannot acquire a
  graphical seat. Check `id`, `echo $XDG_RUNTIME_DIR` and `sway -d` on VGA.
- Keep VirtIO RNG enabled for activation tokens. Keep tty1 and tty2 in split
  mode. The shared-console tinywl diagnostic command line is unsuitable here.
- Test captures are PPM files under target/desktop. The failure console and
  graphical output are separate. The screenshots above are lossless PNG
  conversions of BIOS QEMU screen dumps.

## Measurements

Local BIOS QEMU runs with TCG, two vCPUs, 2 GiB RAM, a debug kernel and
release desktop ports on 15 December 2026 produced the following samples.

| Display | Sway startup | Idle guest memory increase | Idle QEMU CPU | Mean workspace change |
| --- | ---: | ---: | ---: | ---: |
| 1024×768 | 17.10 s | 24.8 MiB | 24.6% | 122.6 ms |
| 1920×1080 | 18.49 s | 47.8 MiB | 36.0% | 143.1 ms |

Reproduce with `make KVM=false sway-bench` on Linux. Startup is elapsed time
from submitting the command until a screen capture shows the empty workspace,
sampled about every 450 ms. Memory is the decrease in guest /proc/meminfo
MemFree between login and the idle workspace, including caches and scanout.
CPU covers the entire QEMU process over five seconds, with one host core
equal to 100%. The final column averages ten switches between a solid demo
client and an empty workspace, including key injection and screenshot time.
These are individual observations under variable host load. They do not
isolate the compositor's CPU usage or measure sustained frame rate.

The BIOS and UEFI restart tests also ran three additional launches after a
normal exit. Each launch reacquired the same VT. Two exited through the key
binding and the third received SIGKILL. After each exit the shell responded,
and the guest memory difference from the first exit remained at 12 KiB on
both firmware paths. The check flags growth of one 1024×768×4 scanout or
more. It is a coarse check for resource leaks. A separate child probe tests
for inherited seat and GPU descriptors.

## Diskless UEFI desktop

Build the normal netboot image with the desktop overlay using
`make netboot BOOT_TYPE=uefi SWAY=y`. The optional `IS_DEV=y` and
`GNU_CORE_UTILS=y` flags still select the base archive. Its accounts, groups,
passwords and console policy are preserved. The shipped base has only one
ordinary login, `sae`. The two-user regression archive adds `guest` and
removes supplementary groups. The desktop never starts automatically.

For local testing, `make dev IMAGE=sway GPU=gop` runs OVMF with standard VGA and no
VirtIO GPU. Use the development credentials above. Both the console and
desktop appear on the same screen. For network boot use a trusted, isolated
test LAN. PXE and HTTP carry the complete image including password hashes.

### Physical PC checklist

1. Use an x86-64 UEFI machine with wired IPv4 PXE, a supported USB or PS/2
   keyboard and a directly addressable 32-bit RGB or BGR firmware mode.
   Use a lab machine configured to boot the project's unsigned EFI binary.
2. On the server with DHCP already available on the LAN, substitute the
   server interface, IPv4 network address and client MAC below.

   ```sh
   make netboot-serve BOOT_TYPE=uefi SWAY=y \
       NETBOOT_IFACE=enp3s0 NETBOOT_NETWORK=192.168.1.0 \
       NETBOOT_MAC=02:00:00:00:00:01
   ```

3. Select UEFI IPv4 network boot. Verify that iPXE fetches the archive and
   kernel. With `CMDLINE=loglevel=info`, look for `Using firmware GOP framebuffer`
   followed by `GOP software presentation` on serial. Record the dimensions,
   pixel order, stride and write-combining flag. Bochs fallback does not prove GOP.
4. Log in on tty1, type `sway`, press Super+Enter twice and run `id`.
   Disconnect Ethernet after boot and check that the shell still works.
   Switch with Ctrl+Alt+F2. If the base has a second ordinary account, repeat
   there. Return with Ctrl+Alt+F1 and exit with Super+Shift+E. Check the prompt.
5. If text works but graphics fails, check for a native GPU taking precedence,
   an unsupported firmware pixel format or a shared console override. Keep
   split consoles enabled. Record the firmware version and serial log for
   any failure. Physical hardware remains unverified.

### Presentation and validation

At display finalization the kernel prefers native GPUs. Otherwise a validated
GOP output uses the seat API at its original resolution. Pixman writes private
BGRX buffers. The presentation worker copies visible rows to the firmware
framebuffer, swaps channels for RGB and fences writes before completion.
VT handoff drains submissions, clears the display and restores either the
new desktop or the console. There is no hardware page flipping or vsync.

Run `make desktop-gop-test` for geometry and pixel tests, desktop IPC,
terminal job control, crash recovery, VT switching and network boot.
`make netboot-test BOOT_TYPE=uefi SWAY=y` exercises the normal desktop
archive and a two-user fixture using the desktop test kernel. Both boot
through OVMF and iPXE with a loopback HTTP server and no guest disk.
The test disconnects the virtual NIC before login.

QEMU captures from one two-user network boot show the [login](images/gop-login1.png),
[tiled terminals](images/gop-tiled-foot.png), [guest VT](images/gop-session2.png)
and [restored shell](images/gop-restored1.png).

### GOP measurements

`make sway-gop-bench` uses the OVMF-selected mode. These samples used two
vCPUs, 2 GiB RAM and 1280×800. The normal desktop archive was 71 MiB.
Startup includes screenshot polling. Workspace time includes QEMU keyboard
injection and screen capture and does not measure raw copy bandwidth.

| Backend | Sway startup | Idle guest memory increase | Idle QEMU CPU | Mean workspace change |
|---|---:|---:|---:|---:|
| KVM | 0.93 s | 19.6 MiB | 6.6% | 116.7 ms |
| TCG | 13.44 s | 19.6 MiB | 23.8% | 117.9 ms |
