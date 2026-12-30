{
  pkgs,
  package,
}:
let
  rustSrc = pkgs.lib.fileset.toSource {
    root = ../.;
    fileset = pkgs.lib.fileset.unions [
      ../Cargo.toml
      ../Cargo.lock
      ../crates
    ];
  };
  nixSrc = pkgs.lib.fileset.toSource {
    root = ../.;
    fileset = pkgs.lib.fileset.unions [
      ../flake.nix
      ../nix
    ];
  };
in
{
  build = package;

  rustfmt =
    pkgs.runCommand "asus-fan-control-rustfmt"
      {
        nativeBuildInputs = [ pkgs.rustfmt ];
      }
      ''
        cd ${rustSrc}
        rustfmt --edition 2024 --check crates/*/src/*.rs
        touch $out
      '';

  clippy = pkgs.rustPlatform.buildRustPackage {
    pname = "asus-fan-control-clippy";
    version = package.version;
    src = rustSrc;
    cargoLock.lockFile = ../Cargo.lock;
    nativeBuildInputs = [
      pkgs.clippy
      pkgs.pkg-config
      pkgs.cmake
      pkgs.clang
      pkgs.rustPlatform.bindgenHook
    ];
    buildInputs = package.buildInputs;
    buildPhase = ''
      runHook preBuild
      cargo clippy --workspace --offline --all-targets -- -D warnings
      runHook postBuild
    '';
    doCheck = false;
    installPhase = ''
      mkdir -p $out
    '';
  };

  nixfmt =
    pkgs.runCommand "asus-fan-control-nixfmt"
      {
        nativeBuildInputs = [ pkgs.nixfmt ];
      }
      ''
        find ${nixSrc} -name '*.nix' -exec nixfmt --check {} +
        touch $out
      '';
}
