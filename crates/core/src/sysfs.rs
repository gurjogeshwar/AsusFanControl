use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

use crate::api;
use crate::ec;

#[derive(Debug, Clone)]
pub struct SysfsPaths {
    pub hwmon_dir: PathBuf,
    pub thermal_dir: PathBuf,
    pub platform_dir: PathBuf,
    pub dmi_dir: PathBuf,
}

impl Default for SysfsPaths {
    fn default() -> Self {
        Self {
            hwmon_dir: PathBuf::from("/sys/class/hwmon"),
            thermal_dir: PathBuf::from("/sys/class/thermal"),
            platform_dir: PathBuf::from("/sys/devices/platform/asus-nb-wmi"),
            dmi_dir: PathBuf::from("/sys/class/dmi/id"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PwmMode {
    /// `pwm*_enable == 0`: full-speed / test mode override (no BIOS throttling).
    FullSpeed,
    /// `pwm*_enable == 1`: manual PWM duty control.
    Manual,
    /// `pwm*_enable == 2`: automatic BIOS/EC control.
    Auto,
    /// Any other driver-specific value.
    Other(u8),
}

impl PwmMode {
    pub fn from_u8(val: u8) -> Self {
        match val {
            0 => Self::FullSpeed,
            1 => Self::Manual,
            2 => Self::Auto,
            other => Self::Other(other),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::FullSpeed => "full-speed/override (0)",
            Self::Manual => "manual (1)",
            Self::Auto => "auto/BIOS (2)",
            Self::Other(_) => "other",
        }
    }
}

#[derive(Debug, Clone)]
pub struct FanInfo {
    /// 0-based index (matches original AsusFanControl CLI).
    pub id: usize,
    /// 1-based sysfs index (`fan1_input`, `pwm1`, ...).
    pub sysfs_index: usize,
    pub label: Option<String>,
    pub rpm: u32,
    pub pwm_path: Option<PathBuf>,
    pub pwm_enable_path: Option<PathBuf>,
    pub pwm_enable: Option<PwmMode>,
    pub pwm_duty: Option<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThermalProfile {
    Quiet,
    Balanced,
    Performance,
}

impl ThermalProfile {
    pub fn parse(raw: &str) -> Result<Self, AsusError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "quiet" | "silent" => Ok(Self::Quiet),
            "balanced" | "normal" => Ok(Self::Balanced),
            "performance" | "turbo" => Ok(Self::Performance),
            other => Err(AsusError::InvalidInput(format!(
                "unknown profile '{other}' (expected quiet/silent, balanced, or performance/turbo)"
            ))),
        }
    }

    pub fn as_platform_profile(&self) -> &'static str {
        match self {
            Self::Quiet => "quiet",
            Self::Balanced => "balanced",
            Self::Performance => "performance",
        }
    }

    /// Mapping used by Linux `asus-nb-wmi` `throttle_thermal_policy`.
    pub fn as_throttle_policy(&self) -> u8 {
        match self {
            Self::Balanced => 0,
            Self::Performance => 1,
            Self::Quiet => 2,
        }
    }

    pub fn from_throttle_policy(val: u8) -> Result<Self, AsusError> {
        match val {
            0 => Ok(Self::Balanced),
            1 => Ok(Self::Performance),
            2 => Ok(Self::Quiet),
            other => Err(AsusError::InvalidData(format!(
                "unexpected throttle_thermal_policy value '{other}'"
            ))),
        }
    }
}

impl fmt::Display for ThermalProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_platform_profile())
    }
}

#[derive(Debug, Clone)]
pub struct TempReading {
    pub source: String,
    pub label: Option<String>,
    pub celsius: f32,
}

#[derive(Debug, Clone)]
pub struct DmiInfo {
    pub vendor: Option<String>,
    pub product_name: Option<String>,
    pub bios_version: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FanBackend {
    /// Standard Linux `hwmon` `pwm*` duty files.
    HwmonPwm,
    /// Direct ASUS private EC ports `0x25C`/`0x25D` (same protocol as `AsusWinIO64.dll`).
    AsusEc,
    /// Only `hwmon` `pwm*_enable` files exist (no duty control; may be a no-op on some BIOSes).
    HwmonModeOnly,
    /// No writable fan control interface detected.
    None,
}

impl FanBackend {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::HwmonPwm => "hwmon PWM",
            Self::AsusEc => "ASUS EC (0x25C/0x25D)",
            Self::HwmonModeOnly => "hwmon mode-only",
            Self::None => "read-only",
        }
    }
}

#[derive(Debug, Clone)]
pub struct SystemStatus {
    pub dmi: DmiInfo,
    pub asus_hwmon_path: PathBuf,
    pub backend: FanBackend,
    pub ec_version: Option<u8>,
    pub ec_error: Option<String>,
    pub has_custom_fan_curve: bool,
    pub fans: Vec<FanInfo>,
    pub cpu_temp: Option<TempReading>,
    pub gpu_temps: Vec<TempReading>,
    pub active_profile: Option<ThermalProfile>,
    pub profile_choices: Vec<String>,
}

#[derive(Debug)]
pub enum AsusError {
    DeviceNotFound(String),
    FanNotFound { id: usize, count: usize },
    InvalidInput(String),
    InvalidData(String),
    UnsupportedControl(String),
    PermissionDenied { path: PathBuf, source: io::Error },
    Io { path: PathBuf, source: io::Error },
}

impl fmt::Display for AsusError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DeviceNotFound(msg) => write!(f, "{msg}"),
            Self::FanNotFound { id, count } => {
                write!(
                    f,
                    "invalid fan id {id} (detected {count} fan(s), valid range: 0..{})",
                    count.saturating_sub(1)
                )
            }
            Self::InvalidInput(msg) => write!(f, "{msg}"),
            Self::InvalidData(msg) => write!(f, "{msg}"),
            Self::UnsupportedControl(msg) => write!(f, "{msg}"),
            Self::PermissionDenied { path, source } => write!(
                f,
                "permission denied writing/reading '{}' ({source}); run with sudo, install polkit/pkexec, or enable programs.asus-fan-control.allowGroupAccess",
                path.display()
            ),
            Self::Io { path, source } => {
                write!(f, "I/O error on '{}': {source}", path.display())
            }
        }
    }
}

impl std::error::Error for AsusError {}

pub struct AsusControl {
    paths: SysfsPaths,
    asus_hwmon: PathBuf,
    /// When set, all operations are forwarded to the privileged Unix socket daemon.
    daemon_socket: Option<PathBuf>,
    /// When true (real `/sys` access), allows falling back to `asusctl` for
    /// thermal profiles, direct ASUS EC ports (`0x25C`/`0x25D`), and `sudo -n` / `pkexec`.
    use_system_helpers: bool,
    /// True when the private ASUS EC table (`0x25C`/`0x25D`) responded to probing.
    has_ec_backend: bool,
    /// Human-readable error when the EC backend probe failed (if applicable).
    ec_probe_error: Option<String>,
}

impl AsusControl {
    pub fn open() -> Result<Self, AsusError> {
        let sock = api::daemon_socket_path();
        if api::ping_daemon(&sock) {
            return Ok(Self::from_daemon_socket(sock));
        }
        Self::open_direct()
    }

    pub fn open_direct() -> Result<Self, AsusError> {
        let mut ctrl = Self::open_with_paths(SysfsPaths::default())?;
        ctrl.use_system_helpers = true;
        if !ctrl.has_direct_hwmon_pwm() {
            match ec::probe_with_elevation() {
                Ok(_) => ctrl.has_ec_backend = true,
                Err(err) => ctrl.ec_probe_error = Some(err.to_string()),
            }
        }
        Ok(ctrl)
    }

    pub fn open_with_socket(socket_path: PathBuf) -> Result<Self, AsusError> {
        if !api::ping_daemon(&socket_path) {
            return Err(AsusError::DeviceNotFound(format!(
                "no responding asus-fan-control daemon at '{}'",
                socket_path.display()
            )));
        }
        Ok(Self::from_daemon_socket(socket_path))
    }

    fn from_daemon_socket(socket_path: PathBuf) -> Self {
        Self {
            paths: SysfsPaths::default(),
            asus_hwmon: PathBuf::from("/sys/class/hwmon"),
            daemon_socket: Some(socket_path),
            use_system_helpers: false,
            has_ec_backend: false,
            ec_probe_error: None,
        }
    }

    pub fn open_with_paths(paths: SysfsPaths) -> Result<Self, AsusError> {
        let asus_hwmon = find_hwmon_by_name(&paths.hwmon_dir, "asus").ok_or_else(|| {
            AsusError::DeviceNotFound(format!(
                "no 'asus' hwmon device found under '{}' (is the asus_nb_wmi kernel module loaded?)",
                paths.hwmon_dir.display()
            ))
        })?;
        Ok(Self {
            paths,
            asus_hwmon,
            daemon_socket: None,
            use_system_helpers: false,
            has_ec_backend: false,
            ec_probe_error: None,
        })
    }

    pub fn daemon_socket(&self) -> Option<&Path> {
        self.daemon_socket.as_deref()
    }

    fn daemon_status_request(&self, payload: &str) -> Result<SystemStatus, AsusError> {
        let sock = self.daemon_socket.as_deref().ok_or_else(|| {
            AsusError::DeviceNotFound("daemon socket is not configured".to_string())
        })?;
        let raw = api::send_request(sock, payload)?;
        api::parse_status_response(&raw)
    }

    pub fn has_direct_hwmon_pwm(&self) -> bool {
        if self.daemon_socket.is_some() {
            return self
                .daemon_status_request(r#"{"cmd":"status"}"#)
                .is_ok_and(|s| s.backend == FanBackend::HwmonPwm);
        }
        self.discover_fan_indices().is_ok_and(|idxs| {
            idxs.iter()
                .any(|i| self.asus_hwmon.join(format!("pwm{i}")).is_file())
        })
    }

    pub fn has_ec_backend(&self) -> bool {
        if self.daemon_socket.is_some() {
            return self
                .daemon_status_request(r#"{"cmd":"status"}"#)
                .is_ok_and(|s| s.backend == FanBackend::AsusEc);
        }
        self.has_ec_backend
    }

    pub fn backend(&self) -> FanBackend {
        if self.daemon_socket.is_some() {
            return self
                .daemon_status_request(r#"{"cmd":"status"}"#)
                .map(|s| s.backend)
                .unwrap_or(FanBackend::None);
        }
        if self.has_direct_hwmon_pwm() {
            FanBackend::HwmonPwm
        } else if self.has_ec_backend {
            FanBackend::AsusEc
        } else if self.discover_fan_indices().is_ok_and(|idxs| {
            idxs.iter()
                .any(|i| self.asus_hwmon.join(format!("pwm{i}_enable")).is_file())
        }) {
            FanBackend::HwmonModeOnly
        } else {
            FanBackend::None
        }
    }

    pub fn has_custom_fan_curve(&self) -> bool {
        if self.daemon_socket.is_some() {
            return self
                .daemon_status_request(r#"{"cmd":"status"}"#)
                .is_ok_and(|s| s.has_custom_fan_curve);
        }
        find_hwmon_by_name(&self.paths.hwmon_dir, "asus_custom_fan_curve").is_some()
    }

    pub fn get_fan_count(&self) -> Result<usize, AsusError> {
        if self.daemon_socket.is_some() {
            return Ok(self
                .daemon_status_request(r#"{"cmd":"status"}"#)?
                .fans
                .len());
        }
        Ok(self.discover_fan_indices()?.len())
    }

    pub fn get_fan_info(&self, fan_id: usize) -> Result<FanInfo, AsusError> {
        if self.daemon_socket.is_some() {
            let fans = self.daemon_status_request(r#"{"cmd":"status"}"#)?.fans;
            let count = fans.len();
            return fans
                .into_iter()
                .find(|f| f.id == fan_id)
                .ok_or(AsusError::FanNotFound { id: fan_id, count });
        }
        let indices = self.discover_fan_indices()?;
        let Some(&sysfs_index) = indices.get(fan_id) else {
            return Err(AsusError::FanNotFound {
                id: fan_id,
                count: indices.len(),
            });
        };
        self.read_fan_info(fan_id, sysfs_index)
    }

    pub fn get_fans(&self) -> Result<Vec<FanInfo>, AsusError> {
        if self.daemon_socket.is_some() {
            return Ok(self.daemon_status_request(r#"{"cmd":"status"}"#)?.fans);
        }
        let indices = self.discover_fan_indices()?;
        indices
            .into_iter()
            .enumerate()
            .map(|(id, sysfs_index)| self.read_fan_info(id, sysfs_index))
            .collect()
    }

    pub fn get_fan_speed(&self, fan_id: usize) -> Result<u32, AsusError> {
        Ok(self.get_fan_info(fan_id)?.rpm)
    }

    pub fn get_fan_speeds(&self) -> Result<Vec<u32>, AsusError> {
        Ok(self.get_fans()?.into_iter().map(|f| f.rpm).collect())
    }

    /// Mirrors `AsusControl.SetFanSpeed(int percent, byte fanIndex)`.
    /// `percent == 0` disables test/manual override and returns control to BIOS auto mode.
    pub fn set_fan_speed(&self, percent: u8, fan_id: usize) -> Result<SetSpeedOutcome, AsusError> {
        if percent > 100 {
            return Err(AsusError::InvalidInput(format!(
                "fan speed percent must be in 0..=100, got {percent}"
            )));
        }

        if self.daemon_socket.is_some() {
            let payload =
                format!("{{\"cmd\":\"set_fan_speed\",\"fan_id\":{fan_id},\"percent\":{percent}}}");
            let status = self.daemon_status_request(&payload)?;
            let duty = status
                .fans
                .iter()
                .find(|f| f.id == fan_id)
                .and_then(|f| f.pwm_duty)
                .unwrap_or_else(|| percent_to_pwm(percent));
            return Ok(outcome_from_backend(status.backend, fan_id, percent, duty));
        }

        if self.has_ec_backend && !self.has_direct_hwmon_pwm() {
            let duty = percent_to_pwm(percent);
            ec::set_fans_with_elevation(&[(fan_id, percent)])
                .map_err(|e| AsusError::UnsupportedControl(e.to_string()))?;
            return Ok(if percent == 0 {
                SetSpeedOutcome::AutoMode { fan_id }
            } else {
                SetSpeedOutcome::EcDuty {
                    fan_id,
                    percent,
                    duty,
                }
            });
        }

        let fan = self.get_fan_info(fan_id)?;
        let (writes, outcome) = self.plan_fan_speed(&fan, percent)?;
        write_sysfs_batch(&writes, self.use_system_helpers)?;
        Ok(outcome)
    }

    /// Mirrors `AsusControl.SetFanSpeeds(int percent)`, sleeping 20ms between fans
    /// just like the original C# implementation.
    pub fn set_fan_speeds(&self, percent: u8) -> Result<Vec<SetSpeedOutcome>, AsusError> {
        if percent > 100 {
            return Err(AsusError::InvalidInput(format!(
                "fan speed percent must be in 0..=100, got {percent}"
            )));
        }

        if self.daemon_socket.is_some() {
            let payload = format!("{{\"cmd\":\"set_fan_speeds\",\"percent\":{percent}}}");
            let status = self.daemon_status_request(&payload)?;
            return Ok(status
                .fans
                .iter()
                .map(|fan| {
                    let duty = fan.pwm_duty.unwrap_or_else(|| percent_to_pwm(percent));
                    outcome_from_backend(status.backend, fan.id, percent, duty)
                })
                .collect());
        }

        if self.has_ec_backend && !self.has_direct_hwmon_pwm() {
            let count = self.get_fan_count()?;
            let duty = percent_to_pwm(percent);
            ec::set_all_with_elevation(percent)
                .map_err(|e| AsusError::UnsupportedControl(e.to_string()))?;
            return Ok((0..count)
                .map(|fan_id| {
                    if percent == 0 {
                        SetSpeedOutcome::AutoMode { fan_id }
                    } else {
                        SetSpeedOutcome::EcDuty {
                            fan_id,
                            percent,
                            duty,
                        }
                    }
                })
                .collect());
        }

        let fans = self.get_fans()?;
        let mut all_writes: Vec<(PathBuf, String)> = Vec::new();
        let mut outcomes = Vec::with_capacity(fans.len());

        for fan in &fans {
            let (writes, outcome) = self.plan_fan_speed(fan, percent)?;
            all_writes.extend(writes);
            outcomes.push(outcome);
        }

        // Write sequentially when direct access works (preserving the 20ms gap
        // from the original C# code); if root elevation is needed, run all
        // remaining writes in one single sudo/pkexec call so the user is never
        // prompted more than once.
        for (idx, (path, value)) in all_writes.iter().enumerate() {
            match fs::write(path, value) {
                Ok(()) => {
                    if idx + 1 < all_writes.len() {
                        thread::sleep(Duration::from_millis(20));
                    }
                }
                Err(source) if source.kind() == io::ErrorKind::PermissionDenied => {
                    if !self.use_system_helpers {
                        return Err(map_io(path, source));
                    }
                    let remaining = &all_writes[idx..];
                    write_sysfs_elevated(remaining).map_err(|_| map_io(path, source))?;
                    break;
                }
                Err(source) => return Err(map_io(path, source)),
            }
        }

        Ok(outcomes)
    }

    fn plan_fan_speed(
        &self,
        fan: &FanInfo,
        percent: u8,
    ) -> Result<(Vec<(PathBuf, String)>, SetSpeedOutcome), AsusError> {
        let fan_id = fan.id;
        let duty = percent_to_pwm(percent);

        match (&fan.pwm_path, &fan.pwm_enable_path) {
            (Some(pwm_path), pwm_enable_path) => {
                if percent == 0 {
                    let writes = if let Some(enable_path) = pwm_enable_path {
                        vec![(enable_path.clone(), "2".to_string())]
                    } else {
                        vec![(pwm_path.clone(), "0".to_string())]
                    };
                    Ok((writes, SetSpeedOutcome::AutoMode { fan_id }))
                } else {
                    let mut writes = Vec::with_capacity(2);
                    if let Some(enable_path) = pwm_enable_path {
                        writes.push((enable_path.clone(), "1".to_string()));
                    }
                    writes.push((pwm_path.clone(), duty.to_string()));
                    Ok((
                        writes,
                        SetSpeedOutcome::ManualDuty {
                            fan_id,
                            percent,
                            duty,
                        },
                    ))
                }
            }
            (None, Some(enable_path)) => match percent {
                0 => Ok((
                    vec![(enable_path.clone(), "2".to_string())],
                    SetSpeedOutcome::AutoMode { fan_id },
                )),
                100 => Ok((
                    vec![(enable_path.clone(), "0".to_string())],
                    SetSpeedOutcome::FullSpeedOverride { fan_id },
                )),
                _ => {
                    let curve_hint = if self.has_custom_fan_curve() {
                        "This board exposes 'asus_custom_fan_curve', which can be used via asusctl fan-curve."
                    } else {
                        "Neither direct PWM duty nor 'asus_custom_fan_curve' is exposed on this hardware."
                    };
                    Err(AsusError::UnsupportedControl(format!(
                        "cannot set fan {fan_id} to {percent}%: '{}' has no pwm{} duty file ({curve_hint})\n\
                         Supported alternatives:\n\
                         \t--set-fan-speed={fan_id}:0     (restore automatic BIOS control: pwm{}=2)\n\
                         \t--set-fan-speed={fan_id}:100   (full-speed override: pwm{}=0)\n\
                         \t--set-profile=quiet|balanced|performance",
                        self.asus_hwmon.display(),
                        fan.sysfs_index,
                        fan.sysfs_index,
                        fan.sysfs_index,
                    )))
                }
            },
            (None, None) => Err(AsusError::UnsupportedControl(format!(
                "fan {fan_id} under '{}' exposes no writable pwm or pwm_enable interface; \
                 use --set-profile=quiet|balanced|performance instead",
                self.asus_hwmon.display()
            ))),
        }
    }

    pub fn read_cpu_temp(&self) -> Result<TempReading, AsusError> {
        if self.daemon_socket.is_some() {
            return self
                .daemon_status_request(r#"{"cmd":"status"}"#)?
                .cpu_temp
                .ok_or_else(|| {
                    AsusError::DeviceNotFound(
                        "could not find a CPU temperature sensor in hwmon or thermal_zone"
                            .to_string(),
                    )
                });
        }
        read_cpu_temp_from_paths(&self.paths).ok_or_else(|| {
            AsusError::DeviceNotFound(
                "could not find a CPU temperature sensor in hwmon or thermal_zone".to_string(),
            )
        })
    }

    pub fn read_gpu_temps(&self) -> Vec<TempReading> {
        if self.daemon_socket.is_some() {
            return self
                .daemon_status_request(r#"{"cmd":"status"}"#)
                .map(|s| s.gpu_temps)
                .unwrap_or_default();
        }
        let mut temps = Vec::new();
        for dir in list_hwmon_dirs(&self.paths.hwmon_dir) {
            let Some(name) = read_trimmed_opt(&dir.join("name")) else {
                continue;
            };
            if (name == "amdgpu" || name == "nouveau")
                && let Some(reading) = read_hwmon_temp(&dir, &name, None)
            {
                temps.push(reading);
            }
        }
        temps
    }

    pub fn get_profile(&self) -> Result<ThermalProfile, AsusError> {
        if self.daemon_socket.is_some() {
            return self
                .daemon_status_request(r#"{"cmd":"status"}"#)?
                .active_profile
                .ok_or_else(|| {
                    AsusError::UnsupportedControl(
                        "no platform-profile or throttle_thermal_policy exposed by daemon"
                            .to_string(),
                    )
                });
        }
        if let Some(profile_path) = self.find_platform_profile_file("profile") {
            let raw = read_trimmed(&profile_path)?;
            return ThermalProfile::parse(&raw);
        }
        let policy_path = self.paths.platform_dir.join("throttle_thermal_policy");
        if policy_path.is_file() {
            let raw = read_trimmed(&policy_path)?;
            let val: u8 = raw.parse().map_err(|_| {
                AsusError::InvalidData(format!("non-numeric throttle_thermal_policy '{raw}'"))
            })?;
            return ThermalProfile::from_throttle_policy(val);
        }
        Err(AsusError::UnsupportedControl(format!(
            "no platform-profile or throttle_thermal_policy found under '{}'",
            self.paths.platform_dir.display()
        )))
    }

    pub fn get_profile_choices(&self) -> Vec<String> {
        if self.daemon_socket.is_some() {
            return self
                .daemon_status_request(r#"{"cmd":"status"}"#)
                .map(|s| s.profile_choices)
                .unwrap_or_default();
        }
        if let Some(choices_path) = self.find_platform_profile_file("choices")
            && let Ok(raw) = read_trimmed(&choices_path)
        {
            return raw.split_whitespace().map(ToOwned::to_owned).collect();
        }
        if self
            .paths
            .platform_dir
            .join("throttle_thermal_policy")
            .is_file()
        {
            return vec![
                "quiet".to_string(),
                "balanced".to_string(),
                "performance".to_string(),
            ];
        }
        Vec::new()
    }

    pub fn set_profile(&self, profile: &ThermalProfile) -> Result<(), AsusError> {
        if self.daemon_socket.is_some() {
            let payload = format!(
                "{{\"cmd\":\"set_profile\",\"profile\":{}}}",
                api::json_escape(profile.as_platform_profile())
            );
            let _ = self.daemon_status_request(&payload)?;
            return Ok(());
        }
        // Prefer asusd via `asusctl` when available: it works unprivileged over D-Bus
        // and keeps asusd's AC/battery profile tracking in sync.
        if self.use_system_helpers && set_profile_via_asusctl(profile) {
            return Ok(());
        }
        if let Some(profile_path) = self.find_platform_profile_file("profile") {
            return write_sysfs(
                &profile_path,
                profile.as_platform_profile(),
                self.use_system_helpers,
            );
        }
        let policy_path = self.paths.platform_dir.join("throttle_thermal_policy");
        if policy_path.is_file() {
            return write_sysfs(
                &policy_path,
                &profile.as_throttle_policy().to_string(),
                self.use_system_helpers,
            );
        }
        Err(AsusError::UnsupportedControl(format!(
            "no writable platform-profile or throttle_thermal_policy found under '{}'",
            self.paths.platform_dir.display()
        )))
    }

    pub fn status(&self) -> Result<SystemStatus, AsusError> {
        if self.daemon_socket.is_some() {
            return self.daemon_status_request(r#"{"cmd":"status"}"#);
        }
        let mut fans = self.get_fans()?;
        let mut ec_version = None;
        let backend = self.backend();

        if self.has_ec_backend
            && !self.has_direct_hwmon_pwm()
            && let Ok(ec_status) = ec::probe_with_elevation()
        {
            ec_version = Some(ec_status.version);
            let mode = match ec_status.mode {
                0 => PwmMode::Auto,
                1 => PwmMode::Manual,
                other => PwmMode::Other(other),
            };
            for ec_fan in ec_status.fans {
                if let Some(fan) = fans.iter_mut().find(|f| f.id == ec_fan.id) {
                    fan.rpm = ec_fan.rpm;
                    fan.pwm_duty = Some(ec_fan.duty);
                    fan.pwm_enable = Some(mode.clone());
                }
            }
        }

        Ok(SystemStatus {
            dmi: read_dmi_info(&self.paths.dmi_dir),
            asus_hwmon_path: self.asus_hwmon.clone(),
            backend,
            ec_version,
            ec_error: self.ec_probe_error.clone(),
            has_custom_fan_curve: self.has_custom_fan_curve(),
            fans,
            cpu_temp: read_cpu_temp_from_paths(&self.paths),
            gpu_temps: self.read_gpu_temps(),
            active_profile: self.get_profile().ok(),
            profile_choices: self.get_profile_choices(),
        })
    }

    fn discover_fan_indices(&self) -> Result<Vec<usize>, AsusError> {
        let entries =
            fs::read_dir(&self.asus_hwmon).map_err(|source| map_io(&self.asus_hwmon, source))?;
        let mut indices = Vec::new();
        for entry in entries.flatten() {
            let file_name = entry.file_name();
            let Some(name) = file_name.to_str() else {
                continue;
            };
            if let Some(idx_str) = name
                .strip_prefix("fan")
                .and_then(|rest| rest.strip_suffix("_input"))
                && let Ok(idx) = idx_str.parse::<usize>()
            {
                indices.push(idx);
            }
        }
        indices.sort_unstable();
        Ok(indices)
    }

    fn read_fan_info(&self, id: usize, sysfs_index: usize) -> Result<FanInfo, AsusError> {
        let rpm_path = self.asus_hwmon.join(format!("fan{sysfs_index}_input"));
        let rpm_str = read_trimmed(&rpm_path)?;
        let rpm = rpm_str.parse::<u32>().map_err(|_| {
            AsusError::InvalidData(format!(
                "invalid fan RPM '{rpm_str}' in '{}'",
                rpm_path.display()
            ))
        })?;

        let label = read_trimmed_opt(&self.asus_hwmon.join(format!("fan{sysfs_index}_label")));
        let pwm_path = existing_file(self.asus_hwmon.join(format!("pwm{sysfs_index}")));
        let pwm_enable_path =
            existing_file(self.asus_hwmon.join(format!("pwm{sysfs_index}_enable")));

        let pwm_enable = pwm_enable_path
            .as_deref()
            .and_then(read_trimmed_opt)
            .and_then(|s| s.parse::<u8>().ok())
            .map(PwmMode::from_u8);

        let pwm_duty = pwm_path
            .as_deref()
            .and_then(read_trimmed_opt)
            .and_then(|s| s.parse::<u8>().ok());

        Ok(FanInfo {
            id,
            sysfs_index,
            label,
            rpm,
            pwm_path,
            pwm_enable_path,
            pwm_enable,
            pwm_duty,
        })
    }

    fn find_platform_profile_file(&self, file_name: &str) -> Option<PathBuf> {
        let pp_dir = self.paths.platform_dir.join("platform-profile");
        let entries = fs::read_dir(pp_dir).ok()?;
        let mut candidates: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path().join(file_name))
            .filter(|path| path.is_file())
            .collect();
        candidates.sort();
        candidates.into_iter().next()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetSpeedOutcome {
    AutoMode {
        fan_id: usize,
    },
    FullSpeedOverride {
        fan_id: usize,
    },
    ManualDuty {
        fan_id: usize,
        percent: u8,
        duty: u8,
    },
    EcDuty {
        fan_id: usize,
        percent: u8,
        duty: u8,
    },
}

pub fn percent_to_pwm(percent: u8) -> u8 {
    ((f32::from(percent.min(100)) / 100.0) * 255.0).round() as u8
}

fn outcome_from_backend(
    backend: FanBackend,
    fan_id: usize,
    percent: u8,
    duty: u8,
) -> SetSpeedOutcome {
    if percent == 0 {
        return SetSpeedOutcome::AutoMode { fan_id };
    }
    match backend {
        FanBackend::AsusEc => SetSpeedOutcome::EcDuty {
            fan_id,
            percent,
            duty,
        },
        FanBackend::HwmonPwm => SetSpeedOutcome::ManualDuty {
            fan_id,
            percent,
            duty,
        },
        _ => SetSpeedOutcome::FullSpeedOverride { fan_id },
    }
}

fn find_hwmon_by_name(hwmon_dir: &Path, target: &str) -> Option<PathBuf> {
    list_hwmon_dirs(hwmon_dir)
        .into_iter()
        .find(|dir| read_trimmed_opt(&dir.join("name")).as_deref() == Some(target))
}

fn list_hwmon_dirs(hwmon_dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(hwmon_dir) else {
        return Vec::new();
    };
    let mut dirs: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    dirs.sort();
    dirs
}

fn read_cpu_temp_from_paths(paths: &SysfsPaths) -> Option<TempReading> {
    let preferred_sensors: &[(&str, Option<&str>)] = &[
        ("k10temp", Some("Tctl")),
        ("k10temp", Some("Tdie")),
        ("k10temp", None),
        ("zenpower", Some("Tctl")),
        ("zenpower", None),
        ("coretemp", Some("Package id 0")),
        ("coretemp", None),
        ("acpitz", None),
    ];

    let dirs = list_hwmon_dirs(&paths.hwmon_dir);
    for &(sensor_name, preferred_label) in preferred_sensors {
        for dir in &dirs {
            if read_trimmed_opt(&dir.join("name")).as_deref() != Some(sensor_name) {
                continue;
            }
            if let Some(reading) = read_hwmon_temp(dir, sensor_name, preferred_label) {
                return Some(reading);
            }
        }
    }

    let tz_temp = paths.thermal_dir.join("thermal_zone0/temp");
    let raw = read_trimmed_opt(&tz_temp)?;
    let millic = raw.parse::<i64>().ok()?;
    let label = read_trimmed_opt(&paths.thermal_dir.join("thermal_zone0/type"));
    Some(TempReading {
        source: "thermal_zone0".to_string(),
        label,
        celsius: millic as f32 / 1000.0,
    })
}

fn read_hwmon_temp(
    dir: &Path,
    sensor_name: &str,
    preferred_label: Option<&str>,
) -> Option<TempReading> {
    let entries = fs::read_dir(dir).ok()?;
    let mut temp_indices: Vec<usize> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name();
            let s = name.to_str()?;
            s.strip_prefix("temp")?
                .strip_suffix("_input")?
                .parse::<usize>()
                .ok()
        })
        .collect();
    temp_indices.sort_unstable();

    for idx in temp_indices {
        let label = read_trimmed_opt(&dir.join(format!("temp{idx}_label")));
        if let Some(wanted) = preferred_label
            && label.as_deref() != Some(wanted)
        {
            continue;
        }
        let raw = read_trimmed_opt(&dir.join(format!("temp{idx}_input")))?;
        if let Ok(millic) = raw.parse::<i64>() {
            return Some(TempReading {
                source: sensor_name.to_string(),
                label,
                celsius: millic as f32 / 1000.0,
            });
        }
    }
    None
}

fn read_dmi_info(dmi_dir: &Path) -> DmiInfo {
    DmiInfo {
        vendor: read_trimmed_opt(&dmi_dir.join("sys_vendor")),
        product_name: read_trimmed_opt(&dmi_dir.join("product_name")),
        bios_version: read_trimmed_opt(&dmi_dir.join("bios_version")),
    }
}

fn existing_file(path: PathBuf) -> Option<PathBuf> {
    path.is_file().then_some(path)
}

fn read_trimmed(path: &Path) -> Result<String, AsusError> {
    fs::read_to_string(path)
        .map(|s| s.trim().to_string())
        .map_err(|source| map_io(path, source))
}

fn read_trimmed_opt(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

fn write_sysfs(path: &Path, value: &str, allow_elevation: bool) -> Result<(), AsusError> {
    write_sysfs_batch(&[(path.to_path_buf(), value.to_string())], allow_elevation)
}

fn write_sysfs_batch(writes: &[(PathBuf, String)], allow_elevation: bool) -> Result<(), AsusError> {
    for (idx, (path, value)) in writes.iter().enumerate() {
        match fs::write(path, value) {
            Ok(()) => {}
            Err(source) if source.kind() == io::ErrorKind::PermissionDenied => {
                if !allow_elevation {
                    return Err(map_io(path, source));
                }
                return write_sysfs_elevated(&writes[idx..]).map_err(|_| map_io(path, source));
            }
            Err(source) => return Err(map_io(path, source)),
        }
    }
    Ok(())
}

fn set_profile_via_asusctl(profile: &ThermalProfile) -> bool {
    let label = match profile {
        ThermalProfile::Quiet => "Quiet",
        ThermalProfile::Balanced => "Balanced",
        ThermalProfile::Performance => "Performance",
    };
    Command::new("asusctl")
        .args(["profile", "set", label])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Writes one or more `(path, value)` pairs via `sudo -n` (no password prompt)
/// or falls back to `pkexec` (polkit dialog). Uses positional arguments rather
/// than shell interpolation to avoid injection issues.
fn write_sysfs_elevated(writes: &[(PathBuf, String)]) -> Result<(), ()> {
    if writes.is_empty() {
        return Ok(());
    }

    let script = r#"while [ "$#" -ge 2 ]; do printf '%s\n' "$2" > "$1" || exit 1; shift 2; done"#;
    let mut args: Vec<String> = vec!["sh".into(), "-c".into(), script.into(), "_".into()];
    for (path, value) in writes {
        args.push(path.to_string_lossy().into_owned());
        args.push(value.clone());
    }

    // Fast path for a single write using `tee` (no subshell needed).
    if writes.len() == 1 {
        let (path, value) = &writes[0];
        for (prog, prefix) in [
            ("sudo", &["-n", "tee", "--"][..]),
            ("pkexec", &["tee", "--"][..]),
        ] {
            let mut cmd = Command::new(prog);
            cmd.args(prefix)
                .arg(path)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            if let Ok(mut child) = cmd.spawn() {
                if let Some(mut stdin) = child.stdin.take() {
                    let _ = stdin.write_all(value.as_bytes());
                }
                if child.wait().is_ok_and(|s| s.success()) {
                    return Ok(());
                }
            }
        }
        return Err(());
    }

    // Batched path for multiple writes so pkexec only prompts once.
    for (prog, prefix) in [("sudo", &["-n"][..]), ("pkexec", &[][..])] {
        let status = Command::new(prog)
            .args(prefix)
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if status.is_ok_and(|s| s.success()) {
            return Ok(());
        }
    }

    Err(())
}

fn map_io(path: &Path, source: io::Error) -> AsusError {
    if source.kind() == io::ErrorKind::PermissionDenied {
        AsusError::PermissionDenied {
            path: path.to_path_buf(),
            source,
        }
    } else {
        AsusError::Io {
            path: path.to_path_buf(),
            source,
        }
    }
}
