use std::path::PathBuf;

use crate::api;
use crate::sysfs::{AsusControl, AsusError, SetSpeedOutcome, ThermalProfile};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    GetFanSpeeds,
    SetFanSpeeds(u8),
    GetFanCount,
    GetFanSpeed(Vec<usize>),
    SetFanSpeed(Vec<(usize, u8)>),
    GetCpuTemp,
    GetProfile,
    SetProfile(ThermalProfile),
    Status,
    Json,
    Menubar,
    WatchMenubar(u64),
    Serve(Option<PathBuf>),
    Help,
    Version,
}

pub fn print_usage() {
    println!("Usage: asus-fan-control <args>");
    println!("\t--get-fan-speeds");
    println!("\t--set-fan-speeds=0-100 (percent value, 0 for turning off manual/override mode)");
    println!("\t--get-fan-count");
    println!("\t--get-fan-speed=fanId (comma separated, 0-based)");
    println!("\t--set-fan-speed=fanId:0-100 (comma separated, percent value, 0 for auto mode)");
    println!("\t--get-cpu-temp");
    println!("\t--get-profile");
    println!("\t--set-profile=quiet|balanced|performance (aliases: silent, turbo)");
    println!("\t--status");
    println!("\t--json (machine-readable full status JSON)");
    println!("\t--menubar (single-line JSON for Waybar/amane/custom bars)");
    println!("\t--watch-menubar[=SECS] (stream menu bar JSON lines, default 2s)");
    println!("\t--serve[=SOCKET_PATH] (newline-delimited JSON Unix socket API)");
    println!("\t-h, --help");
    println!("\t-V, --version");
}

pub fn parse_args<I, S>(args: I) -> Result<Vec<Command>, AsusError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut commands = Vec::new();

    for raw in args {
        let arg = raw.as_ref();
        if arg == "--get-fan-speeds" {
            commands.push(Command::GetFanSpeeds);
        } else if let Some(val) = arg.strip_prefix("--set-fan-speeds=") {
            commands.push(Command::SetFanSpeeds(parse_percent(val)?));
        } else if arg == "--get-fan-count" {
            commands.push(Command::GetFanCount);
        } else if let Some(val) = arg.strip_prefix("--get-fan-speed=") {
            commands.push(Command::GetFanSpeed(parse_fan_ids(val)?));
        } else if let Some(val) = arg.strip_prefix("--set-fan-speed=") {
            commands.push(Command::SetFanSpeed(parse_fan_settings(val)?));
        } else if arg == "--get-cpu-temp" {
            commands.push(Command::GetCpuTemp);
        } else if arg == "--get-profile" {
            commands.push(Command::GetProfile);
        } else if let Some(val) = arg.strip_prefix("--set-profile=") {
            commands.push(Command::SetProfile(ThermalProfile::parse(val)?));
        } else if arg == "--status" {
            commands.push(Command::Status);
        } else if arg == "--json" {
            commands.push(Command::Json);
        } else if arg == "--menubar" {
            commands.push(Command::Menubar);
        } else if arg == "--watch-menubar" {
            commands.push(Command::WatchMenubar(2));
        } else if let Some(val) = arg.strip_prefix("--watch-menubar=") {
            let secs: u64 = val
                .trim()
                .parse()
                .map_err(|_| AsusError::InvalidInput(format!("invalid interval '{val}'")))?;
            commands.push(Command::WatchMenubar(secs.max(1)));
        } else if arg == "--serve" {
            commands.push(Command::Serve(None));
        } else if let Some(val) = arg.strip_prefix("--serve=") {
            let trimmed = val.trim();
            if trimmed.is_empty() {
                return Err(AsusError::InvalidInput(
                    "socket path cannot be empty".to_string(),
                ));
            }
            commands.push(Command::Serve(Some(PathBuf::from(trimmed))));
        } else if arg == "-h" || arg == "--help" {
            commands.push(Command::Help);
        } else if arg == "-V" || arg == "--version" {
            commands.push(Command::Version);
        } else {
            return Err(AsusError::InvalidInput(format!(
                "unknown argument: '{arg}'"
            )));
        }
    }

    Ok(commands)
}

pub fn run_commands(control: &AsusControl, commands: &[Command]) -> Result<(), AsusError> {
    for cmd in commands {
        match cmd {
            Command::GetFanSpeeds => {
                let speeds = control.get_fan_speeds()?;
                let joined = speeds
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(" ");
                println!("Current fan speeds: {joined} RPM");
            }
            Command::SetFanSpeeds(percent) => {
                let outcomes = control.set_fan_speeds(*percent)?;
                if *percent == 0 {
                    println!("Test/manual mode turned off");
                } else {
                    println!("New fan speeds: {percent}%");
                }
                for outcome in outcomes {
                    print_outcome_detail(&outcome);
                }
            }
            Command::GetFanCount => {
                let count = control.get_fan_count()?;
                println!("Fan count: {count}");
            }
            Command::GetFanSpeed(fan_ids) => {
                for &fan_id in fan_ids {
                    let rpm = control.get_fan_speed(fan_id)?;
                    println!("Current fan speed for fan {fan_id}: {rpm} RPM");
                }
            }
            Command::SetFanSpeed(settings) => {
                for &(fan_id, percent) in settings {
                    let outcome = control.set_fan_speed(percent, fan_id)?;
                    if percent == 0 {
                        println!("Test/manual mode turned off for fan {fan_id}");
                    } else {
                        println!("New fan speed for fan {fan_id}: {percent}%");
                    }
                    print_outcome_detail(&outcome);
                }
            }
            Command::GetCpuTemp => {
                let temp = control.read_cpu_temp()?;
                let label = temp
                    .label
                    .as_deref()
                    .map(|l| format!(" {l}"))
                    .unwrap_or_default();
                println!(
                    "Current CPU temp: {:.1} °C ({}{label})",
                    temp.celsius, temp.source
                );
            }
            Command::GetProfile => {
                let profile = control.get_profile()?;
                println!("Active thermal profile: {profile}");
            }
            Command::SetProfile(profile) => {
                control.set_profile(profile)?;
                println!("Thermal profile set to: {profile}");
            }
            Command::Status => {
                let status = control.status()?;
                print_status(&status);
            }
            Command::Json => {
                let status = control.status()?;
                println!("{}", api::status_to_json(&status));
            }
            Command::Menubar => {
                let status = control.status()?;
                println!("{}", api::status_to_menubar_json(&status));
            }
            Command::WatchMenubar(secs) => {
                api::watch_menubar(control, *secs)?;
            }
            Command::Serve(path) => {
                let socket_path = path.clone().unwrap_or_else(api::default_socket_path);
                api::serve_socket(control, &socket_path)?;
            }
            Command::Help => print_usage(),
            Command::Version => println!("asus-fan-control {}", env!("CARGO_PKG_VERSION")),
        }
    }
    Ok(())
}

fn print_outcome_detail(outcome: &SetSpeedOutcome) {
    match outcome {
        SetSpeedOutcome::AutoMode { fan_id } => {
            println!("  fan {fan_id}: pwm_enable=2 (auto/BIOS)");
        }
        SetSpeedOutcome::FullSpeedOverride { fan_id } => {
            println!("  fan {fan_id}: pwm_enable=0 (full-speed override)");
        }
        SetSpeedOutcome::ManualDuty {
            fan_id,
            percent,
            duty,
        } => {
            println!("  fan {fan_id}: pwm={duty} ({percent}%)");
        }
        SetSpeedOutcome::EcDuty {
            fan_id,
            percent,
            duty,
        } => {
            println!("  fan {fan_id}: EC duty={duty}/255 ({percent}%)");
        }
    }
}

fn print_status(status: &crate::sysfs::SystemStatus) {
    let model = [
        status.dmi.vendor.as_deref(),
        status.dmi.product_name.as_deref(),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" ");
    if !model.is_empty() {
        println!("System: {model}");
    }
    if let Some(bios) = &status.dmi.bios_version {
        println!("BIOS:   {bios}");
    }
    println!("hwmon:  {}", status.asus_hwmon_path.display());
    match status.ec_version {
        Some(ver) => println!("Backend: {} (table v{ver:#04x})", status.backend.as_str()),
        None => println!("Backend: {}", status.backend.as_str()),
    }
    if let Some(ec_err) = &status.ec_error {
        println!("EC probe: {ec_err}");
    }
    println!(
        "Custom fan curves (asus_custom_fan_curve): {}",
        if status.has_custom_fan_curve {
            "available"
        } else {
            "not exposed by firmware/kernel"
        }
    );

    if let Some(profile) = &status.active_profile {
        let choices = if status.profile_choices.is_empty() {
            String::new()
        } else {
            format!(" (choices: {})", status.profile_choices.join(", "))
        };
        println!("Profile: {profile}{choices}");
    }

    if let Some(cpu) = &status.cpu_temp {
        let label = cpu
            .label
            .as_deref()
            .map(|l| format!(" {l}"))
            .unwrap_or_default();
        println!("CPU temp: {:.1} °C ({}{label})", cpu.celsius, cpu.source);
    }
    for gpu in &status.gpu_temps {
        let label = gpu
            .label
            .as_deref()
            .map(|l| format!(" {l}"))
            .unwrap_or_default();
        println!("GPU temp: {:.1} °C ({}{label})", gpu.celsius, gpu.source);
    }

    println!("Fans ({}):", status.fans.len());
    for fan in &status.fans {
        let label = fan.label.as_deref().unwrap_or("unnamed");
        let mode = fan
            .pwm_enable
            .as_ref()
            .map(|m| m.as_str())
            .unwrap_or("unavailable");
        let duty = match fan.pwm_duty {
            Some(val) => {
                let pct = (f32::from(val) / 255.0 * 100.0).round() as u8;
                format!("{val}/255 ({pct}%)")
            }
            None if fan.pwm_path.is_some() => "present (unreadable)".to_string(),
            None => "not exposed".to_string(),
        };
        println!(
            "  [{id}] {label} (fan{idx}): {rpm} RPM | mode: {mode} | duty: {duty}",
            id = fan.id,
            idx = fan.sysfs_index,
            rpm = fan.rpm,
        );
    }
}

fn parse_percent(raw: &str) -> Result<u8, AsusError> {
    let val: u8 = raw
        .trim()
        .parse()
        .map_err(|_| AsusError::InvalidInput(format!("invalid fan speed percent '{raw}'")))?;
    if val > 100 {
        return Err(AsusError::InvalidInput(format!(
            "fan speed percent must be in 0..=100, got {val}"
        )));
    }
    Ok(val)
}

fn parse_fan_ids(raw: &str) -> Result<Vec<usize>, AsusError> {
    let mut ids = Vec::new();
    for part in raw.split(',') {
        let trimmed = part.trim();
        let id: usize = trimmed
            .parse()
            .map_err(|_| AsusError::InvalidInput(format!("invalid fan id '{trimmed}'")))?;
        ids.push(id);
    }
    if ids.is_empty() {
        return Err(AsusError::InvalidInput("empty fan id list".to_string()));
    }
    Ok(ids)
}

fn parse_fan_settings(raw: &str) -> Result<Vec<(usize, u8)>, AsusError> {
    let mut settings = Vec::new();
    for entry in raw.split(',') {
        let (id_str, speed_str) = entry.split_once(':').ok_or_else(|| {
            AsusError::InvalidInput(format!(
                "invalid fan setting '{entry}' (expected fanId:0-100)"
            ))
        })?;
        let id: usize = id_str
            .trim()
            .parse()
            .map_err(|_| AsusError::InvalidInput(format!("invalid fan id '{id_str}'")))?;
        let speed = parse_percent(speed_str)?;
        settings.push((id, speed));
    }
    if settings.is_empty() {
        return Err(AsusError::InvalidInput(
            "empty fan settings list".to_string(),
        ));
    }
    Ok(settings)
}
