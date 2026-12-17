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
          glib.bin
          openssl.bin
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
          hostname
          unzip
          zip
          bc
          perl
          bison
          flex
          gettext
          autoconf
          automake
          libtool
          texinfo
          zstd
          ffmpeg
        ]
        ++ pkgs.lib.optional pkgs.stdenv.hostPlatform.isLinux pkgs.kmod
        ++ extra
        ++ deps.isoTools;
      PKG_CONFIG_PATH_FOR_BUILD = "${pkgs.wayland-scanner.dev}/lib/pkgconfig";
      # Host TableGen needs the Nix sysroot. Guest builds use unwrapped Clang.
      SAEOS_HOST_CC = "${pkgs.llvmPackages.clang}/bin/clang";
      SAEOS_HOST_CXX = "${pkgs.llvmPackages.clang}/bin/clang++";
      SAEOS_HOST_LDFLAGS = pkgs.lib.optionalString pkgs.stdenv.hostPlatform.isLinux "-Wl,-rpath,${pkgs.stdenv.cc.cc.lib}/lib";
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
