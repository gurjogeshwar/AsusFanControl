# AsusFanControl (Linux / Rust)

Linux Rust port of [Karmel0x/AsusFanControl](https://github.com/Karmel0x/AsusFanControl) with a CLI, a menu bar JSON / Unix socket API, a **GPUI + `gpui-kit`** desktop GUI, and Nix flake packaging using [`coffee`](https://github.com/kiyors/coffee) (with `forge`).

## Backends

Fan control automatically selects the best available backend on your ASUS laptop:

1. **`hwmon PWM`** — standard Linux `asus-wmi` `pwm*` duty files when exposed by firmware.
2. **`ASUS EC (0x25C/0x25D)`** — direct private EC I/O via `/dev/port` (the same Table 2 protocol used by Windows `AsusWinIO64.dll`), enabling true **0–100% per-fan PWM control** and live duty % readouts on models like the **ASUS TUF Gaming A15 FA506QM** where `asus-nb-wmi` `DEVS(0x00110013/14)` is a firmware no-op.
3. **`hwmon mode-only`** — fallback when only `pwm*_enable` exists.

Thermal profile switching (`quiet` / `balanced` / `performance`) prefers `asusctl profile set` (unprivileged over D-Bus via `asusd`) and falls back to `platform-profile` / `throttle_thermal_policy` sysfs writes.

Unprivileged GUI/CLI clients automatically connect to `asus-fan-controld` when enabled via `programs.asus-fan-control.daemon.enable = true` (group-owned Unix socket at `/run/asus-fan-control/asus-fan-control.sock`), avoiding passwordless `sudo` or `kmem` access. Wcomithout the daemon, direct writes to `/dev/port` or root-owned sysfs files fall back to `sudo -n` / `pkexec`.

## Workspace layout

- `crates/core` (`asus-fan-control-core`): `sysfs`, `ec`, `api`, and `cli` modules
- `crates/cli` (`asus-fan-control`): CLI binary + JSON/menu-bar/socket API
- `crates/gui` (`asus-fan-control-gui`): GPUI + `gpui-kit` desktop GUI
- `nix/`: `package.nix`, `devshell.nix`, `checks.nix`, `overlay.nix`, `module.nix`
- `flake.nix`: root Nix flake wiring everything together

## Usage

### CLI

```bash
asus-fan-control --status
asus-fan-control --get-fan-count
asus-fan-control --get-fan-speeds
asus-fan-control --get-fan-speed=0,1
asus-fan-control --set-fan-speeds=80        # 0 restores auto BIOS mode
asus-fan-control --set-fan-speed=0:80,1:60
asus-fan-control --get-cpu-temp
asus-fan-control --get-profile
asus-fan-control --set-profile=quiet|balanced|performance  # aliases: silent, turbo
```

### Menu Bar / JSON API

```bash
# Full structured JSON status
asus-fan-control --json

# Single-line menu bar payload (Waybar / amane / custom bars)
asus-fan-control --menubar

# Streaming menu bar JSON lines (default interval: 2s)
asus-fan-control --watch-menubar=2
```

### Local Unix Socket API

Start the newline-delimited JSON server (default socket: `$XDG_RUNTIME_DIR/asus-fan-control.sock`):

```bash
asus-fan-control --serve
# or custom path:
asus-fan-control --serve=/tmp/asus-fan-control.sock
```

Example requests (one JSON object per line):

```json
{"cmd":"ping"}
{"cmd":"status"}
{"cmd":"menubar"}
{"cmd":"set_profile","profile":"balanced"}
{"cmd":"set_fan_speeds","percent":80}
{"cmd":"set_fan_speed","fan_id":0,"percent":0}
```

### GUI

```bash
asus-fan-control-gui
```

## Nix

```bash
# Enter dev shell (coffee Rust toolchain with forge + GPUI Linux deps)
nix develop

# Run checks (build, unit tests, clippy, rustfmt, nixfmt)
nix flake check

# Run CLI or GUI directly
nix run . -- --status
nix run .#gui

# Install into your Nix profile
nix profile add .
```

### NixOS module

```nix
inputs.asus-fan-control.url = "github:gurjogeshwar/AsusFanControl";

# In your NixOS host config:
imports = [ inputs.asus-fan-control.nixosModules.default ];
programs.asus-fan-control = {
  enable = true;
  allowGroupAccess = true; # optional udev rules for wheel group
  daemon.enable = true; # recommended: privileged EC/sysfs daemon on Unix socket
  bootProfile = "balanced"; # optional: quiet | balanced | performance
};
```

## License

MIT — see [LICENSE](LICENSE).
