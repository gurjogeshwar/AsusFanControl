{
  lib,
  rustPlatform,
  makeWrapper,
  copyDesktopItems,
  makeDesktopItem,
  pkg-config,
  cmake,
  clang,
  wayland,
  vulkan-loader,
  vulkan-headers,
  libxkbcommon,
  fontconfig,
  freetype,
  expat,
  libx11,
  libxcursor,
  libxi,
  libxrandr,
  libxcb,
  makeFontsConf,
  inter,
}:
let
  runtimeLibs = [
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
  fontsConf = makeFontsConf {
    fontDirectories = [ inter ];
  };
in
rustPlatform.buildRustPackage {
  pname = "asus-fan-control";
  version = "0.1.0";

  src = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions [
      ../Cargo.toml
      ../Cargo.lock
      ../crates
    ];
  };

  cargoLock.lockFile = ../Cargo.lock;

  nativeBuildInputs = [
    pkg-config
    cmake
    clang
    rustPlatform.bindgenHook
    makeWrapper
    copyDesktopItems
  ];

  buildInputs = runtimeLibs ++ [ vulkan-headers ];

  desktopItems = [
    (makeDesktopItem {
      name = "asus-fan-control-gui";
      desktopName = "ASUS Fan Control";
      comment = "Monitor temperatures, switch thermal profiles, and control ASUS laptop fans";
      exec = "asus-fan-control-gui";
      categories = [
        "System"
        "Settings"
        "HardwareSettings"
      ];
      terminal = false;
    })
  ];

  postFixup = ''
    wrapProgram $out/bin/asus-fan-control-gui \
      --prefix LD_LIBRARY_PATH : "${lib.makeLibraryPath runtimeLibs}" \
      --set-default FONTCONFIG_FILE "${fontsConf}"
  '';

  meta = {
    description = "Linux Rust port of AsusFanControl (CLI and GPUI + gpui-kit GUI) using asus-wmi/hwmon";
    homepage = "https://github.com/Karmel0x/AsusFanControl";
    license = lib.licenses.mit;
    platforms = lib.platforms.linux;
    mainProgram = "asus-fan-control";
  };
}
