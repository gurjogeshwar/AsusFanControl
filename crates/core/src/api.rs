use std::env;
use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use crate::sysfs::{
    AsusControl, AsusError, DmiInfo, FanBackend, FanInfo, PwmMode, SystemStatus, TempReading,
    ThermalProfile,
};

pub const DAEMON_SOCKET_PATH: &str = "/run/asus-fan-control/asus-fan-control.sock";
pub const SOCKET_ENV_VAR: &str = "ASUS_FAN_CONTROL_SOCKET";
const CLIENT_TIMEOUT: Duration = Duration::from_secs(5);

pub fn daemon_socket_path() -> PathBuf {
    if let Some(path) = env::var_os(SOCKET_ENV_VAR)
        && !path.is_empty()
    {
        return PathBuf::from(path);
    }
    PathBuf::from(DAEMON_SOCKET_PATH)
}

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

    let ec_error = json_opt_str(status.ec_error.as_deref());

    format!(
        "{{\"ok\":true,\"system\":{},\"bios\":{},\"hwmon\":{},\"backend\":{},\"backend_label\":{},\"ec_version\":{},\"ec_error\":{},\"custom_fan_curve\":{},\"profile\":{},\"profile_choices\":[{}],\"cpu_temp\":{},\"gpu_temps\":[{}],\"fans\":[{}]}}",
        json_opt_str(system_opt),
        json_opt_str(status.dmi.bios_version.as_deref()),
        json_escape(&status.asus_hwmon_path.to_string_lossy()),
        json_escape(backend_slug(status.backend)),
        json_escape(status.backend.as_str()),
        ec_version,
        ec_error,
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
    if let Some(parent) = socket_path.parent()
        && !parent.as_os_str().is_empty()
    {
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

    thread::scope(|scope| {
        for incoming in listener.incoming() {
            let stream = match incoming {
                Ok(s) => s,
                Err(err) => {
                    eprintln!("socket accept error: {err}");
                    continue;
                }
            };
            scope.spawn(move || {
                let _ = handle_client(control, stream);
            });
        }
    });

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

pub fn send_request(socket_path: &Path, request: &str) -> Result<String, AsusError> {
    let mut stream = UnixStream::connect(socket_path).map_err(|source| AsusError::Io {
        path: socket_path.to_path_buf(),
        source,
    })?;
    let _ = stream.set_read_timeout(Some(CLIENT_TIMEOUT));
    let _ = stream.set_write_timeout(Some(CLIENT_TIMEOUT));
    writeln!(stream, "{request}").map_err(|source| AsusError::Io {
        path: socket_path.to_path_buf(),
        source,
    })?;
    stream.flush().map_err(|source| AsusError::Io {
        path: socket_path.to_path_buf(),
        source,
    })?;

    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    let read = reader
        .read_line(&mut line)
        .map_err(|source| AsusError::Io {
            path: socket_path.to_path_buf(),
            source,
        })?;
    if read == 0 {
        return Err(AsusError::InvalidData(format!(
            "daemon at '{}' closed connection without replying",
            socket_path.display()
        )));
    }
    Ok(line)
}

pub fn ping_daemon(socket_path: &Path) -> bool {
    send_request(socket_path, r#"{"cmd":"ping"}"#)
        .ok()
        .and_then(|line| parse_json(&line))
        .and_then(|val| val.get_bool("ok"))
        .unwrap_or(false)
}

pub fn parse_status_response(raw: &str) -> Result<SystemStatus, AsusError> {
    let json = parse_json(raw)
        .ok_or_else(|| AsusError::InvalidData("invalid JSON response from daemon".to_string()))?;

    if !json.get_bool("ok").unwrap_or(false) {
        let msg = json
            .get_str("error")
            .unwrap_or("daemon request failed")
            .to_string();
        return Err(AsusError::UnsupportedControl(msg));
    }

    let system = json.get_str("system");
    let (vendor, product_name) = match system {
        Some(s) if !s.is_empty() => (None, Some(s.to_string())),
        _ => (None, None),
    };
    let bios_version = json.get_str("bios").map(ToOwned::to_owned);
    let asus_hwmon_path = PathBuf::from(json.get_str("hwmon").unwrap_or("/sys/class/hwmon"));

    let backend = match json.get_str("backend") {
        Some("hwmon-pwm") => FanBackend::HwmonPwm,
        Some("asus-ec") => FanBackend::AsusEc,
        Some("hwmon-mode-only") => FanBackend::HwmonModeOnly,
        _ => FanBackend::None,
    };
    let ec_version = json
        .get_u64("ec_version")
        .and_then(|v| u8::try_from(v).ok());
    let ec_error = json.get_str("ec_error").map(ToOwned::to_owned);
    let has_custom_fan_curve = json.get_bool("custom_fan_curve").unwrap_or(false);

    let active_profile = json
        .get_str("profile")
        .and_then(|s| ThermalProfile::parse(s).ok());
    let profile_choices = json
        .get_array("profile_choices")
        .map(|items| {
            items
                .iter()
                .filter_map(Json::as_str)
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default();

    let cpu_temp = json.get("cpu_temp").and_then(parse_temp_reading);
    let gpu_temps = json
        .get_array("gpu_temps")
        .map(|items| items.iter().filter_map(parse_temp_reading).collect())
        .unwrap_or_default();

    let fans = json
        .get_array("fans")
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let id = usize::try_from(item.get_u64("id")?).ok()?;
                    let sysfs_index = usize::try_from(item.get_u64("sysfs_index")?).ok()?;
                    let rpm = u32::try_from(item.get_u64("rpm")?).ok()?;
                    let label = item.get_str("label").map(ToOwned::to_owned);
                    let pwm_enable = item.get_str("mode").and_then(|m| match m {
                        "auto" => Some(PwmMode::Auto),
                        "manual" => Some(PwmMode::Manual),
                        "full-speed" => Some(PwmMode::FullSpeed),
                        "other" => Some(PwmMode::Other(0)),
                        _ => None,
                    });
                    let pwm_duty = item.get_u64("duty").and_then(|d| u8::try_from(d).ok());
                    Some(FanInfo {
                        id,
                        sysfs_index,
                        label,
                        rpm,
                        pwm_path: None,
                        pwm_enable_path: None,
                        pwm_enable,
                        pwm_duty,
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    Ok(SystemStatus {
        dmi: DmiInfo {
            vendor,
            product_name,
            bios_version,
        },
        asus_hwmon_path,
        backend,
        ec_version,
        ec_error,
        has_custom_fan_curve,
        fans,
        cpu_temp,
        gpu_temps,
        active_profile,
        profile_choices,
    })
}

fn parse_temp_reading(val: &Json) -> Option<TempReading> {
    let source = val.get_str("source")?.to_string();
    let label = val.get_str("label").map(ToOwned::to_owned);
    let celsius = val.get_f64("celsius")? as f32;
    Some(TempReading {
        source,
        label,
        celsius,
    })
}

/// Lightweight extractor for flat JSON object string fields (avoids pulling serde).
fn extract_json_string(json: &str, key: &str) -> Option<String> {
    parse_json(json)?.get_str(key).map(ToOwned::to_owned)
}

/// Lightweight extractor for flat JSON object non-negative integer fields.
fn extract_json_u64(json: &str, key: &str) -> Option<u64> {
    parse_json(json)?.get_u64(key)
}

#[derive(Debug, Clone)]
enum Json {
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Array(Vec<Json>),
    Object(Vec<(String, Json)>),
}

impl Json {
    fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Self::Object(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s.as_str()),
            _ => None,
        }
    }

    fn get_str(&self, key: &str) -> Option<&str> {
        self.get(key)?.as_str()
    }

    fn get_bool(&self, key: &str) -> Option<bool> {
        match self.get(key)? {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    fn get_f64(&self, key: &str) -> Option<f64> {
        match self.get(key)? {
            Self::Number(n) => Some(*n),
            _ => None,
        }
    }

    fn get_u64(&self, key: &str) -> Option<u64> {
        let n = self.get_f64(key)?;
        if n >= 0.0 && n.is_finite() && n.fract() == 0.0 && n <= u64::MAX as f64 {
            Some(n as u64)
        } else {
            None
        }
    }

    fn get_array(&self, key: &str) -> Option<&[Json]> {
        match self.get(key)? {
            Self::Array(items) => Some(items.as_slice()),
            _ => None,
        }
    }
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            bytes: input.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn next_byte(&mut self) -> Option<u8> {
        let b = self.peek()?;
        self.pos += 1;
        Some(b)
    }

    fn expect(&mut self, expected: u8) -> Option<()> {
        if self.next_byte()? == expected {
            Some(())
        } else {
            None
        }
    }

    fn consume_literal(&mut self, lit: &[u8]) -> Option<()> {
        if self.bytes.get(self.pos..self.pos + lit.len())? == lit {
            self.pos += lit.len();
            Some(())
        } else {
            None
        }
    }

    fn parse_value(&mut self) -> Option<Json> {
        self.skip_ws();
        match self.peek()? {
            b'n' => {
                self.consume_literal(b"null")?;
                Some(Json::Null)
            }
            b't' => {
                self.consume_literal(b"true")?;
                Some(Json::Bool(true))
            }
            b'f' => {
                self.consume_literal(b"false")?;
                Some(Json::Bool(false))
            }
            b'"' => Some(Json::String(self.parse_string()?)),
            b'[' => Some(Json::Array(self.parse_array()?)),
            b'{' => Some(Json::Object(self.parse_object()?)),
            b'-' | b'0'..=b'9' => Some(Json::Number(self.parse_number()?)),
            _ => None,
        }
    }

    fn parse_string(&mut self) -> Option<String> {
        self.expect(b'"')?;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.next_byte()?;
            match b {
                b'"' => return Some(out),
                b'\\' => {
                    let esc = self.next_byte()?;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\x08'),
                        b'f' => out.push('\x0c'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let hex = std::str::from_utf8(self.bytes.get(self.pos..self.pos + 4)?)
                                .ok()?;
                            let code = u16::from_str_radix(hex, 16).ok()?;
                            self.pos += 4;
                            if (0xD800..=0xDBFF).contains(&code) {
                                self.expect(b'\\')?;
                                self.expect(b'u')?;
                                let lo_hex =
                                    std::str::from_utf8(self.bytes.get(self.pos..self.pos + 4)?)
                                        .ok()?;
                                let lo = u16::from_str_radix(lo_hex, 16).ok()?;
                                self.pos += 4;
                                if !(0xDC00..=0xDFFF).contains(&lo) {
                                    return None;
                                }
                                let combined = 0x10000
                                    + (((u32::from(code) - 0xD800) << 10)
                                        | (u32::from(lo) - 0xDC00));
                                out.push(char::from_u32(combined)?);
                            } else {
                                out.push(char::from_u32(u32::from(code))?);
                            }
                        }
                        _ => return None,
                    }
                }
                c if c < 0x80 => out.push(c as char),
                _ => {
                    // Decode UTF-8 sequence starting at self.pos - 1.
                    let start = self.pos - 1;
                    let width = if (b & 0xE0) == 0xC0 {
                        2
                    } else if (b & 0xF0) == 0xE0 {
                        3
                    } else if (b & 0xF8) == 0xF0 {
                        4
                    } else {
                        return None;
                    };
                    let end = start + width;
                    let s = std::str::from_utf8(self.bytes.get(start..end)?).ok()?;
                    out.push_str(s);
                    self.pos = end;
                }
            }
        }
        None
    }

    fn parse_number(&mut self) -> Option<f64> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        while let Some(b) = self.peek() {
            if b.is_ascii_digit() || matches!(b, b'.' | b'e' | b'E' | b'+' | b'-') {
                self.pos += 1;
            } else {
                break;
            }
        }
        let s = std::str::from_utf8(&self.bytes[start..self.pos]).ok()?;
        s.parse::<f64>().ok()
    }

    fn parse_array(&mut self) -> Option<Vec<Json>> {
        self.expect(b'[')?;
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Some(items);
        }
        loop {
            items.push(self.parse_value()?);
            self.skip_ws();
            match self.next_byte()? {
                b',' => continue,
                b']' => return Some(items),
                _ => return None,
            }
        }
    }

    fn parse_object(&mut self) -> Option<Vec<(String, Json)>> {
        self.expect(b'{')?;
        let mut entries = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Some(entries);
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            self.expect(b':')?;
            let value = self.parse_value()?;
            entries.push((key, value));
            self.skip_ws();
            match self.next_byte()? {
                b',' => continue,
                b'}' => return Some(entries),
                _ => return None,
            }
        }
    }
}

fn parse_json(input: &str) -> Option<Json> {
    let mut parser = JsonParser::new(input);
    let value = parser.parse_value()?;
    parser.skip_ws();
    if parser.pos == parser.bytes.len() {
        Some(value)
    } else {
        None
    }
}
