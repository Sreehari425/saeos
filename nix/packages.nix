{
  pkgs,
  toolchain,
  deps,
}:
let
  inherit (deps) vendor packageMetadata isoTools;
  inherit (toolchain) rustPlatform;
  cargoBuild =
    target:
    rustPlatform.buildRustPackage {
      pname = "${packageMetadata.name}-${target}";
      version = packageMetadata.version;
      src = ../.;
      cargoDeps = vendor;

      nativeBuildInputs = with pkgs; [
        nasm
        binutils
      ];

      dontUseCargoParallelTests = true;
      dontFixup = true;
      doCheck = false;
      auditable = false;

      buildPhase = ''
        runHook preBuild
        # Git flakes omit the ignored .config files. Resolve defaults
        # just as Make does, preserving .config for path: flakes.
        cargo run --frozen --locked -p ratconf -- olddefconfig
        features="$(cargo run --quiet --frozen --locked -p ratconf -- features)"
        feature_args=()
        if [ -n "$features" ]; then
          feature_args=(--features "$features")
        fi
        cargo build --frozen --locked -p ${packageMetadata.name} --target ${target} "''${feature_args[@]}"
        # The initramfs ships next to the kernel, not inside it; it
        # carries the user programs.
        cargo build --frozen --locked --release \
          -p hello -p usertest -p init -p getty -p login -p sh -p sshd -p coreutils \
          -Zjson-target-spec -Zbuild-std=core,alloc \
          -Zbuild-std-features=compiler-builtins-mem \
          --target userspace/x86_64-saeos.json
        cargo run --frozen --locked -p mkinitramfs -- build initramfs.toml -o initramfs.cpio
        runHook postBuild
      '';

      installPhase = ''
        runHook preInstall
        mkdir -p "$out"
        ${
          if target == "x86_64-unknown-none" then
            ''
              objcopy -O elf32-i386 \
                target/${target}/debug/${packageMetadata.name} \
                "$out/saeos.bin"
              cp target/${target}/debug/${packageMetadata.name} "$out/saeos.elf"
              cp initramfs.cpio "$out/initramfs.cpio"
            ''
          else
            ''
              mkdir -p "$out/EFI/BOOT"
              cp target/${target}/debug/${packageMetadata.name}.efi "$out/EFI/BOOT/BOOTX64.EFI"
              mkdir -p "$out/saeos"
              cp initramfs.cpio "$out/saeos/initramfs.cpio"
            ''
        }
        runHook postInstall
      '';
    };
  bios = cargoBuild "x86_64-unknown-none";
  uefi = cargoBuild "x86_64-unknown-uefi";
  # The hybrid ISO, from the two kernels above; boots under BIOS and
  # UEFI, as a CD or written to a USB stick.
  iso = pkgs.runCommand "${packageMetadata.name}-iso" { nativeBuildInputs = isoTools; } ''
    mkdir -p "$out"
    bash ${../scripts/make-iso.sh} \
      ${bios}/saeos.elf \
      ${uefi}/EFI/BOOT/BOOTX64.EFI \
      ${bios}/initramfs.cpio \
      "$out/saeos.iso"
  '';
in
{
  inherit bios uefi iso;
  default = bios;
}
