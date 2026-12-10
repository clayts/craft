{
  description = "A code editor for GNOME";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  };

  outputs =
    {
      self,
      nixpkgs,
    }:
    let
      forAllSystems =
        f:
        nixpkgs.lib.genAttrs [ "x86_64-linux" "aarch64-linux" ] (
          system: f nixpkgs.legacyPackages.${system}
        );
    in
    {
      packages = forAllSystems (pkgs: {
        default = pkgs.callPackage ./package.nix { };
      });

      # The package with its tests, which it leaves out to build faster.
      checks = forAllSystems (pkgs: {
        default = self.packages.${pkgs.stdenv.hostPlatform.system}.default.overrideAttrs {
          doCheck = true;
        };
      });

      devShells = forAllSystems (pkgs: {
        default = pkgs.mkShell {
          inputsFrom = [ self.packages.${pkgs.stdenv.hostPlatform.system}.default ];
          # With language servers for each kind of file in the project: Rust,
          # Nix, TOML, CSS, JSON, XML and Markdown, and linters: clippy, which
          # rust-analyzer runs, and rumdl.
          packages = with pkgs; [
            clippy
            nixd
            nixfmt
            rustfmt
            rust-analyzer
            taplo
            vscode-langservers-extracted
            lemminx
            marksman
            rumdl
          ];
          env.RUST_SRC_PATH = "${pkgs.rustPlatform.rustLibSrc}";
          # Find GTK's GSettings schemas under `cargo run`, as the package's
          # wrapper does, keeping GLib's default data directories if unset.
          shellHook = ''
            export XDG_DATA_DIRS="$GSETTINGS_SCHEMAS_PATH:''${XDG_DATA_DIRS:-/usr/local/share:/usr/share}"
          '';
        };
      });

      formatter = forAllSystems (pkgs: pkgs.nixfmt-tree);
    };
}
