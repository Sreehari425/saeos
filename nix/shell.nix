{
  pkgs,
  toolchain,
  deps,
}:
let
  inherit (toolchain) rustToolchain;
  mkShell =
    extra:
    pkgs.mkShell {
      nativeBuildInputs =
        with pkgs;
        [
          rustToolchain
          qemu
          nasm
          binutils
          llvm
          llvmPackages.clang-unwrapped
          lld
          gnumake
          gnupatch
          cmake
          glib.dev
          gperf
          ncurses
          meson
          ninja
          pkg-config
          wayland-scanner
          curl
          dnsmasq
          iproute2
          util-linux
          gdb
          # The test and media scripts (check-wav.py, bav.py, ...) and
          # make badapple-data.
          python3
          openssh
          libargon2
          git
          e2fsprogs
          file
          which
          unzip
          zip
          bc
          ffmpeg
        ]
        ++ extra
        ++ deps.isoTools;
      shellHook = ''
        # The UEFI runner needs firmware; keep a user-provided path.
        export OVMF_PATH="''${OVMF_PATH:-${pkgs.OVMF.fd}/FV/OVMF.fd}"
        echo "Rust OS Development Environment Loaded!"
        echo "Target toolchain: $(rustc --version)"
      '';
    };
in
{
  default = mkShell [ ];
  verification = mkShell (
    [ pkgs.lean4 ]
    ++ pkgs.lib.optionals (pkgs.stdenv.hostPlatform.system == "x86_64-linux") [
      pkgs.systemd
      (import ./verification/kani.nix { inherit pkgs; })
      (import ./verification/verus.nix { inherit pkgs; })
    ]
  );
}
