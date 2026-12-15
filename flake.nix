{
  description = "A Nix Flake for a bare-metal Rust Operating System";

  inputs = {
    nixpkgs.url = "github:nixos/nixpkgs/nixos-unstable";
    rust-overlay.url = "github:oxalica/rust-overlay";
    utils.url = "github:numtide/flake-utils";
  };

  outputs =
    {
      self,
      nixpkgs,
      rust-overlay,
      utils,
    }:
    utils.lib.eachDefaultSystem (
      system:
      let
        overlays = [ (import rust-overlay) ];
        pkgs = import nixpkgs { inherit system overlays; };

        rustToolchain = pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml;
        rustPlatform = pkgs.makeRustPlatform {
          cargo = rustToolchain;
          rustc = rustToolchain;
        };
        cargoManifest = builtins.fromTOML (builtins.readFile ./kernel/Cargo.toml);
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
            (rustPlatform.importCargoLock { lockFile = ./Cargo.lock; })
            (rustPlatform.importCargoLock { lockFile = ./userspace/std-library.Cargo.lock; })
          ];
        };

        cargoBuild =
          target:
          rustPlatform.buildRustPackage {
            pname = "${packageMetadata.name}-${target}";
            version = packageMetadata.version;
            src = ./.;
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

        # Formal verification tools are provided by the development shell,
        # but are not part of the OS build or test dependencies.
        kaniVersion = "0.68.0";
        kaniBundle = pkgs.fetchurl {
          url = "https://github.com/model-checking/kani/releases/download/kani-${kaniVersion}/kani-${kaniVersion}-x86_64-unknown-linux-gnu.tar.gz";
          hash = "sha256-MuK0hNc+3gu/ZKLPCHnEJZQiSX2K7E7mfUSN6a54Q9M=";
        };
        kaniRustToolchain = pkgs.rust-bin.nightly."2026-08-21".default;
        kaniHome =
          pkgs.runCommand "kani-home-${kaniVersion}"
            {
              nativeBuildInputs = [ pkgs.autoPatchelfHook ];
              buildInputs = [
                pkgs.stdenv.cc.cc.lib
                pkgs.zlib
              ];
            }
            ''
              mkdir -p "$out/kani-${kaniVersion}"
              tar -xzf ${kaniBundle} --strip-components=1 -C "$out/kani-${kaniVersion}"
              chmod -R u+w "$out/kani-${kaniVersion}"
              ln -s ${kaniRustToolchain} "$out/kani-${kaniVersion}/toolchain"
            '';
        kaniCrate = pkgs.fetchCrate {
          pname = "kani-verifier";
          version = kaniVersion;
          hash = "sha256-Sw3+vYRXIQu2vMu54t2j/z0Ig17wePWnt2sAGDpybIw=";
        };
        kaniVerifier =
          (pkgs.makeRustPlatform {
            cargo = kaniRustToolchain;
            rustc = kaniRustToolchain;
          }).buildRustPackage
            {
              pname = "kani-verifier";
              version = kaniVersion;
              src = kaniCrate;
              cargoLock.lockFile = "${kaniCrate}/Cargo.lock";
              nativeBuildInputs = [
                pkgs.autoPatchelfHook
                pkgs.makeWrapper
              ];
              buildInputs = [
                pkgs.stdenv.cc.cc.lib
                pkgs.zlib
              ];
              doCheck = false;
              postInstall = ''
                wrapProgram "$out/bin/cargo-kani" --set KANI_HOME "${kaniHome}"
                wrapProgram "$out/bin/kani" --set KANI_HOME "${kaniHome}"
              '';
            };

        verusVersion = pkgs.lib.removeSuffix "\n" (builtins.readFile ./verification/verus/VERUS_VERSION);
        verusArchive = pkgs.fetchurl {
          url = "https://github.com/verus-lang/verus/releases/download/release/${verusVersion}/verus-${verusVersion}-x86-linux.zip";
          hash = "sha256-86ARkpLfiFXkQ12oEwvuGHOw5qYMMGrM+BoI6mh7ujw=";
        };
        verusRustToolchain = pkgs.rust-bin.stable."1.99.1".default.override {
          extensions = [
            "rustc-dev"
            "rust-src"
          ];
        };
        verus = pkgs.stdenvNoCC.mkDerivation {
          pname = "verus";
          version = verusVersion;
          src = verusArchive;
          nativeBuildInputs = [
            pkgs.unzip
            pkgs.autoPatchelfHook
            pkgs.makeWrapper
          ];
          buildInputs = [
            pkgs.stdenv.cc.cc.lib
            pkgs.zlib
            verusRustToolchain
            pkgs.rustup
          ];
          dontBuild = true;
          installPhase = ''
            mkdir -p "$out/libexec/verus" "$out/bin"
            unzip -q "$src" -d "$out/libexec/verus"
            chmod -R u+w "$out/libexec/verus"
            autoPatchelf "$out/libexec/verus"
            for tool in verus cargo-verus; do
              cat > "$out/bin/$tool" <<EOF
            #!/bin/sh
            set -eu
            rustup_home="\$(mktemp -d)"
            trap 'rm -rf "\$rustup_home"' EXIT
            mkdir -p "\$rustup_home/toolchains"
            ln -s ${verusRustToolchain} "\$rustup_home/toolchains/1.99.1-x86_64-unknown-linux-gnu"
            export RUSTUP_HOME="\$rustup_home"
            export RUSTUP_TOOLCHAIN="1.99.1-x86_64-unknown-linux-gnu"
            export VERUS_Z3_PATH="$out/libexec/verus/verus-x86-linux/z3"
            export PATH="${pkgs.rustup}/bin:${verusRustToolchain}/bin:\$PATH"
            "$out/libexec/verus/verus-x86-linux/$tool" "\$@"
            EOF
              chmod +x "$out/bin/$tool"
            done
          '';
        };

        bios = cargoBuild "x86_64-unknown-none";
        uefi = cargoBuild "x86_64-unknown-uefi";

        # What scripts/make-iso.sh needs (GRUB for the BIOS half; the UEFI
        # half is the kernel itself).
        isoTools = with pkgs; [
          binutils
          grub2
          xorriso
          mtools
          dosfstools
        ];

        # The hybrid ISO, from the two kernels above; boots under BIOS and
        # UEFI, as a CD or written to a USB stick.
        iso = pkgs.runCommand "${packageMetadata.name}-iso" { nativeBuildInputs = isoTools; } ''
          mkdir -p "$out"
          bash ${./scripts/make-iso.sh} \
            ${bios}/saeos.elf \
            ${uefi}/EFI/BOOT/BOOTX64.EFI \
            ${bios}/initramfs.cpio \
            "$out/saeos.iso"
        '';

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
        packages = {
          inherit bios uefi iso;
          default = bios;
        };

        apps = {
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
        };

        devShells.default = pkgs.mkShell {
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
              lean4
              ffmpeg
            ]
            # Upstream verifier release assets are currently packaged for Linux x86_64.
            ++ (
              if system == "x86_64-linux" then
                [
                  kaniVerifier
                  kaniRustToolchain
                  verus
                  verusRustToolchain
                ]
              else
                [ ]
            )
            ++ isoTools;

          shellHook = ''
            # The UEFI runner needs firmware; keep a user-provided path.
            export OVMF_PATH="''${OVMF_PATH:-${pkgs.OVMF.fd}/FV/OVMF.fd}"
            echo "Rust OS Development Environment Loaded!"
            echo "Target toolchain: $(rustc --version)"
          '';
        };
      }
    );
}
