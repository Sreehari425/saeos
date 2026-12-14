# Using SaeOS

## Userspace

A normal boot starts one getty per configured terminal. On QEMU, COM1
(`/dev/ttyS0`) opens a shell as `sae` in `/home/sae` on its first launch.
The graphical terminals (`/dev/tty1` and `/dev/tty2`) ask for a password
from boot. Switch with Ctrl+Alt+F1 and Ctrl+Alt+F2. Log in as `sae` with the
demo password `1234`. Type `logout` or `exit` to return
to a login prompt on that terminal. Each login rereads the account and
group files. Type `help` in the shell or use `id` to see the current account.

Use `CMDLINE=saeos.tty=shared` for one console shared by keyboard, display,
and serial. In split mode, `/dev/console` uses COM1 when available and
otherwise the graphical terminal. Boot with `CMDLINE="init=/bin/sh"` for a
root recovery shell there or `CMDLINE=saeos.kshell` for the in-kernel debug
shell. Programs live in [`userspace/`](../userspace/) and build with
`make userspace`.

In a logged-in shell, Ctrl-C interrupts the foreground command and returns
to the prompt with status `130`. At the prompt it clears the current line.

The boot image defines accounts in `/etc/passwd` and group membership in
`/etc/group`. Set the console account in `/etc/saeos/console-user` and
provision its home directory with a matching owner in
[`initramfs.toml`](../initramfs.toml).
Init reads `/etc/saeos/devices` for device group permissions. Its rows
contain a device path, group name, and octal mode. The shipped policy gives
the `video` group access to `/dev/fb0` and the `sound` group access to
`/dev/dsp`. Changes to the running ramfs are lost on reboot.

### TTY mouse selection

Move the mouse on the VGA or UEFI framebuffer console. Drag with the left
button to copy text, then click the middle button to paste into the active
display TTY. In split mode, the text goes to the active virtual terminal. Paste is disabled
while the TTY is in canonical no-echo mode, such as at a password prompt.

**TTY mouse selection** and **USB mouse input** are enabled by default in
`make menuconfig`. PS/2 mice use the auxiliary port. USB boot mice connect
directly to a low- or full-speed xHCI root port. For a Microsoft-compatible
serial mouse, connect it to COM2, boot with `saeos.mouse.serial=com2`, and
use the right button to paste. The `saeos.mouse.no-ps2` flag skips the
auxiliary-port probe.

Launch QEMU with a USB mouse using the debug build.

```sh
make run-debug QEMU_ARGS='-device qemu-xhci,id=xhci -device usb-mouse,bus=xhci.0,usb_version=1'
```

### Console password login

In split mode, `/etc/saeos/ttys` lists the device path, `TERM`, and login
mode for each getty. The modes are `password`, `autologin`,
`autologin-once`, and `console-policy`. The last reads
`/etc/saeos/console-mode`, which ships as `autologin-once`. Set that file
to `password` to prompt from boot or `autologin` to open a shell after
every exit. A missing mode file also selects `autologin`. Shared mode uses
the same console policy. Auto-login uses `/etc/saeos/console-user`.

The initramfs manifest installs [`configs/console.shadow`](../configs/console.shadow)
as `/etc/shadow`, with UID and GID `0` and mode `0o600`. Add a `username:hash`
line per non-root account. A `!` in place of the hash locks the account for
password login.

Generate a compatible Argon2id hash on the host with the `argon2` CLI and
`openssl`. The password is read without echo and passed on standard input.

```bash
(
    IFS= read -rs -p 'Console password: ' saeos_console_password || exit 1
    printf '\n' >&2
    salt="$(openssl rand -hex 16)" || exit 1
    printf '%s' "$saeos_console_password" |
        argon2 "$salt" -id -v 13 -k 19456 -t 2 -p 1 -l 32 -e
)
```

### Pseudoterminals and readiness

Open `/dev/ptmx` to allocate a PTY pair, then query its number and unlock
the slave before opening `/dev/pts/N`. Allocation uses the lowest free
number starting at `0`. The path disappears when the last master descriptor
closes, and the number can be reused once the pair is fully closed.

A new PTY starts in canonical mode at 80×25. The slave supports raw input,
echo control, and timed reads through `VMIN` and `VTIME`. Either endpoint
can set the window size. A changed size sends `SIGWINCH` to the foreground
process group.

Programs can use `libsaeos::descriptor::poll` to wait on TCP and PTY
descriptors together. Both PTY endpoints support nonblocking I/O.
Use `O_CLOEXEC` when opening an endpoint that a child should release
when it execs. The shell launcher in `libsaeos::session` can attach a
user's shell to the slave.

## Initramfs and command line

Files in [`initramfs/`](../initramfs/) appear at `/` after boot. The
[initramfs manifest](../initramfs.toml) lists what goes into the image, and
`make initramfs` builds it. Pass kernel parameters with `CMDLINE`, as in
`make run-debug CMDLINE="loglevel=debug"`. The kernel shows them in
`/proc/cmdline`. See the [VFS source](../kernel/src/fs/mod.rs) and the
[command-line parser](../kernel/src/cmdline.rs) for details.

## IOMMU (Intel VT-d and AMD-Vi)

SaeOS supports hardware DMA remapping through both **Intel VT-d** (ACPI `DMAR`)
and **AMD-Vi** (ACPI `IVRS`), enabled by default via **x86_64 Architecture →
IOMMU DMA remapping** in `make menuconfig`. When firmware exposes an IOMMU,
SaeOS enables strict per-device/per-group DMA isolation automatically.

QEMU's default `i440fx` machine has no IOMMU, so `/proc/iommu` reports
`backend: none` and DMA falls back to direct physical addresses. To test DMA
and Interrupt Remapping in QEMU, boot on `q35` with `kernel-irqchip=split` and
either `intel-iommu` or `amd-iommu`:

```sh
# Intel VT-d with Queued Invalidation + Interrupt Remapping + x2APIC (BIOS / UEFI)
make run-debug QEMU_ARGS="-cpu max -machine q35,kernel-irqchip=split -device intel-iommu,intremap=on,eim=on"
make run-uefi-debug QEMU_ARGS="-cpu max -machine q35,kernel-irqchip=split -device intel-iommu,intremap=on,eim=on"

# AMD-Vi with DMA + Interrupt Remapping + x2APIC (BIOS / UEFI)
make run-debug QEMU_ARGS="-cpu max -machine q35,kernel-irqchip=split -device amd-iommu,intremap=on,dma-remap=on,xtsup=on"
make run-uefi-debug QEMU_ARGS="-cpu max -machine q35,kernel-irqchip=split -device amd-iommu,intremap=on,dma-remap=on,xtsup=on"
```

- `kernel-irqchip=split` is required by QEMU when `intremap=on` is used with KVM
  (and is safe under software TCG emulation too).
- `dma-remap=on` is required for QEMU's `amd-iommu`, which leaves DMA remapping
  off by default; `eim=on` (Intel VT-d) and `xtsup=on` (AMD-Vi) enable x2APIC
  Interrupt Remapping.
- For VirtIO PCI devices (such as `virtio-rng-pci` or `virtio-gpu-pci`), append
  `,iommu_platform=on` to the device flags so QEMU routes VirtIO DMA through the
  virtual IOMMU (SaeOS negotiates `VIRTIO_F_ACCESS_PLATFORM` automatically).

Inspect the active backend, Queued Invalidation / Interrupt Remapping / x2APIC
status, 2 MiB and 1 GiB huge-page counts, hardware units, domains, and recorded
faults from the shell with `cat /proc/iommu`. Override the runtime policy with
`CMDLINE`:

- `saeos.iommu=strict` (default): per-device/per-group IOVA translation, 2 MiB
  and 1 GiB huge I/O pages, scatter-gather and zero-copy streaming DMA support,
  and fault isolation.
- `saeos.iommu=passthrough` (or `pt`): IOMMU active in identity passthrough.
- `saeos.iommu=off` (or `disabled`): skip IOMMU initialization completely.
- `saeos.iommu.intremap=on|off` (default `on`): enable or disable Interrupt
  Remapping independently of DMA remapping.
- `saeos.iommu.ats=on|off` (default `on`): enable or disable PCIe Address
  Translation Services (Device-TLB) for ATS-capable endpoints when the IOMMU
  advertises `ECAP.DI` (VT-d) or `IVHD.IotlbSup` (AMD-Vi).
- `saeos.x2apic=on|off` (default `on`): enable or disable x2APIC Local APIC MSR
  mode + x2APIC Interrupt Remapping (requires `intremap=on` and IOMMU EIM / XT
  support).

Check per-CPU interrupt delivery counts and target CPU affinity with
`cat /proc/interrupts`.

Run `make iommu-test` to execute the automated BIOS and UEFI tests covering
Intel VT-d (QI + IR + x2APIC EIM + SID spoofing protection), AMD-Vi (IR +
x2APIC GA/XT + private IRT isolation), multi-vector MSI-X, ACPI `MCFG` ECAM,
HPET scope discovery, strict translation, unmapped/read-only DMA fault trapping,
2 MiB and 1 GiB huge I/O pages, scatter-gather and zero-copy `StreamingDma`,
`x2apic=off`, `intremap=off`, passthrough, and `off` modes.

### Symmetric Multiprocessing (SMP)

SaeOS supports up to 64 logical x86_64 CPUs on both legacy BIOS and UEFI
(including kernels loaded above 4 GiB), enabled by default via **x86_64
Architecture → Symmetric Multiprocessing (SMP)** in `make menuconfig`. Pass
`-smp <N>` to QEMU to boot with multiple CPUs:

```sh
# 4-CPU SMP boot on BIOS or UEFI (works with KVM or TCG, xAPIC or x2APIC)
make run-debug QEMU_ARGS="-smp 4"
make run-uefi-debug QEMU_ARGS="-smp 4"
```

Inspect every online CPU's logical index, APIC/x2APIC ID, role (`bsp`/`ap`),
x2APIC mode, and local timer ticks with `cat /proc/cpuinfo`. Override SMP
behavior on the kernel command line with `CMDLINE`:

- `saeos.smp=on|off` (default `on`): enable or disable AP bring-up (stay single-CPU).
- `saeos.smp.maxcpus=<N>` (default `64`): cap the maximum number of online CPUs.

Run `make smp-test` to execute the automated BIOS and UEFI SMP test matrix
(4-CPU parallel execution, cross-CPU `WaitQueue` wakeup storm, synchronous TLB
shootdowns, Intel VT-d & AMD-Vi x2APIC under `-smp 4`, `saeos.smp=off`,
`saeos.smp.maxcpus=2`, and Ring 3 `usertest` across 4 CPUs).

For heavy multi-core race hunting, run `make smp-stress` (which sweeps
`SMP_STRESS_CPUS="2 3 4 7 8 16"` under KVM plus MTTCG and UEFI `> 4 GiB`,
testing stale-TLB remote reads, cross-core small/page-heap allocators, atomic
vs racy collision counters, hot spinlock contention, rapid task churn under
continuous `edu` MSI interrupt pressure, and Ring 3 parallel `fork`/COW/FPU/pipe
stress). Override `SMP_STRESS_ROUNDS` and `SMP_STRESS_SEED` to soak longer or
reproduce a specific run.

## Framebuffers and VirtIO-GPU in QEMU

Use `make dev-gpu` for UEFI or `make dev-gpu-bios` for BIOS. Both build in
VirtIO GPU 2D and VirGL and launch the two GPU outputs alongside the boot
console. They start a root shell on the boot console and serial terminal
so every framebuffer is accessible. Use `GPU_DISPLAY` to choose a QEMU
OpenGL frontend. The default is `sdl,gl=core`.

From the shell, `fbinfo` lists the devices. With the default numbering,
`fbtest --device /dev/fb0` draws on the 2D adapter, `/dev/fb1` is the VirGL
adapter, and `/dev/fb2` is the boot console. These launches also accept
`KVM`, `RUN_MEM`, `CMDLINE`, `QEMU_ARGS`, `SOUND`, and `SOUND_CARD`.

Enable **Drivers → VirtIO GPU 2D** through `make menuconfig`, then boot with
standard VGA and a separate modern VirtIO GPU. Use `run-uefi-debug` for UEFI.

```sh
make run-debug QEMU_ARGS='-vga std -device virtio-gpu-pci,id=saeos-gpu,disable-legacy=on,xres=1024,yres=768'
```

The QEMU window shows the boot console on VGA (BIOS) or GOP (UEFI). With
the GTK frontend, use the **View** menu to select each VirtIO output.
Run `fbinfo` or read `/proc/fb` to see the numbered devices, their PCI
addresses, modes, and rendering support. `fbtest` draws to `/dev/fb0` by
default. Use `fbtest --device /dev/fb1` to draw to a different display.
Each VirtIO output keeps its last presented frame when the app closes.
Only opening the boot display's own framebuffer pauses console drawing.

SaeOS numbers successfully initialized independent displays by PCI address,
followed by the boot display. When the boot display is the only framebuffer,
it is `/dev/fb0`. Pass `saeos.fb=00:06.0` or `saeos.fb=boot` in `CMDLINE`
to make that display `/dev/fb0` for the boot. The remaining displays retain
their relative order. A bad or unavailable selection uses the default.
The default device policy grants the `video` group access to `/dev/fb0`.
Additional nodes start root-only. Grant access with a device rule such as
`/dev/fb1 video 0660` in `/etc/saeos/devices` for an image that has `/dev/fb1`.

For Bad Apple with both displays and software emulation (`KVM=false`), use
`SOUND=pipewire SOUND_CARD=ac97`. With QEMU 11.1.3, repeatedly resizing
the GTK window during playback triggered HDA output-buffer overruns and
audible skips. AC97 kept the audio on time in the same resize test. To
check an HDA run, add `-trace hda_audio_overrun` to `QEMU_ARGS`.

For framebuffer apps, use `libsaeos::fb::Framebuffer::present(x, y, width, height)`
after writing pixels through the mapping or the file. The rectangle is in
pixels, measured from the top left. The legacy framebuffer geometry is fixed at boot.

Use `modetest --list` to see the native display nodes and their modes, then
try `modetest --device /dev/display0 --mode 1280x720 --frames 24` on the
plain VirtIO output. Use `modetest --list-gpus` to group outputs by card.
A display server can submit updates to several heads through one
`/dev/gpu/N/modeset` descriptor. The API reference covers permissions,
buffer lifetimes, and a two-head QEMU launch. [SaeOS native display API](display-api.md)

Run `make virtio-gpu-test` to check both boot paths and the generated
Bad Apple clip. `make fb-multi-test` uses two separate VirtIO devices and
checks that their scanouts and framebuffer handles are independent.

### VirGL

Enable **Drivers → VirtIO GPU VirGL** in `make menuconfig`. This also
enables the 2D driver. For example, to boot with a plain 2D adapter, a GL
adapter, and the standard VGA/GOP console, use a GL-capable QEMU display.

```sh
make run-uefi-debug CMDLINE='saeos.fb=00:06.0' \
  QEMU_ARGS="-display sdl,gl=core -vga none -nic none \
    -device virtio-gpu-gl-pci,id=saeos-gpu-b,addr=0x06,disable-legacy=on,xres=800,yres=600 \
    -device VGA,addr=0x04 \
    -device virtio-gpu-pci,id=saeos-gpu-a,addr=0x05,disable-legacy=on,xres=1024,yres=768"
```

List the GL adapter first so the SDL frontend can create its renderer context.
`fbinfo` reports `render: VirGL` for the adapter offering the classic
VirGL capability set. `fbtest` still uses the 2D presentation path. The
kernel's separate VirGL test verifies rendering by clearing an offscreen
target twice and comparing every pixel after each readback.

Run `make virtio-gpu-virgl-test` to check this on BIOS and UEFI. The test
defaults to `VIRGL_TEST_DISPLAY=sdl,gl=core` and also accepts another OpenGL
backend, for example `VIRGL_TEST_DISPLAY=gtk,gl=on` on a compatible QEMU
build. The UEFI test used desktop SDL on QEMU 11.1.3. SDL offscreen failed
during renderer reinitialization after the UEFI firmware handoff.
A desktop backend may report its window size as the guest's boot
mode. In the VirGL test, each framebuffer's dimensions are checked
against the mode reported for that adapter in `/proc/fb`.
See the [QEMU VirGL documentation](https://www.qemu.org/docs/master/system/devices/virtio/virtio-gpu.html#virtio-gpu-virglrenderer)
for host requirements.

## Networking

The default configuration uses DHCP on a QEMU Intel E1000 NIC. The toggle
in `make menuconfig` is **Drivers → Intel E1000 networking**. The shell starts
while the DHCP client acquires a lease. Run `ip a` (or `ip address show`) to
see the Ethernet interface, link state, MAC address, MTU, and IPv4 address
once assigned. Read `/proc/netcfg` for the gateway, nameservers, and packet
counters.

```sh
# Software emulation
make run-debug KVM=false QEMU_ARGS="-cpu max -nic user,model=e1000"

# Hardware acceleration, with RDRAND exposed by the host
make run-debug KVM=true QEMU_ARGS="-cpu host -nic user,model=e1000"
```

At the SAEOS prompt, try `ping -c 3 10.0.2.2` to reach QEMU's virtual gateway.
`ping -c 3 example.com` also resolves the hostname and tries the resulting
IPv4 address. QEMU user networking reliably answers gateway pings. External
ICMP depends on the host configuration. Hostname resolution uses UDP DNS
and reads random bytes from the kernel CSPRNG via `/dev/urandom`. The CSPRNG
can seed from CPU RDRAND or a modern VirtIO entropy device. To use host
entropy with guest RDRAND disabled, enable **Drivers → VirtIO entropy**
and use this QEMU command.

```sh
make run-debug KVM=false QEMU_ARGS="-cpu max,-rdrand -nic user,model=e1000 -object rng-random,id=hostrng,filename=/dev/urandom -device virtio-rng-pci,rng=hostrng,disable-legacy=on"
```

If no entropy source is available, random reads report `ENODEV`. While
the kernel is waiting for a seed, reads report `EAGAIN`. Numeric ping and
DHCP remain available.

Use `curl http://HOST[:PORT][/PATH]` for a single plain HTTP download. It
prints the response body to stdout. TCP gets its initial sequence numbers
and ephemeral ports from the same CSPRNG. `make rng-test KVM=false` checks
the CPU, VirtIO, and no-entropy paths on BIOS and UEFI. The VirtIO tests
include hostname ping and a local HTTP download.

Boot options are `net=off`, the default `net=dhcp`, and
`net=static net.addr=10.0.2.15/24 net.gateway=10.0.2.2`. A static gateway
is optional for local traffic. `net.dns=10.0.2.3` overrides DHCP DNS and
accepts up to two comma-separated IPv4 addresses. With no configured
resolver, use a numeric destination. The first driver targets the
emulated 82540EM device.


## SSH development images

Normal boot leaves SSH disabled. To try it from the Linux host running QEMU,
set the password for the SaeOS account `sae` and start the VM.

```sh
make prep-sshd
make run-sshd
```

The setup asks for the new password in the Linux terminal with echo disabled.
It saves the Argon2id hash and per-VM keys under `target/ssh-dev`. Rerun
`make prep-sshd` to change the password. The same credential works for SaeOS
console login. The host's Linux account keeps its own credentials.

`make run-sshd` forwards host `127.0.0.1:2222` to guest port `22` on the QEMU
user network. PID 1 supervises the service alongside getty. Once the guest
prints `sshd: listening`, open a second terminal in the SaeOS repository on
the Linux host. Run the following command and enter the password you chose
during setup.

```sh
ssh -p 2222 -o PreferredAuthentications=password \
  -o HostKeyAlias=saeos-dev \
  -o UserKnownHostsFile=target/ssh-dev/known_hosts \
  -o StrictHostKeyChecking=yes sae@127.0.0.1
```

Use `make run-debug SSHD=true` or `make run-uefi-debug SSHD=true` for the
same setup with the regular debug runner options. The `saeos.sshd=on` boot
flag also selects the private image with either debug target. SSH needs the
e1000 network driver and a guest entropy source. Image provisioning uses
host OpenSSH and the `argon2` CLI. The BIOS and UEFI fixture
`make ssh-test KVM=false` uses temporary credentials and localhost forwards.

For manual provisioning, put the credentials in a private initramfs overlay.
Keep the overlay out of source control and the Nix store, and restrict
access to the image itself.

- Put an unencrypted Ed25519 host key at `/etc/saeos/sshd/host_ed25519_key` with
  owner `0:0` and mode `0600`. Generate it on the host with
  `ssh-keygen -t ed25519 -N '' -f host_ed25519_key`. Keep the same private key
  when rebuilding a given VM and use `host_ed25519_key.pub` to pin its identity
  in the client's known-hosts file.
- Give `/etc/saeos/sshd/config`, the policy directories, and
  `/etc/saeos/sshd/authorized_keys/<account>` root ownership and no group or
  other write bits. Each authorized-keys line takes a plain OpenSSH Ed25519
  public key with an optional comment. The stock image defines the locked
  `_sshd` worker account and group in `/etc/passwd` and `/etc/group`.
- An `allow` row accepts `publickey`, `password`, or `publickey,password`.
  Password logins use the same `/etc/shadow` as console login. Use the Argon2id
  profile described above to replace the demo shadow for every SSH-enabled
  image that uses passwords. Root and the worker account cannot log in over SSH.

The stock image includes this policy for QEMU's user-mode network.

```text
listen 10.0.2.15:22
allow_from 10.0.2.2/32
worker _sshd
allow sae publickey,password
```

With QEMU host forwarding `hostfwd=tcp:127.0.0.1:2222-:22`, connect from the
host using a client with strict key exchange support, such as OpenSSH 9.6
or later.

```sh
printf '[127.0.0.1]:2222 %s\n' "$(cat host_ed25519_key.pub)" > saeos-known-hosts
ssh -p 2222 -o UserKnownHostsFile=saeos-known-hosts \
  -o StrictHostKeyChecking=yes -i client_key sae@127.0.0.1
```

Use `-o PreferredAuthentications=password` for password login. Interactive
PTY sessions support terminal resize and shell exit status.

A private LAN pilot requires independent review of the in-tree cryptography,
transport, and broker boundary. Use a unique host key and replacement system
passwords, bind to the guest's pilot IPv4 address, and set `allow_from` to the
pilot subnet.
