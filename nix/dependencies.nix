{ pkgs, toolchain }:
let
  inherit (toolchain) rustPlatform;
  cargoManifest = builtins.fromTOML (builtins.readFile ../kernel/Cargo.toml);
  packageMetadata = cargoManifest.package;

  # User programs build `core` and `alloc` from source (-Zbuild-std),
  # which needs the standard library workspace's own dependencies.
  # Pure evaluation cannot read the toolchain's library/Cargo.lock, so
  # a copy is kept in the repository (`make check` verifies it still
  # matches rust-toolchain.toml's toolchain) and vendored next to ours.
  vendor = pkgs.symlinkJoin {
    # The name the generated cargo config points at.
    name = "cargo-vendor-dir";
    paths = [
      (rustPlatform.importCargoLock { lockFile = ../Cargo.lock; })
      (rustPlatform.importCargoLock { lockFile = ../userspace/std-library.Cargo.lock; })
    ];
  };

  # What scripts/make-iso.sh needs (GRUB for the BIOS half; the UEFI
  # half is the kernel itself).
  isoTools = with pkgs; [
    binutils
    grub2
    xorriso
    mtools
    dosfstools
  ];

in
{
  inherit vendor packageMetadata isoTools;
}
