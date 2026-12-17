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
        toolchain = import ./nix/toolchain.nix { inherit pkgs; };
        deps = import ./nix/dependencies.nix { inherit pkgs toolchain; };
        packages = import ./nix/packages.nix { inherit pkgs toolchain deps; };
      in
      {
        inherit packages;
        apps = import ./nix/apps.nix { inherit pkgs packages; };
        checks = import ./nix/checks.nix { inherit pkgs packages toolchain; };
        devShells = import ./nix/shell.nix { inherit pkgs toolchain deps; };
      }
    );
}
