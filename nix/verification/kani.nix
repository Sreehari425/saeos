{ pkgs }:
let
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
in
kaniVerifier
