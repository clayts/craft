{
  lib,
  rustPlatform,
  pkg-config,
  wrapGAppsHook4,
  git,
  gtk4,
  libadwaita,
  gtksourceview5,
  libspelling,
  glib,
}:

let
  manifest = (lib.importTOML ./Cargo.toml).package;
in
rustPlatform.buildRustPackage {
  pname = manifest.name;
  inherit (manifest) version;

  src = lib.fileset.toSource {
    root = ./.;
    fileset = lib.fileset.unions [
      ./Cargo.toml
      ./Cargo.lock
      ./build.rs
      ./data
      ./src
    ];
  };
  cargoLock.lockFile = ./Cargo.lock;

  strictDeps = true;
  nativeBuildInputs = [
    pkg-config
    wrapGAppsHook4
    # For glib-compile-resources.
    glib
  ];
  buildInputs = [
    gtk4
    libadwaita
    gtksourceview5
    libspelling
  ];
  # A launcher for desktops, and its icons.
  postInstall = ''
    install -Dm644 data/io.github.clayts.Craft.desktop -t $out/share/applications
    install -Dm644 data/icons/scalable/apps/io.github.clayts.Craft.svg \
      -t $out/share/icons/hicolor/scalable/apps
    install -Dm644 data/icons/symbolic/apps/io.github.clayts.Craft-symbolic.svg \
      -t $out/share/icons/hicolor/symbolic/apps
  '';
  # Building the tests takes long, so the package leaves them out; the flake's
  # checks build and run them, under `nix flake check`.
  doCheck = false;
  # Tests ask git what it ignores, as Craft does, which wants a home.
  nativeCheckInputs = [ git ];
  preCheck = ''
    export HOME=$(mktemp -d)
  '';

  meta = {
    inherit (manifest) description;
    homepage = manifest.repository;
    license = lib.licenses.gpl3Plus;
    mainProgram = manifest.name;
    platforms = lib.platforms.linux;
  };
}
