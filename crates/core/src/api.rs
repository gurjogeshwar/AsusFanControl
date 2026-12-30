use std::env;
use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use crate::sysfs::{AsusControl, AsusError, FanBackend, PwmMode, SystemStatus, ThermalProfile};

pub fn default_socket_path() -> PathBuf {
    if let Some(runtime_dir) = env::var_os("XDG_RUNTIME_DIR") {
        return PathBuf::from(runtime_dir).join("asus-fan-control.sock");
    }
    PathBuf::from("/tmp/asus-fan-control.sock")
}

pub fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn json_opt_str(val: Option<&str>) -> String {
    match val {
        Some(s) => json_escape(s),
        None => "null".to_string(),
    }
}

fn backend_slug(backend: FanBackend) -> &'static str {
    match backend {
        FanBackend::HwmonPwm => "hwmon-pwm",
        FanBackend::AsusEc => "asus-ec",
        FanBackend::HwmonModeOnly => "hwmon-mode-only",
        FanBackend::None => "read-only",
    }
}

fn mode_slug(mode: Option<&PwmMode>) -> &'static str {
    match mode {
        Some(PwmMode::Auto) => "auto",
        Some(PwmMode::Manual) => "manual",
        Some(PwmMode::FullSpeed) => "full-speed",
        Some(PwmMode::Other(_)) => "other",
        None => "unavailable",
    }
}

fn duty_percent(duty: Option<u8>) -> Option<u8> {
    duty.map(|d| (f32::from(d) / 255.0 * 100.0).round() as u8)
}

pub fn status_to_json(status: &SystemStatus) -> String {
    let model = [
        status.dmi.vendor.as_deref(),
        status.dmi.product_name.as_deref(),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" ");
    let system_opt = (!model.is_empty()).then_some(model.as_str());

    let ec_version = status
        .ec_version
        .map(|v| v.to_string())
        .unwrap_or_else(|| "null".to_string());

    let profile = status
        .active_profile
        .as_ref()
        .map(ThermalProfile::as_platform_profile);

    let choices = status
        .profile_choices
        .iter()
        .map(|c| json_escape(c))
        .collect::<Vec<_>>()
        .join(",");

    let cpu_temp = match &status.cpu_temp {
        Some(t) => format!(
            "{{\"source\":{},\"label\":{},\"celsius\":{:.1}}}",
            json_escape(&t.source),
            json_opt_str(t.label.as_deref()),
            t.celsius
        ),
        None => "null".to_string(),
    };

    let gpu_temps = status
        .gpu_temps
        .iter()
        .map(|t| {
            format!(
                "{{\"source\":{},\"label\":{},\"celsius\":{:.1}}}",
                json_escape(&t.source),
                json_opt_str(t.label.as_deref()),
                t.celsius
            )
        })
        .collect::<Vec<_>>()
        .join(",");

    let fans = status
        .fans
        .iter()
        .map(|f| {
            let duty = f
                .pwm_duty
                .map(|d| d.to_string())
                .unwrap_or_else(|| "null".to_string());
            let percent = duty_percent(f.pwm_duty)
                .map(|p| p.to_string())
                .unwrap_or_else(|| "null".to_string());
            format!(
                "{{\"id\":{},\"sysfs_index\":{},\"label\":{},\"rpm\":{},\"mode\":{},\"duty\":{},\"percent\":{}}}",
                f.id,
                f.sysfs_index,
                json_opt_str(f.label.as_deref()),
                f.rpm,
                json_escape(mode_slug(f.pwm_enable.as_ref())),
                duty,
                percent
            )
        })
        .collect::<Vec<_>>()
        .join(",");

    format!(
        "{{\"ok\":true,\"system\":{},\"bios\":{},\"hwmon\":{},\"backend\":{},\"backend_label\":{},\"ec_version\":{},\"custom_fan_curve\":{},\"profile\":{},\"profile_choices\":[{}],\"cpu_temp\":{},\"gpu_temps\":[{}],\"fans\":[{}]}}",
        json_opt_str(system_opt),
        json_opt_str(status.dmi.bios_version.as_deref()),
        json_escape(&status.asus_hwmon_path.to_string_lossy()),
        json_escape(backend_slug(status.backend)),
        json_escape(status.backend.as_str()),
        ec_version,
        status.has_custom_fan_curve,
        json_opt_str(profile),
        choices,
        cpu_temp,
        gpu_temps,
        fans
    )
}

/// Formats a single-line JSON payload compatible with Waybar, amane, and custom menu bars.
pub fn status_to_menubar_json(status: &SystemStatus) -> String {
    let max_rpm = status.fans.iter().map(|f| f.rpm).max().unwrap_or(0);
    let max_pct = status
        .fans
        .iter()
        .filter_map(|f| duty_percent(f.pwm_duty))
        .max()
        .unwrap_or(0);
    let cpu_c = status.cpu_temp.as_ref().map(|t| t.celsius);
    let profile = status
        .active_profile
        .as_ref()
        .map(ThermalProfile::as_platform_profile)
        .unwrap_or("unknown");

    let mode = if status
        .fans
        .iter()
        .any(|f| matches!(f.pwm_enable, Some(PwmMode::Manual)))
    {
        "manual"
    } else {
        "auto"
    };

    let text = match cpu_c {
        Some(c) => format!("{max_rpm} RPM • {c:.0}°C"),
        None => format!("{max_rpm} RPM"),
    };

    let mut tooltip_lines = vec!["ASUS Fan Control".to_string()];
    if let Some(c) = cpu_c {
        tooltip_lines.push(format!("CPU: {c:.1} °C"));
    }
    for gpu in &status.gpu_temps {
        tooltip_lines.push(format!("GPU ({}): {:.1} °C", gpu.source, gpu.celsius));
    }
    tooltip_lines.push(format!("Profile: {profile}"));
    tooltip_lines.push(format!("Backend: {}", status.backend.as_str()));
    for f in &status.fans {
        let label = f.label.as_deref().unwrap_or("fan");
        let fmode = mode_slug(f.pwm_enable.as_ref());
        match duty_percent(f.pwm_duty) {
            Some(pct) => tooltip_lines.push(format!(
                "[{}] {label}: {} RPM ({pct}%, {fmode})",
                f.id, f.rpm
            )),
            None => tooltip_lines.push(format!("[{}] {label}: {} RPM ({fmode})", f.id, f.rpm)),
        }
    }
    let tooltip = tooltip_lines.join("\n");

    let cpu_json = cpu_c
        .map(|c| format!("{c:.1}"))
        .unwrap_or_else(|| "null".to_string());

    format!(
        "{{\"text\":{},\"alt\":{},\"tooltip\":{},\"class\":[{},{}],\"percentage\":{},\"profile\":{},\"mode\":{},\"cpu_temp\":{},\"rpm\":{}}}",
        json_escape(&text),
        json_escape(profile),
        json_escape(&tooltip),
        json_escape(profile),
        json_escape(mode),
        max_pct,
        json_escape(profile),
        json_escape(mode),
        cpu_json,
        max_rpm
    )
}

pub fn error_to_json(err: &str) -> String {
    format!("{{\"ok\":false,\"error\":{}}}", json_escape(err))
}

pub fn watch_menubar(control: &AsusControl, interval_secs: u64) -> Result<(), AsusError> {
    let interval = Duration::from_secs(interval_secs.max(1));
    let mut stdout = io::stdout().lock();
    loop {
        let status = control.status()?;
        let line = status_to_menubar_json(&status);
        if writeln!(stdout, "{line}").is_err() || stdout.flush().is_err() {
            // Consumer closed the pipe (e.g. menu bar restarted).
            return Ok(());
        }
        thread::sleep(interval);
    }
}

/// Handles one newline-delimited JSON request and returns a single-line JSON response.
pub fn handle_request_line(control: &AsusControl, line: &str) -> String {
    let Some(cmd) = extract_json_string(line, "cmd") else {
        return error_to_json("missing string field 'cmd'");
    };

    match cmd.as_str() {
        "ping" => {
            format!(
                "{{\"ok\":true,\"version\":{}}}",
                json_escape(env!("CARGO_PKG_VERSION"))
            )
        }
        "status" => match control.status() {
            Ok(st) => status_to_json(&st),
            Err(err) => error_to_json(&err.to_string()),
        },
        "menubar" => match control.status() {
            Ok(st) => status_to_menubar_json(&st),
            Err(err) => error_to_json(&err.to_string()),
        },
        "set_profile" => {
            let Some(profile_str) = extract_json_string(line, "profile") else {
                return error_to_json("missing string field 'profile'");
            };
            let profile = match ThermalProfile::parse(&profile_str) {
                Ok(p) => p,
                Err(err) => return error_to_json(&err.to_string()),
            };
            match control
                .set_profile(&profile)
                .and_then(|()| control.status())
            {
                Ok(st) => status_to_json(&st),
                Err(err) => error_to_json(&err.to_string()),
            }
        }
        "set_fan_speeds" => {
            let Some(percent) = extract_json_u64(line, "percent") else {
                return error_to_json("missing integer field 'percent'");
            };
            if percent > 100 {
                return error_to_json("percent must be in 0..=100");
            }
            match control
                .set_fan_speeds(percent as u8)
                .and_then(|_| control.status())
            {
                Ok(st) => status_to_json(&st),
                Err(err) => error_to_json(&err.to_string()),
            }
        }
        "set_fan_speed" => {
            let Some(fan_id) = extract_json_u64(line, "fan_id") else {
                return error_to_json("missing integer field 'fan_id'");
            };
            let Some(percent) = extract_json_u64(line, "percent") else {
                return error_to_json("missing integer field 'percent'");
            };
            if percent > 100 {
                return error_to_json("percent must be in 0..=100");
            }
            match control
                .set_fan_speed(percent as u8, fan_id as usize)
                .and_then(|_| control.status())
            {
                Ok(st) => status_to_json(&st),
                Err(err) => error_to_json(&err.to_string()),
            }
        }
        other => error_to_json(&format!("unknown cmd '{other}'")),
    }
}

pub fn serve_socket(control: &AsusControl, socket_path: &Path) -> Result<(), AsusError> {
    if let Some(parent) = socket_path.parent() {
        fs::create_dir_all(parent).map_err(|source| AsusError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    if socket_path.exists() {
        let _ = fs::remove_file(socket_path);
    }

    let listener = UnixListener::bind(socket_path).map_err(|source| AsusError::Io {
        path: socket_path.to_path_buf(),
        source,
    })?;
    println!("Listening on {}", socket_path.display());

    for incoming in listener.incoming() {
        let stream = match incoming {
            Ok(s) => s,
            Err(err) => {
                eprintln!("socket accept error: {err}");
                continue;
            }
        };
        let _ = handle_client(control, stream);
    }

    let _ = fs::remove_file(socket_path);
    Ok(())
}

fn handle_client(control: &AsusControl, mut stream: UnixStream) -> io::Result<()> {
    let reader = BufReader::new(stream.try_clone()?);
    for line in reader.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let response = handle_request_line(control, &line);
        writeln!(stream, "{response}")?;
        stream.flush()?;
    }
    Ok(())
}

/// Lightweight extractor for flat JSON object string fields (avoids pulling serde).
fn extract_json_string(json: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let start = json.find(&needle)? + needle.len();
    let rest = json[start..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let rest = rest.strip_prefix('"')?;

    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => return Some(out),
            '\\' => match chars.next()? {
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                other => out.push(other),
            },
            other => out.push(other),
        }
    }
    None
}

/// Lightweight extractor for flat JSON object non-negative integer fields.
fn extract_json_u64(json: &str, key: &str) -> Option<u64> {
    let needle = format!("\"{key}\"");
    let start = json.find(&needle)? + needle.len();
    let rest = json[start..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    digits.parse::<u64>().ok()
}
