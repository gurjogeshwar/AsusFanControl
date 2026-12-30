use std::env;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::unix::fs::FileExt;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use crate::sysfs::percent_to_pwm;

/// Private ASUS Embedded Controller I/O ports used by `AsusWinIO64.dll`
/// (independent of standard ACPI EC `0x62`/`0x66`).
pub const EC_DATA_PORT: u64 = 0x25C;
pub const EC_CMD_PORT: u64 = 0x25D;

const STATUS_OBF: u8 = 0x01;
const STATUS_IBF: u8 = 0x02;

const CMD_PREAMBLE: u8 = 0xFF;
const CMD_VERSION: u8 = 0xBB;
const CMD_TABLE: u8 = 0xDD;

const TABLE2_READ: u8 = 0x02;
const TABLE2_WRITE: u8 = 0x82;

const REG_FAN_COUNT: u8 = 0x30;
const REG_FAN_MODE: u8 = 0x31;
const REG_FAN_INDEX: u8 = 0x32;
const REG_FAN_RPM_LO: u8 = 0x33;
const REG_FAN_RPM_HI: u8 = 0x34;
const REG_FAN_PWM_DUTY: u8 = 0x35;

const IO_TIMEOUT: Duration = Duration::from_millis(50);
const POLL_SLEEP: Duration = Duration::from_micros(500);
const FAN_WRITE_DELAY: Duration = Duration::from_millis(20);
const PORT_PATH: &str = "/dev/port";

/// Serialize all in-process accesses to the shared `0x25C`/`0x25D` ports.
static EC_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EcFanReading {
    pub id: usize,
    pub rpm: u32,
    pub duty: u8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EcStatus {
    pub version: u8,
    pub fan_count: usize,
    /// `0` = automatic BIOS curve, `1` = manual PWM override.
    pub mode: u8,
    pub fans: Vec<EcFanReading>,
}

#[derive(Debug)]
pub enum EcError {
    PermissionDenied(io::Error),
    Io(io::Error),
    Timeout(&'static str),
    Unsupported(String),
    InvalidInput(String),
}

impl std::fmt::Display for EcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PermissionDenied(e) => write!(
                f,
                "permission denied opening '{PORT_PATH}' ({e}); run with sudo or install polkit/pkexec"
            ),
            Self::Io(e) => write!(f, "I/O error accessing ASUS EC ports: {e}"),
            Self::Timeout(stage) => write!(f, "timeout waiting for ASUS EC ({stage})"),
            Self::Unsupported(msg) => write!(f, "{msg}"),
            Self::InvalidInput(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for EcError {}

struct EcPort {
    file: File,
}

impl EcPort {
    fn open() -> Result<Self, EcError> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(PORT_PATH)
            .map_err(|e| {
                if e.kind() == io::ErrorKind::PermissionDenied {
                    EcError::PermissionDenied(e)
                } else {
                    EcError::Io(e)
                }
            })?;
        Ok(Self { file })
    }

    fn inb(&self, port: u64) -> Result<u8, EcError> {
        let mut buf = [0u8; 1];
        self.file
            .read_exact_at(&mut buf, port)
            .map_err(EcError::Io)?;
        Ok(buf[0])
    }

    fn outb(&self, port: u64, value: u8) -> Result<(), EcError> {
        self.file.write_all_at(&[value], port).map_err(EcError::Io)
    }

    fn wait_ibf_clear(&self) -> Result<(), EcError> {
        let deadline = Instant::now() + IO_TIMEOUT;
        while Instant::now() < deadline {
            if (self.inb(EC_CMD_PORT)? & STATUS_IBF) == 0 {
                return Ok(());
            }
            thread::sleep(POLL_SLEEP);
        }
        Err(EcError::Timeout("IBF did not clear"))
    }

    fn wait_obf_set(&self) -> Result<(), EcError> {
        let deadline = Instant::now() + IO_TIMEOUT;
        while Instant::now() < deadline {
            if (self.inb(EC_CMD_PORT)? & STATUS_OBF) != 0 {
                return Ok(());
            }
            thread::sleep(POLL_SLEEP);
        }
        Err(EcError::Timeout("OBF did not assert"))
    }

    fn drain(&self) -> Result<(), EcError> {
        for _ in 0..32 {
            if (self.inb(EC_CMD_PORT)? & STATUS_OBF) == 0 {
                break;
            }
            let _ = self.inb(EC_DATA_PORT)?;
            thread::sleep(POLL_SLEEP);
        }
        Ok(())
    }

    fn read_version(&self) -> Result<u8, EcError> {
        self.drain()?;
        self.wait_ibf_clear()?;
        self.outb(EC_CMD_PORT, CMD_PREAMBLE)?;
        self.wait_ibf_clear()?;
        self.outb(EC_CMD_PORT, CMD_VERSION)?;
        self.wait_ibf_clear()?;
        self.outb(EC_DATA_PORT, 50)?;
        self.wait_obf_set()?;
        self.inb(EC_DATA_PORT)
    }

    fn read_reg(&self, reg: u8) -> Result<u8, EcError> {
        self.drain()?;
        self.wait_ibf_clear()?;
        self.outb(EC_CMD_PORT, CMD_PREAMBLE)?;
        self.wait_ibf_clear()?;
        self.outb(EC_CMD_PORT, CMD_TABLE)?;
        for byte in [TABLE2_READ, reg, 0x00] {
            self.wait_ibf_clear()?;
            self.outb(EC_DATA_PORT, byte)?;
        }
        self.wait_obf_set()?;
        self.inb(EC_DATA_PORT)
    }

    fn write_reg(&self, reg: u8, value: u8) -> Result<(), EcError> {
        self.drain()?;
        self.wait_ibf_clear()?;
        self.outb(EC_CMD_PORT, CMD_PREAMBLE)?;
        self.wait_ibf_clear()?;
        self.outb(EC_CMD_PORT, CMD_TABLE)?;
        for byte in [TABLE2_WRITE, reg, value] {
            self.wait_ibf_clear()?;
            self.outb(EC_DATA_PORT, byte)?;
        }
        self.wait_ibf_clear()
    }

    fn verify_table(&self) -> Result<(u8, usize), EcError> {
        let version = self.read_version()?;
        if version == 0x00 || version == 0xFF {
            return Err(EcError::Unsupported(format!(
                "unexpected ASUS EC table version {version:#04x}"
            )));
        }
        let fan_count = usize::from(self.read_reg(REG_FAN_COUNT)?);
        if fan_count == 0 || fan_count > 4 {
            return Err(EcError::Unsupported(format!(
                "unexpected ASUS EC fan count {fan_count}"
            )));
        }
        Ok((version, fan_count))
    }

    fn read_status(&self) -> Result<EcStatus, EcError> {
        let (version, fan_count) = self.verify_table()?;
        let mode = self.read_reg(REG_FAN_MODE)?;
        let mut fans = Vec::with_capacity(fan_count);
        for id in 0..fan_count {
            self.write_reg(REG_FAN_INDEX, id as u8)?;
            let lo = u32::from(self.read_reg(REG_FAN_RPM_LO)?);
            let hi = u32::from(self.read_reg(REG_FAN_RPM_HI)?);
            let duty = self.read_reg(REG_FAN_PWM_DUTY)?;
            fans.push(EcFanReading {
                id,
                rpm: (hi << 8) | lo,
                duty,
            });
        }
        Ok(EcStatus {
            version,
            fan_count,
            mode,
            fans,
        })
    }

    fn apply_fan_settings(&self, settings: &[(usize, u8)]) -> Result<(), EcError> {
        let (_version, fan_count) = self.verify_table()?;
        for &(fan_id, percent) in settings {
            if fan_id >= fan_count {
                return Err(EcError::InvalidInput(format!(
                    "invalid fan id {fan_id} (EC reports {fan_count} fan(s))"
                )));
            }
            if percent > 100 {
                return Err(EcError::InvalidInput(format!(
                    "fan speed percent must be in 0..=100, got {percent}"
                )));
            }
        }

        for (idx, &(fan_id, percent)) in settings.iter().enumerate() {
            let duty = percent_to_pwm(percent);
            self.write_reg(REG_FAN_INDEX, fan_id as u8)?;
            self.write_reg(REG_FAN_MODE, u8::from(percent > 0))?;
            self.write_reg(REG_FAN_PWM_DUTY, duty)?;
            if idx + 1 < settings.len() {
                thread::sleep(FAN_WRITE_DELAY);
            }
        }
        Ok(())
    }

    fn set_all_fans(&self, percent: u8) -> Result<usize, EcError> {
        let (_version, fan_count) = self.verify_table()?;
        let settings: Vec<(usize, u8)> = (0..fan_count).map(|id| (id, percent)).collect();
        self.apply_fan_settings(&settings)?;
        Ok(fan_count)
    }
}

pub fn probe_direct() -> Result<EcStatus, EcError> {
    let _guard = EC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let port = EcPort::open()?;
    port.read_status()
}

pub fn set_all_direct(percent: u8) -> Result<usize, EcError> {
    let _guard = EC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let port = EcPort::open()?;
    port.set_all_fans(percent)
}

pub fn set_fans_direct(settings: &[(usize, u8)]) -> Result<(), EcError> {
    let _guard = EC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let port = EcPort::open()?;
    port.apply_fan_settings(settings)
}

/// Probes EC status directly, falling back to `sudo -n <self> --ec-probe`
/// (never invokes interactive `pkexec` during passive status polling).
pub fn probe_with_elevation() -> Result<EcStatus, EcError> {
    match probe_direct() {
        Ok(status) => Ok(status),
        Err(EcError::PermissionDenied(err)) => {
            let exe = env::current_exe().map_err(|_| EcError::PermissionDenied(err))?;
            let output = Command::new("sudo")
                .args(["-n"])
                .arg(exe)
                .arg("--ec-probe")
                .stdin(Stdio::null())
                .stderr(Stdio::piped())
                .output()
                .map_err(EcError::Io)?;
            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
                return Err(EcError::Unsupported(if stderr.is_empty() {
                    "EC probe requires root (sudo -n unavailable)".to_string()
                } else {
                    stderr
                }));
            }
            let stdout = String::from_utf8_lossy(&output.stdout);
            parse_probe_output(&stdout)
        }
        Err(err) => Err(err),
    }
}

/// Applies fan speeds to all fans via direct `/dev/port` access, falling back
/// to `sudo -n` and then `pkexec` invoking `<self> --ec-set=<percent>`.
pub fn set_all_with_elevation(percent: u8) -> Result<(), EcError> {
    match set_all_direct(percent) {
        Ok(_) => Ok(()),
        Err(EcError::PermissionDenied(err)) => {
            run_elevated_helper(&format!("--ec-set={percent}"), err)
        }
        Err(err) => Err(err),
    }
}

/// Applies per-fan speeds via direct `/dev/port` access, falling back to
/// `sudo -n` and then `pkexec` invoking `<self> --ec-set-fan=...`.
pub fn set_fans_with_elevation(settings: &[(usize, u8)]) -> Result<(), EcError> {
    match set_fans_direct(settings) {
        Ok(()) => Ok(()),
        Err(EcError::PermissionDenied(err)) => {
            let spec = settings
                .iter()
                .map(|(id, pct)| format!("{id}:{pct}"))
                .collect::<Vec<_>>()
                .join(",");
            run_elevated_helper(&format!("--ec-set-fan={spec}"), err)
        }
        Err(err) => Err(err),
    }
}

fn run_elevated_helper(arg: &str, orig_err: io::Error) -> Result<(), EcError> {
    let exe = env::current_exe().map_err(|_| EcError::PermissionDenied(orig_err))?;
    let mut last_stderr = String::new();

    for (prog, prefix) in [("sudo", &["-n"][..]), ("pkexec", &[][..])] {
        let Ok(output) = Command::new(prog)
            .args(prefix)
            .arg(&exe)
            .arg(arg)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()
        else {
            continue;
        };
        if output.status.success() {
            return Ok(());
        }
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        if !stderr.is_empty() {
            last_stderr = stderr;
        }
    }

    Err(EcError::Unsupported(if last_stderr.is_empty() {
        "failed to elevate ASUS EC write via sudo/pkexec".to_string()
    } else {
        last_stderr
    }))
}

fn format_probe_output(status: &EcStatus) -> String {
    let mut out = format!(
        "version={}\nfan_count={}\nmode={}\n",
        status.version, status.fan_count, status.mode
    );
    for fan in &status.fans {
        out.push_str(&format!("fan={}:{}:{}\n", fan.id, fan.rpm, fan.duty));
    }
    out
}

pub fn parse_probe_output(raw: &str) -> Result<EcStatus, EcError> {
    let mut version = None;
    let mut fan_count = None;
    let mut mode = None;
    let mut fans = Vec::new();

    for line in raw.lines() {
        let Some((key, val)) = line.split_once('=') else {
            continue;
        };
        match key.trim() {
            "version" => version = val.trim().parse::<u8>().ok(),
            "fan_count" => fan_count = val.trim().parse::<usize>().ok(),
            "mode" => mode = val.trim().parse::<u8>().ok(),
            "fan" => {
                let parts: Vec<&str> = val.trim().split(':').collect();
                if parts.len() == 3
                    && let (Ok(id), Ok(rpm), Ok(duty)) = (
                        parts[0].parse::<usize>(),
                        parts[1].parse::<u32>(),
                        parts[2].parse::<u8>(),
                    )
                {
                    fans.push(EcFanReading { id, rpm, duty });
                }
            }
            _ => {}
        }
    }

    match (version, fan_count, mode) {
        (Some(version), Some(fan_count), Some(mode)) => Ok(EcStatus {
            version,
            fan_count,
            mode,
            fans,
        }),
        _ => Err(EcError::Unsupported(
            "malformed EC probe response".to_string(),
        )),
    }
}

/// Internal privileged helper entry point invoked via `sudo -n` / `pkexec`.
/// Returns `Some(exit_code)` if an internal EC helper flag was handled.
pub fn maybe_handle_helper_args() -> Option<i32> {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.len() != 1 {
        return None;
    }
    let arg = &args[0];

    if arg == "--ec-probe" {
        return Some(match probe_direct() {
            Ok(status) => {
                print!("{}", format_probe_output(&status));
                0
            }
            Err(err) => {
                eprintln!("{err}");
                1
            }
        });
    }

    if let Some(val) = arg.strip_prefix("--ec-set=") {
        let percent: u8 = match val.trim().parse() {
            Ok(v) if v <= 100 => v,
            _ => {
                eprintln!("invalid percent '{val}'");
                return Some(1);
            }
        };
        return Some(match set_all_direct(percent) {
            Ok(_) => 0,
            Err(err) => {
                eprintln!("{err}");
                1
            }
        });
    }

    if let Some(val) = arg.strip_prefix("--ec-set-fan=") {
        let mut settings = Vec::new();
        for entry in val.split(',') {
            let Some((id_str, pct_str)) = entry.split_once(':') else {
                eprintln!("invalid fan setting '{entry}'");
                return Some(1);
            };
            let (Ok(id), Ok(pct)) = (id_str.trim().parse::<usize>(), pct_str.trim().parse::<u8>())
            else {
                eprintln!("invalid fan setting '{entry}'");
                return Some(1);
            };
            if pct > 100 {
                eprintln!("percent out of range: {pct}");
                return Some(1);
            }
            settings.push((id, pct));
        }
        return Some(match set_fans_direct(&settings) {
            Ok(()) => 0,
            Err(err) => {
                eprintln!("{err}");
                1
            }
        });
    }

    None
}
