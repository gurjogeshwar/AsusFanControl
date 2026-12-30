{
  description = "ASUS Fan Control ported to Linux in Rust (CLI + GPUI/gpui-kit GUI), using coffee (with forge) for the dev toolchain";

  inputs = {
    nixpkgs.url = "github:nixos/nixpkgs/nixos-unstable";
    coffee = {
      url = "github:kiyors/coffee";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    {
      self,
      nixpkgs,
      coffee,
    }:
    let
      forLinuxSystems = nixpkgs.lib.genAttrs [
        "x86_64-linux"
        "aarch64-linux"
      ];
      mkPackage = system: nixpkgs.legacyPackages.${system}.callPackage ./nix/package.nix { };
      mkApp =
        system: binName: desc:
        let
          pkg = self.packages.${system}.asus-fan-control;
        in
        {
          type = "app";
          program = "${pkg}/bin/${binName}";
          meta.description = desc;
        };
    in
    {
      devShells = coffee.lib.forAllSystems (system: {
        default = import ./nix/devshell.nix {
          inherit coffee nixpkgs system;
        };
      });

      formatter = coffee.lib.forAllSystems (system: nixpkgs.legacyPackages.${system}.nixfmt);

      packages = forLinuxSystems (
        system:
        let
          asus-fan-control = mkPackage system;
        in
        {
          inherit asus-fan-control;
          default = asus-fan-control;
        }
      );

      apps = forLinuxSystems (system: {
        default = mkApp system "asus-fan-control" "ASUS Fan Control CLI";
        asus-fan-control = mkApp system "asus-fan-control" "ASUS Fan Control CLI";
        gui = mkApp system "asus-fan-control-gui" "ASUS Fan Control GUI (GPUI + gpui-kit)";
        asus-fan-control-gui = mkApp system "asus-fan-control-gui" "ASUS Fan Control GUI (GPUI + gpui-kit)";
      });

      checks = forLinuxSystems (
        system:
        import ./nix/checks.nix {
          pkgs = nixpkgs.legacyPackages.${system};
          package = self.packages.${system}.asus-fan-control;
        }
      );

      overlays = {
        default = import ./nix/overlay.nix;
        asus-fan-control = self.overlays.default;
      };

      nixosModules = {
        default = import ./nix/module.nix { inherit self; };
        asus-fan-control = self.nixosModules.default;
      };
    };
}
