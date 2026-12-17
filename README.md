# SaeOS

SaeOS is a small, experimental x86_64 operating system written in Rust. It boots
on BIOS and UEFI and runs in QEMU. The project explores the whole stack, from
boot and memory management to scheduling, userspace, and filesystems.

## Quick start

With Nix, boot SaeOS in QEMU from the repository root:

```sh
nix run           # UEFI
nix run .#bios    # BIOS
```

Both create a persistent `target/disk.img` in the launch directory.
Use `DISK=none nix run` to skip disk creation.

A normal boot opens an interactive shell. Run `help` to see the available commands.

For the opt-in software-rendered desktop, see [Sway and foot](docs/sway.md).

## Documentation

See the [documentation index](docs/README.md) for build and configuration
instructions, usage, development, and the roadmap.

## License

SaeOS is free software released under the [GNU Affero General Public License
version 3 only](LICENSE) (`AGPL-3.0-only`). See [REUSE.toml](REUSE.toml) for
file-level licensing, [AUTHORS](AUTHORS) for authorship, and
[MAINTAINERS](MAINTAINERS) for project maintenance.
