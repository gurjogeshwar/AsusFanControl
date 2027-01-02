use std::env;
use std::process::ExitCode;

use asus_fan_control_core::cli::{Command, parse_args, print_usage, run_commands};
use asus_fan_control_core::sysfs::AsusControl;

fn main() -> ExitCode {
    if let Some(code) = asus_fan_control_core::ec::maybe_handle_helper_args() {
        return ExitCode::from(code as u8);
    }

    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() {
        print_usage();
        return ExitCode::from(1);
    }

    let commands = match parse_args(&args) {
        Ok(cmds) => cmds,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::from(1);
        }
    };

    if commands
        .iter()
        .all(|c| matches!(c, Command::Help | Command::Version))
    {
        for cmd in commands {
            match cmd {
                Command::Help => print_usage(),
                Command::Version => println!("asus-fan-control {}", env!("CARGO_PKG_VERSION")),
                _ => {}
            }
        }
        return ExitCode::SUCCESS;
    }

    let is_server = commands.iter().any(|c| matches!(c, Command::Serve(_)));
    let control = if is_server {
        AsusControl::open_direct()
    } else {
        AsusControl::open()
    };
    let control = match control {
        Ok(c) => c,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::from(1);
        }
    };

    if let Err(err) = run_commands(&control, &commands) {
        eprintln!("error: {err}");
        return ExitCode::from(1);
    }

    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use asus_fan_control_core::cli::{Command, parse_args};
    use asus_fan_control_core::sysfs::{
        AsusControl, SetSpeedOutcome, SysfsPaths, ThermalProfile, percent_to_pwm,
    };

    static TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn temp_sysfs(name: &str) -> (PathBuf, SysfsPaths) {
        let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "asus-fan-control-test-{}-{id}-{name}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let hwmon_dir = root.join("class/hwmon");
        let thermal_dir = root.join("class/thermal");
        let platform_dir = root.join("devices/platform/asus-nb-wmi");
        let dmi_dir = root.join("class/dmi/id");
        fs::create_dir_all(&hwmon_dir).unwrap();
        fs::create_dir_all(&thermal_dir).unwrap();
        fs::create_dir_all(&platform_dir).unwrap();
        fs::create_dir_all(&dmi_dir).unwrap();
        (
            root,
            SysfsPaths {
                hwmon_dir,
                thermal_dir,
                platform_dir,
                dmi_dir,
            },
        )
    }

    fn write_file(path: &PathBuf, content: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    #[test]
    fn parse_original_and_linux_flags() {
        let cmds = parse_args([
            "--get-fan-count",
            "--get-fan-speeds",
            "--get-fan-speed=0,1",
            "--set-fan-speeds=50",
            "--set-fan-speed=0:80,1:0",
            "--get-cpu-temp",
            "--get-profile",
            "--set-profile=turbo",
            "--status",
        ])
        .unwrap();
        assert_eq!(
            cmds,
            vec![
                Command::GetFanCount,
                Command::GetFanSpeeds,
                Command::GetFanSpeed(vec![0, 1]),
                Command::SetFanSpeeds(50),
                Command::SetFanSpeed(vec![(0, 80), (1, 0)]),
                Command::GetCpuTemp,
                Command::GetProfile,
                Command::SetProfile(ThermalProfile::Performance),
                Command::Status,
            ]
        );
    }

    #[test]
    fn parse_rejects_out_of_range_and_malformed() {
        assert!(parse_args(["--set-fan-speeds=101"]).is_err());
        assert!(parse_args(["--set-fan-speed=0"]).is_err());
        assert!(parse_args(["--set-profile=invalid"]).is_err());
        assert!(parse_args(["--nope"]).is_err());
    }

    #[test]
    fn pwm_conversion_matches_expected_bounds() {
        assert_eq!(percent_to_pwm(0), 0);
        assert_eq!(percent_to_pwm(50), 128);
        assert_eq!(percent_to_pwm(100), 255);
    }

    #[test]
    fn manual_pwm_backend_writes_enable_and_duty() {
        let (root, paths) = temp_sysfs("manual-pwm");
        let asus = paths.hwmon_dir.join("hwmon0");
        write_file(&asus.join("name"), "asus\n");
        write_file(&asus.join("fan1_input"), "3200\n");
        write_file(&asus.join("fan1_label"), "cpu_fan\n");
        write_file(&asus.join("pwm1_enable"), "2\n");
        write_file(&asus.join("pwm1"), "0\n");

        let ctrl = AsusControl::open_with_paths(paths).unwrap();
        assert_eq!(ctrl.get_fan_count().unwrap(), 1);
        assert_eq!(ctrl.get_fan_speeds().unwrap(), vec![3200]);

        let outcome = ctrl.set_fan_speed(80, 0).unwrap();
        assert_eq!(
            outcome,
            SetSpeedOutcome::ManualDuty {
                fan_id: 0,
                percent: 80,
                duty: 204
            }
        );
        assert_eq!(fs::read_to_string(asus.join("pwm1_enable")).unwrap(), "1");
        assert_eq!(fs::read_to_string(asus.join("pwm1")).unwrap(), "204");

        let outcome = ctrl.set_fan_speed(0, 0).unwrap();
        assert_eq!(outcome, SetSpeedOutcome::AutoMode { fan_id: 0 });
        assert_eq!(fs::read_to_string(asus.join("pwm1_enable")).unwrap(), "2");

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn fa506qm_style_backend_handles_missing_pwm_duty() {
        let (root, paths) = temp_sysfs("fa506qm");
        let asus = paths.hwmon_dir.join("hwmon6");
        write_file(&asus.join("name"), "asus\n");
        write_file(&asus.join("fan1_input"), "3300\n");
        write_file(&asus.join("fan1_label"), "cpu_fan\n");
        write_file(&asus.join("fan2_input"), "3400\n");
        write_file(&asus.join("fan2_label"), "gpu_fan\n");
        write_file(&asus.join("pwm1_enable"), "2\n");
        write_file(&asus.join("pwm2_enable"), "0\n");

        let k10 = paths.hwmon_dir.join("hwmon5");
        write_file(&k10.join("name"), "k10temp\n");
        write_file(&k10.join("temp1_label"), "Tctl\n");
        write_file(&k10.join("temp1_input"), "51500\n");

        let pp = paths
            .platform_dir
            .join("platform-profile/platform-profile-0");
        write_file(&pp.join("profile"), "performance\n");
        write_file(&pp.join("choices"), "quiet balanced performance\n");
        write_file(&paths.platform_dir.join("throttle_thermal_policy"), "1\n");

        let ctrl = AsusControl::open_with_paths(paths).unwrap();
        assert_eq!(ctrl.get_fan_count().unwrap(), 2);
        assert_eq!(ctrl.get_fan_speeds().unwrap(), vec![3300, 3400]);
        assert!((ctrl.read_cpu_temp().unwrap().celsius - 51.5).abs() < 0.01);
        assert_eq!(ctrl.get_profile().unwrap(), ThermalProfile::Performance);

        // Intermediate percentages are rejected honestly instead of pretending to work.
        assert!(ctrl.set_fan_speed(50, 0).is_err());

        // 100% triggers pwm_enable=0; 0% restores pwm_enable=2.
        assert_eq!(
            ctrl.set_fan_speed(100, 0).unwrap(),
            SetSpeedOutcome::FullSpeedOverride { fan_id: 0 }
        );
        assert_eq!(fs::read_to_string(asus.join("pwm1_enable")).unwrap(), "0");
        assert_eq!(
            ctrl.set_fan_speed(0, 0).unwrap(),
            SetSpeedOutcome::AutoMode { fan_id: 0 }
        );
        assert_eq!(fs::read_to_string(asus.join("pwm1_enable")).unwrap(), "2");

        // Profile switching writes platform-profile.
        ctrl.set_profile(&ThermalProfile::Quiet).unwrap();
        assert_eq!(fs::read_to_string(pp.join("profile")).unwrap(), "quiet");

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn api_json_menubar_and_socket_commands() {
        use asus_fan_control_core::api::{
            handle_request_line, status_to_json, status_to_menubar_json,
        };

        let (root, paths) = temp_sysfs("api");
        let asus = paths.hwmon_dir.join("hwmon0");
        write_file(&asus.join("name"), "asus\n");
        write_file(&asus.join("fan1_input"), "3200\n");
        write_file(&asus.join("fan1_label"), "cpu_fan\n");
        write_file(&asus.join("pwm1_enable"), "2\n");
        write_file(&asus.join("pwm1"), "128\n");

        let k10 = paths.hwmon_dir.join("hwmon5");
        write_file(&k10.join("name"), "k10temp\n");
        write_file(&k10.join("temp1_label"), "Tctl\n");
        write_file(&k10.join("temp1_input"), "54500\n");

        let pp = paths
            .platform_dir
            .join("platform-profile/platform-profile-0");
        write_file(&pp.join("profile"), "balanced\n");
        write_file(&pp.join("choices"), "quiet balanced performance\n");

        let ctrl = AsusControl::open_with_paths(paths).unwrap();
        let status = ctrl.status().unwrap();

        let json = status_to_json(&status);
        assert!(json.contains("\"ok\":true"));
        assert!(json.contains("\"profile\":\"balanced\""));
        assert!(json.contains("\"rpm\":3200"));
        assert!(json.contains("\"percent\":50"));

        let bar = status_to_menubar_json(&status);
        assert!(bar.contains("\"text\":\"3200 RPM • 54°C\""));
        assert!(bar.contains("\"percentage\":50"));
        assert!(bar.contains("\"class\":[\"balanced\",\"auto\"]"));

        assert!(handle_request_line(&ctrl, r#"{"cmd":"ping"}"#).contains("\"ok\":true"));
        let res = handle_request_line(&ctrl, r#"{"cmd":"set_fan_speed","fan_id":0,"percent":75}"#);
        assert!(res.contains("\"percent\":75"));
        let res = handle_request_line(&ctrl, r#"{"cmd":"set_profile","profile":"quiet"}"#);
        assert!(res.contains("\"profile\":\"quiet\""));
        assert!(handle_request_line(&ctrl, r#"{"cmd":"bogus"}"#).contains("\"ok\":false"));

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn daemon_socket_client_round_trips_status_and_controls() {
        use std::os::unix::net::UnixListener;
        use std::thread;

        use asus_fan_control_core::api::{handle_request_line, parse_status_response};

        let (root, paths) = temp_sysfs("daemon");
        let asus = paths.hwmon_dir.join("hwmon0");
        write_file(&asus.join("name"), "asus\n");
        write_file(&asus.join("fan1_input"), "3600\n");
        write_file(&asus.join("fan1_label"), "cpu_fan\n");
        write_file(&asus.join("pwm1_enable"), "2\n");
        write_file(&asus.join("pwm1"), "128\n");

        let k10 = paths.hwmon_dir.join("hwmon5");
        write_file(&k10.join("name"), "k10temp\n");
        write_file(&k10.join("temp1_label"), "Tctl\n");
        write_file(&k10.join("temp1_input"), "61250\n");

        let pp = paths
            .platform_dir
            .join("platform-profile/platform-profile-0");
        write_file(&pp.join("profile"), "balanced\n");
        write_file(&pp.join("choices"), "quiet balanced performance\n");
        write_file(&paths.dmi_dir.join("sys_vendor"), "ASUSTeK\n");
        write_file(&paths.dmi_dir.join("product_name"), "FA506QM\n");
        write_file(&paths.dmi_dir.join("bios_version"), "FA506QM.316\n");

        let sock = root.join("asus-fan-control.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let server_ctrl = AsusControl::open_with_paths(paths).unwrap();

        let server = thread::spawn(move || {
            use std::io::{BufRead, BufReader, Write};
            for _ in 0..5 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let resp = handle_request_line(&server_ctrl, &line);
                writeln!(stream, "{resp}").unwrap();
                stream.flush().unwrap();
            }
        });

        let client = AsusControl::open_with_socket(sock).unwrap();
        let st = client.status().unwrap();
        assert_eq!(st.dmi.product_name.as_deref(), Some("ASUSTeK FA506QM"));
        assert_eq!(st.dmi.bios_version.as_deref(), Some("FA506QM.316"));
        assert_eq!(st.fans.len(), 1);
        assert_eq!(st.fans[0].rpm, 3600);
        assert_eq!(st.active_profile, Some(ThermalProfile::Balanced));
        assert!((st.cpu_temp.unwrap().celsius - 61.2).abs() < 0.15);

        let outcomes = client.set_fan_speeds(75).unwrap();
        assert_eq!(
            outcomes,
            vec![SetSpeedOutcome::ManualDuty {
                fan_id: 0,
                percent: 75,
                duty: 191,
            }]
        );
        client.set_profile(&ThermalProfile::Performance).unwrap();
        let st2 = client.status().unwrap();
        assert_eq!(st2.active_profile, Some(ThermalProfile::Performance));

        server.join().unwrap();

        let err = parse_status_response(r#"{"ok":false,"error":"boom \"quoted\""}"#).unwrap_err();
        assert!(err.to_string().contains("boom \"quoted\""));

        let _ = fs::remove_dir_all(root);
    }
}
