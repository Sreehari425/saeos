{ pkgs, packages }:
let
  runtime = pkgs.runCommand "saeos-runtime" { nativeBuildInputs = [ pkgs.bash ]; } ''
    mkdir -p "$out/scripts"
    cp ${../runtime.toml} "$out/runtime.toml"
    cp ${../scripts}/{disk.py,launch.py,runner-{bios,uefi}-x86_64.sh,qemu-child.sh,find-ovmf.sh} "$out/scripts/"
    patchShebangs "$out/scripts"
  '';
  app =
    name: firmware:
    let
      runner = pkgs.writeShellApplication {
        name = "saeos-${name}";
        runtimeInputs = with pkgs; [
          python3
          binutils
          coreutils
          e2fsprogs
          qemu
        ];
        text = ''
          export OVMF_PATH="''${OVMF_PATH:-${pkgs.OVMF.fd}/FV/OVMF.fd}"
          boot=${firmware}
          case "$boot" in
            bios) root=${packages.bios} ;;
            uefi) root=${packages.uefi} ;;
            *) echo "BOOT must be bios or uefi" >&2; exit 2 ;;
          esac
          exec python3 ${runtime}/scripts/launch.py package "$boot" "$root" "$@"
        '';
      };
    in
    {
      type = "app";
      program = "${runner}/bin/saeos-${name}";
    };
in
{
  bios = app "bios" "bios";
  uefi = app "uefi" "uefi";
  default = app "default" ''"''${BOOT:-$(python3 ${runtime}/scripts/launch.py firmware)}"'';
}
