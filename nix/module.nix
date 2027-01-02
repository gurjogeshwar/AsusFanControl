{
  self,
}:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.programs.asus-fan-control;
  defaultPackage = self.packages.${pkgs.stdenv.hostPlatform.system}.asus-fan-control;
  chmodSysfs = pkgs.writeShellScript "asus-fan-control-udev-chmod" ''
    group="$1"
    shift
    for f in "$@"; do
      if [ -e "$f" ]; then
        ${pkgs.coreutils}/bin/chgrp "$group" "$f" || true
        ${pkgs.coreutils}/bin/chmod g+w "$f" || true
      fi
    done
  '';
in
{
  options.programs.asus-fan-control = {
    enable = lib.mkEnableOption "asus-fan-control CLI for ASUS laptops";

    package = lib.mkOption {
      type = lib.types.package;
      default = defaultPackage;
      description = "The asus-fan-control package to install.";
    };

    allowGroupAccess = lib.mkOption {
      type = lib.types.bool;
      default = false;
      description = ''
        Install udev rules granting write access to asus-nb-wmi pwm*_enable
        and thermal profile sysfs nodes to members of `programs.asus-fan-control.group`.
      '';
    };

    group = lib.mkOption {
      type = lib.types.str;
      default = "wheel";
      description = "Group allowed to write ASUS fan/profile sysfs nodes when allowGroupAccess is enabled.";
    };

    daemon.enable = lib.mkOption {
      type = lib.types.bool;
      default = false;
      description = ''
        Run asus-fan-controld as root listening on /run/asus-fan-control/asus-fan-control.sock
        (group-owned by `programs.asus-fan-control.group`) so unprivileged CLI/GUI clients can
        use the direct ASUS EC (0x25C/0x25D) backend without passwordless sudo or kmem access.
      '';
    };

    bootProfile = lib.mkOption {
      type = lib.types.nullOr (
        lib.types.enum [
          "quiet"
          "balanced"
          "performance"
        ]
      );
      default = null;
      description = "Optional thermal profile to apply at boot via systemd.";
    };
  };

  config = lib.mkIf cfg.enable {
    environment.systemPackages = [ cfg.package ];

    services.udev.extraRules = lib.mkIf cfg.allowGroupAccess ''
      # Allow ${cfg.group} members to control ASUS fan mode and duty via hwmon
      SUBSYSTEM=="hwmon", ATTR{name}=="asus", RUN+="${chmodSysfs} ${cfg.group} /sys%p/pwm1_enable /sys%p/pwm2_enable /sys%p/pwm1 /sys%p/pwm2"
      # Allow ${cfg.group} members to switch ASUS thermal policy
      SUBSYSTEM=="platform", KERNEL=="asus-nb-wmi", RUN+="${chmodSysfs} ${cfg.group} /sys%p/throttle_thermal_policy"
      SUBSYSTEM=="platform-profile", RUN+="${chmodSysfs} ${cfg.group} /sys%p/profile"
    '';

    systemd.services.asus-fan-controld = lib.mkIf cfg.daemon.enable {
      description = "ASUS Fan Control privileged EC/sysfs daemon";
      wantedBy = [ "multi-user.target" ];
      after = [ "systemd-udev-settle.service" ];
      path = lib.optional config.services.asusd.enable config.services.asusd.package;
      serviceConfig = {
        Type = "simple";
        ExecStart = "${lib.getExe cfg.package} --serve=/run/asus-fan-control/asus-fan-control.sock";
        RuntimeDirectory = "asus-fan-control";
        RuntimeDirectoryMode = "0750";
        User = "root";
        Group = cfg.group;
        UMask = "0007";
        Restart = "on-failure";
        RestartSec = 2;
        NoNewPrivileges = true;
        PrivateTmp = true;
        ProtectHome = true;
      };
    };

    systemd.services.asus-fan-control-profile = lib.mkIf (cfg.bootProfile != null) {
      description = "Apply ASUS thermal profile on boot";
      wantedBy = [ "multi-user.target" ];
      after = [ "systemd-udev-settle.service" ];
      serviceConfig = {
        Type = "oneshot";
        ExecStart = "${lib.getExe cfg.package} --set-profile=${cfg.bootProfile}";
      };
    };
  };
}
