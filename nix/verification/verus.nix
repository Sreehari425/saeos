{ pkgs }:
let
  verusVersion = pkgs.lib.removeSuffix "\n" (
    builtins.readFile ../../verification/verus/VERUS_VERSION
  );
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
in
verus
