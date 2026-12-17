{ pkgs, packages }:
let
  inherit (packages) bios uefi;
  biosApp = pkgs.writeShellApplication {
    name = "saeos-bios";
    runtimeInputs = [ pkgs.qemu ];
    # CMDLINE="loglevel=debug" nix run .#bios
    text = ''
      exec qemu-system-x86_64 \
        -m 1G \
        -kernel ${bios}/saeos.bin \
        -initrd ${bios}/initramfs.cpio \
        -append "''${CMDLINE:-}" \
        -serial stdio \
        -no-reboot \
          "$@"
    '';
  };

  uefiApp = pkgs.writeShellApplication {
    name = "saeos-uefi";
    runtimeInputs = [ pkgs.qemu ];
    text = ''
      esp_dir="$(mktemp -d -t saeos-uefi-esp.XXXXXX)"
      trap 'rm -rf "$esp_dir"' EXIT
      cp -R ${uefi}/. "$esp_dir/"
      chmod -R u+w "$esp_dir"
      if [ -n "''${CMDLINE:-}" ]; then
        printf '%s\n' "$CMDLINE" > "$esp_dir/saeos/cmdline.txt"
      fi

      # Not exec: the trap must outlive QEMU to delete the ESP copy.
      qemu-system-x86_64 \
        -m 1G \
        -bios ${pkgs.OVMF.fd}/FV/OVMF.fd \
        -drive format=raw,file=fat:rw:"$esp_dir" \
        -serial stdio \
        -no-reboot \
        "$@"
    '';
  };
in
{
  bios = {
    type = "app";
    program = "${biosApp}/bin/saeos-bios";
  };
  uefi = {
    type = "app";
    program = "${uefiApp}/bin/saeos-uefi";
  };
  default = {
    type = "app";
    program = "${biosApp}/bin/saeos-bios";
  };
}
