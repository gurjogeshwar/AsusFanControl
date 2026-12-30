{
  coffee,
  nixpkgs,
  system,
}:
let
  pkgs = nixpkgs.legacyPackages.${system};
  runtimeLibs = with pkgs; [
    wayland
    vulkan-loader
    libxkbcommon
    fontconfig
    freetype
    expat
    libx11
    libxcursor
    libxi
    libxrandr
    libxcb
  ];
in
coffee.lib.${system}.toolchain {
  rust = {
    forge = true;
  };
  packages =
    pkgs:
    with pkgs;
    [
      pkg-config
      cmake
      clang
      nixfmt
    ]
    ++ lib.optionals stdenv.hostPlatform.isLinux (
      [
        rustPlatform.bindgenHook
        lm_sensors
        acpica-tools
        vulkan-headers
      ]
      ++ runtimeLibs
    );
  shellHook = pkgs.lib.optionalString pkgs.stdenv.hostPlatform.isLinux ''
    export LD_LIBRARY_PATH="''${LD_LIBRARY_PATH:+$LD_LIBRARY_PATH:}${pkgs.lib.makeLibraryPath runtimeLibs}"
  '';
}
