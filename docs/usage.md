# Using SaeOS

## Userspace

A normal boot starts one getty per configured terminal. On QEMU, COM1
(`/dev/ttyS0`) opens a shell as `sae` in `/home/sae` on its first launch.
The graphical terminal (`/dev/tty1`) asks for a password from boot. Log in
as `sae` with the demo password `1234`. Type `logout` or `exit` to return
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
the slave before opening `/dev/pts/N`. A new PTY starts in canonical mode
at 80×25. The slave supports raw input, echo control, and timed reads
through `VMIN` and `VTIME`. Either endpoint can set the window size.
A changed size sends `SIGWINCH` to the foreground process group.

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
