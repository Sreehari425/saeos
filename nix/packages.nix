{
  pkgs,
  toolchain,
  deps,
}:
let
  build =
    firmware:
    toolchain.rustPlatform.buildRustPackage {
      pname = "${deps.packageMetadata.name}-${firmware}";
      inherit (deps.packageMetadata) version;
      src = ../.;
      cargoDeps = deps.vendor;
      nativeBuildInputs = [
        pkgs.gnumake
        pkgs.nasm
        pkgs.binutils
        pkgs.python3
      ]
      ++ pkgs.lib.optionals (firmware == "iso") deps.isoTools;
      dontFixup = true;
      doCheck = false;
      auditable = false;
      CARGO_NET_OFFLINE = "true";
      buildPhase = ''
        runHook preBuild
        patchShebangs scripts
        sha256sum Cargo.lock userspace/std-library.Cargo.lock > "$TMPDIR/locks"
        make defconfig
        runHook postBuild
      '';
      installPhase = ''
        runHook preInstall
        ${
          if firmware == "iso" then
            ''
              make iso
              install -Dm644 target/saeos.iso "$out/saeos.iso"
            ''
          else
            ''
              make install-image BOOT=${firmware} DESTDIR="$out"
            ''
        }
        sha256sum -c "$TMPDIR/locks"
        runHook postInstall
      '';
    };
  firmwareImages = {
    bios = build "bios";
    uefi = build "uefi";
  };
  defaults = builtins.fromTOML (builtins.readFile ../runtime.toml);
in
firmwareImages
// {
  iso = build "iso";
  default = firmwareImages.${defaults.boot.firmware};
}
