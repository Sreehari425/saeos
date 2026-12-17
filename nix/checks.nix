{
  pkgs,
  packages,
  toolchain,
}:
{
  artifacts =
    pkgs.runCommand "saeos-artifacts"
      {
        nativeBuildInputs = [
          pkgs.file
          pkgs.grub2
          pkgs.libarchive
        ];
      }
      ''
        file ${packages.bios}/saeos.elf | grep 'ELF 64-bit'
        grub-file --is-x86-multiboot ${packages.bios}/saeos.bin
        file ${packages.uefi}/EFI/BOOT/BOOTX64.EFI | grep -E 'EFI.*application'
        for archive in ${packages.bios}/initramfs.cpio ${packages.uefi}/saeos/initramfs.cpio; do
          bsdtar -tf "$archive" > contents
          grep -E '(^|/)bin/sh$' contents
          if grep -E '(^|/)test/' contents; then exit 1; fi
        done
        file ${packages.iso}/saeos.iso | grep 'ISO 9660'
        touch "$out"
      '';
  std-lock =
    pkgs.runCommand "saeos-std-lock"
      {
        nativeBuildInputs = [
          pkgs.gnumake
          toolchain.rustToolchain
          pkgs.python3
        ];
      }
      ''
        cd ${../.}
        make check-std-lock
        touch "$out"
      '';
}
