{
  description = "Wings";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    { nixpkgs, rust-overlay, ... }:
    let
      system = "x86_64-linux";

      pkgs = import nixpkgs {
        inherit system;
        overlays = [ rust-overlay.overlays.default ];
      };

      rust = pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml;

      libraries = with pkgs; [
        wayland
        libxkbcommon
        vulkan-loader
        vulkan-headers
        libGL
        libgbm
        fontconfig
        freetype
        libx11
        libxcb
        libxcursor
        libxi
        libxrandr
      ];
    in
    {
      formatter.${system} = pkgs.nixfmt;

      devShells.${system}.default = pkgs.mkShell {
        packages = with pkgs; [
          rust
          pkg-config
          clang
          lld
          cmake
          ninja
          just
          goose-cli
        ];

        buildInputs = libraries;

        LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath libraries;
      };
    };
}
