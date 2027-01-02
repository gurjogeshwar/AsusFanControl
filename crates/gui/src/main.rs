use std::env;
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use asus_fan_control_core::sysfs::{
    AsusControl, FanBackend, SetSpeedOutcome, SystemStatus, ThermalProfile,
};
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::group_box::{GroupBox, GroupBoxVariants};
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState, SliderValue};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::theme::{ActiveTheme, Theme, ThemeMode};
use gpui_kit::component::{Sizable, StyledExt};
use gpui_kit::*;

const REFRESH_INTERVAL: Duration = Duration::from_secs(2);
const UNSAFE_MIN_PERCENT: u8 = 40;
const UNSAFE_MAX_PERCENT: u8 = 99;

#[derive(Debug, Clone)]
struct Settings {
    fan_speed: u8,
    turn_off_control_on_exit: bool,
    forbid_unsafe_settings: bool,
    auto_refresh_stats: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            fan_speed: 90,
            turn_off_control_on_exit: true,
            forbid_unsafe_settings: true,
            auto_refresh_stats: true,
        }
    }
}

impl Settings {
    fn config_path() -> Option<PathBuf> {
        let base = env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
        Some(base.join("asus-fan-control").join("settings.ini"))
    }

    fn load() -> Self {
        let mut settings = Self::default();
        let Some(path) = Self::config_path() else {
            return settings;
        };
        let Ok(content) = fs::read_to_string(path) else {
            return settings;
        };
        for line in content.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let val = value.trim();
            match key.trim() {
                "fan_speed" => {
                    if let Ok(v) = val.parse::<u8>() {
                        settings.fan_speed = v.min(100);
                    }
                }
                "turn_off_control_on_exit" => {
                    if let Ok(v) = val.parse::<bool>() {
                        settings.turn_off_control_on_exit = v;
                    }
                }
                "forbid_unsafe_settings" => {
                    if let Ok(v) = val.parse::<bool>() {
                        settings.forbid_unsafe_settings = v;
                    }
                }
                "auto_refresh_stats" => {
                    if let Ok(v) = val.parse::<bool>() {
                        settings.auto_refresh_stats = v;
                    }
                }
                _ => {}
            }
        }
        settings
    }

    fn save(&self) {
        let Some(path) = Self::config_path() else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let body = format!(
            "fan_speed={}\n\
             turn_off_control_on_exit={}\n\
             forbid_unsafe_settings={}\n\
             auto_refresh_stats={}\n",
            self.fan_speed,
            self.turn_off_control_on_exit,
            self.forbid_unsafe_settings,
            self.auto_refresh_stats,
        );
        let _ = fs::write(path, body);
    }
}

struct StatusMessage {
    text: String,
    is_error: bool,
}

struct FanControlView {
    control: Result<AsusControl, String>,
    status: Option<SystemStatus>,
    settings: Settings,
    control_enabled: bool,
    applied_speed: Option<u8>,
    override_active_this_session: bool,
    slider: Entity<SliderState>,
    message: Option<StatusMessage>,
    _subscriptions: Vec<Subscription>,
    _refresh_task: Task<()>,
}

impl FanControlView {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let settings = Settings::load();
        let initial_speed = if settings.forbid_unsafe_settings {
            settings
                .fan_speed
                .clamp(UNSAFE_MIN_PERCENT, UNSAFE_MAX_PERCENT)
        } else {
            settings.fan_speed
        };

        let slider = cx.new(|_| {
            SliderState::new()
                .min(0.0)
                .max(100.0)
                .step(1.0)
                .default_value(f32::from(initial_speed))
        });

        let slider_sub =
            cx.subscribe_in(&slider, window, |this, _, event, window, cx| match event {
                SliderEvent::Change(val) => {
                    let raw = val.end().round().clamp(0.0, 100.0) as u8;
                    this.settings.fan_speed = raw;
                    cx.notify();
                }
                SliderEvent::Release(val) => {
                    let raw = val.end().round().clamp(0.0, 100.0) as u8;
                    this.settings.fan_speed = raw;
                    this.clamp_and_sync_slider(window, cx);
                    this.settings.save();
                    if this.control_enabled {
                        this.apply_fan_speed(this.settings.fan_speed, cx);
                    }
                }
            });

        let refresh_task = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(REFRESH_INTERVAL).await;
                let keep_going = this
                    .update(cx, |view, cx| {
                        if view.settings.auto_refresh_stats {
                            view.refresh(cx);
                        }
                    })
                    .is_ok();
                if !keep_going {
                    break;
                }
            }
        });

        let mut view = Self {
            control: AsusControl::open().map_err(|e| e.to_string()),
            status: None,
            settings,
            control_enabled: false,
            applied_speed: None,
            override_active_this_session: false,
            slider,
            message: None,
            _subscriptions: vec![slider_sub],
            _refresh_task: refresh_task,
        };
        view.refresh(cx);
        view
    }

    fn has_percent_control(&self) -> bool {
        self.status
            .as_ref()
            .is_some_and(|s| matches!(s.backend, FanBackend::HwmonPwm | FanBackend::AsusEc))
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        match &self.control {
            Ok(ctrl) => match ctrl.status() {
                Ok(st) => self.status = Some(st),
                Err(err) => {
                    self.message = Some(StatusMessage {
                        text: err.to_string(),
                        is_error: true,
                    });
                }
            },
            Err(err) => {
                self.message = Some(StatusMessage {
                    text: err.clone(),
                    is_error: true,
                });
            }
        }
        cx.notify();
    }

    fn clamp_and_sync_slider(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.forbid_unsafe_settings {
            self.settings.fan_speed = self
                .settings
                .fan_speed
                .clamp(UNSAFE_MIN_PERCENT, UNSAFE_MAX_PERCENT);
        }
        let target = f32::from(self.settings.fan_speed);
        self.slider.update(cx, |state, cx| {
            state.set_value(SliderValue::Single(target), window, cx);
        });
    }

    fn apply_fan_speed(&mut self, percent: u8, cx: &mut Context<Self>) {
        let Ok(ctrl) = &self.control else {
            return;
        };
        match ctrl.set_fan_speeds(percent) {
            Ok(outcomes) => {
                self.applied_speed = Some(percent);
                self.override_active_this_session = percent > 0;
                let text = if percent == 0 {
                    "Restored automatic BIOS fan control".to_string()
                } else {
                    let kind = match outcomes.first() {
                        Some(SetSpeedOutcome::EcDuty { .. }) => "ASUS EC PWM",
                        Some(SetSpeedOutcome::FullSpeedOverride { .. }) => "full-speed override",
                        _ => "manual PWM",
                    };
                    format!("Applied {percent}% ({kind}) to {} fan(s)", outcomes.len())
                };
                self.message = Some(StatusMessage {
                    text,
                    is_error: false,
                });
                self.refresh(cx);
            }
            Err(err) => {
                self.message = Some(StatusMessage {
                    text: err.to_string(),
                    is_error: true,
                });
                cx.notify();
            }
        }
    }

    fn apply_profile(&mut self, profile: ThermalProfile, cx: &mut Context<Self>) {
        let Ok(ctrl) = &self.control else {
            return;
        };
        match ctrl.set_profile(&profile) {
            Ok(()) => {
                self.message = Some(StatusMessage {
                    text: format!("Switched thermal profile to {profile}"),
                    is_error: false,
                });
                self.refresh(cx);
            }
            Err(err) => {
                self.message = Some(StatusMessage {
                    text: err.to_string(),
                    is_error: true,
                });
                cx.notify();
            }
        }
    }

    fn restore_on_exit(&self) {
        if self.settings.turn_off_control_on_exit
            && self.override_active_this_session
            && let Ok(ctrl) = &self.control
        {
            let _ = ctrl.set_fan_speeds(0);
        }
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        div()
            .h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .child(
                div()
                    .v_flex()
                    .gap_0p5()
                    .child(div().text_lg().font_semibold().child("ASUS Fan Control"))
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(format!("v{}", env!("CARGO_PKG_VERSION"))),
                    ),
            )
            .child(
                Button::new("refresh")
                    .small()
                    .outline()
                    .label("Refresh")
                    .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
            )
    }

    fn render_system_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let danger = cx.theme().danger;
        let border = cx.theme().border;

        let mut content = div().v_flex().gap_2().w_full();
        let Some(status) = &self.status else {
            return GroupBox::new().outline().title("System & Sensors").child(
                div()
                    .text_sm()
                    .text_color(danger)
                    .child("No compatible ASUS hwmon device detected."),
            );
        };

        let model = [
            status.dmi.vendor.as_deref(),
            status.dmi.product_name.as_deref(),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" ");
        if !model.is_empty() {
            content = content.child(div().text_sm().font_semibold().child(model));
        }

        let mut meta = Vec::new();
        if let Some(bios) = &status.dmi.bios_version {
            meta.push(format!("BIOS {bios}"));
        }
        meta.push(status.backend.as_str().to_string());
        if let Some(ver) = status.ec_version {
            meta.push(format!("table v{ver:#04x}"));
        }
        content = content.child(div().text_xs().text_color(muted).child(meta.join("  •  ")));

        // Temperatures
        let mut temps = div().v_flex().gap_1().pt_1();
        if let Some(cpu) = &status.cpu_temp {
            let label = cpu
                .label
                .as_deref()
                .map(|l| format!(" ({l})"))
                .unwrap_or_default();
            temps = temps.child(
                div()
                    .h_flex()
                    .justify_between()
                    .text_sm()
                    .child(div().text_color(muted).child(format!("CPU temp{label}")))
                    .child(
                        div()
                            .font_semibold()
                            .child(format!("{:.1} °C", cpu.celsius)),
                    ),
            );
        }
        for gpu in &status.gpu_temps {
            let label = gpu
                .label
                .as_deref()
                .map(|l| format!(" {l}"))
                .unwrap_or_default();
            temps = temps.child(
                div()
                    .h_flex()
                    .justify_between()
                    .text_sm()
                    .child(
                        div()
                            .text_color(muted)
                            .child(format!("GPU temp ({}{label})", gpu.source)),
                    )
                    .child(
                        div()
                            .font_semibold()
                            .child(format!("{:.1} °C", gpu.celsius)),
                    ),
            );
        }
        content = content.child(temps);

        // Fans
        let mut fans = div()
            .v_flex()
            .gap_1()
            .pt_2()
            .border_t_1()
            .border_color(border);
        fans = fans.child(
            div()
                .text_xs()
                .font_semibold()
                .text_color(muted)
                .child("Fans"),
        );
        for fan in &status.fans {
            let label = fan.label.as_deref().unwrap_or("unnamed");
            let mode = fan
                .pwm_enable
                .as_ref()
                .map(|m| m.as_str())
                .unwrap_or("unavailable");
            let duty = fan
                .pwm_duty
                .map(|d| format!("{}% • ", (f32::from(d) / 255.0 * 100.0).round() as u8))
                .unwrap_or_default();
            fans = fans.child(
                div()
                    .h_flex()
                    .justify_between()
                    .items_center()
                    .text_sm()
                    .child(
                        div()
                            .h_flex()
                            .gap_2()
                            .child(format!("[{}] {label}", fan.id))
                            .child(div().text_xs().text_color(muted).child(mode)),
                    )
                    .child(
                        div()
                            .font_semibold()
                            .child(format!("{duty}{} RPM", fan.rpm)),
                    ),
            );
        }
        content = content.child(fans);

        GroupBox::new()
            .outline()
            .title("System & Sensors")
            .child(content)
    }

    fn render_profile_card(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let status = self.status.as_ref()?;
        if status.active_profile.is_none() && status.profile_choices.is_empty() {
            return None;
        }
        let active = status.active_profile.clone();

        let make_btn = |id: &'static str, label: &'static str, profile: ThermalProfile| {
            let is_active = active.as_ref() == Some(&profile);
            let mut btn = Button::new(id)
                .small()
                .flex_1()
                .label(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.apply_profile(profile.clone(), cx);
                }));
            btn = if is_active {
                btn.primary()
            } else {
                btn.outline()
            };
            btn
        };

        Some(
            GroupBox::new().outline().title("Thermal Profile").child(
                div()
                    .h_flex()
                    .gap_2()
                    .w_full()
                    .child(make_btn("profile-quiet", "Quiet", ThermalProfile::Quiet))
                    .child(make_btn(
                        "profile-balanced",
                        "Balanced",
                        ThermalProfile::Balanced,
                    ))
                    .child(make_btn(
                        "profile-performance",
                        "Performance",
                        ThermalProfile::Performance,
                    )),
            ),
        )
    }

    fn render_fan_control_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let has_percent = self.has_percent_control();
        let has_custom_curve = self.status.as_ref().is_some_and(|s| s.has_custom_fan_curve);

        let body = if has_percent {
            let value_label = match self.applied_speed {
                Some(0) | None if !self.control_enabled => "auto (BIOS)".to_string(),
                Some(v) => format!("{v}%"),
                None => format!("{}%", self.settings.fan_speed),
            };

            div()
                .v_flex()
                .gap_3()
                .w_full()
                .child(
                    Switch::new("fan-control-toggle")
                        .label("Turn on fan control")
                        .checked(self.control_enabled)
                        .on_click(cx.listener(|this, checked: &bool, window, cx| {
                            this.control_enabled = *checked;
                            if *checked {
                                this.clamp_and_sync_slider(window, cx);
                                this.apply_fan_speed(this.settings.fan_speed, cx);
                            } else {
                                this.apply_fan_speed(0, cx);
                            }
                            this.settings.save();
                        })),
                )
                .child(
                    div()
                        .v_flex()
                        .gap_1()
                        .child(Slider::new(&self.slider).disabled(!self.control_enabled))
                        .child(
                            div()
                                .h_flex()
                                .justify_between()
                                .text_xs()
                                .text_color(muted)
                                .child(format!("Target: {}%", self.settings.fan_speed))
                                .child(format!("Current value: {value_label}")),
                        ),
                )
                .child(
                    div()
                        .h_flex()
                        .gap_2()
                        .child(
                            Button::new("mode-auto")
                                .small()
                                .outline()
                                .flex_1()
                                .label("Auto (BIOS)")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.control_enabled = false;
                                    this.apply_fan_speed(0, cx);
                                })),
                        )
                        .child(
                            Button::new("mode-full")
                                .small()
                                .secondary()
                                .flex_1()
                                .label("Full Speed (100%)")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.control_enabled = true;
                                    this.settings.fan_speed = 100;
                                    this.slider.update(cx, |state, cx| {
                                        state.set_value(SliderValue::Single(100.0), window, cx);
                                    });
                                    this.apply_fan_speed(100, cx);
                                })),
                        ),
                )
        } else {
            let ec_error = self
                .status
                .as_ref()
                .and_then(|s| s.ec_error.as_deref())
                .map(str::to_string);
            let note = if let Some(err) = ec_error {
                format!(
                    "ASUS EC backend unavailable ({err}). Enable \
                     programs.asus-fan-control.daemon.enable = true (or run with sudo) \
                     for 0–100% PWM control. Fallback controls below:"
                )
            } else if has_custom_curve {
                "This board exposes asus_custom_fan_curve (configurable via asusctl fan-curve), \
                 but no direct pwm duty files."
                    .to_string()
            } else {
                "Direct PWM duty (0–100%) and custom fan curves are not exposed by this board's \
                 asus-nb-wmi firmware. Use Thermal Profile above or toggle the mode below:"
                    .to_string()
            };

            div()
                .v_flex()
                .gap_2()
                .w_full()
                .child(div().text_xs().text_color(muted).child(note))
                .child(
                    div()
                        .h_flex()
                        .gap_2()
                        .child(
                            Button::new("mode-auto")
                                .small()
                                .outline()
                                .flex_1()
                                .label("Auto (BIOS)")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.control_enabled = false;
                                    this.apply_fan_speed(0, cx);
                                })),
                        )
                        .child(
                            Button::new("mode-full")
                                .small()
                                .secondary()
                                .flex_1()
                                .label("Full Speed (100%)")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.control_enabled = true;
                                    this.apply_fan_speed(100, cx);
                                })),
                        ),
                )
        };

        GroupBox::new().outline().title("Fan Control").child(body)
    }

    fn render_settings_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        GroupBox::new().outline().title("Advanced").child(
            div()
                .v_flex()
                .gap_2()
                .w_full()
                .child(
                    Checkbox::new("opt-turn-off-on-exit")
                        .label("Turn off control on exit")
                        .checked(self.settings.turn_off_control_on_exit)
                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                            this.settings.turn_off_control_on_exit = *checked;
                            this.settings.save();
                            cx.notify();
                        })),
                )
                .child(
                    Checkbox::new("opt-forbid-unsafe")
                        .label("Forbid unsafe settings (40–99%)")
                        .checked(self.settings.forbid_unsafe_settings)
                        .on_click(cx.listener(|this, checked: &bool, window, cx| {
                            this.settings.forbid_unsafe_settings = *checked;
                            this.clamp_and_sync_slider(window, cx);
                            this.settings.save();
                            cx.notify();
                        })),
                )
                .child(
                    Checkbox::new("opt-auto-refresh")
                        .label("Auto refresh stats (2s)")
                        .checked(self.settings.auto_refresh_stats)
                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                            this.settings.auto_refresh_stats = *checked;
                            this.settings.save();
                            cx.notify();
                        })),
                ),
        )
    }
}

impl Render for FanControlView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let bg = cx.theme().background;
        let fg = cx.theme().foreground;
        let success = cx.theme().success;
        let danger = cx.theme().danger;

        let mut content = div()
            .v_flex()
            .w_full()
            .p_4()
            .gap_3()
            .child(self.render_header(cx))
            .child(self.render_system_card(cx));

        if let Some(profile_card) = self.render_profile_card(cx) {
            content = content.child(profile_card);
        }

        content = content
            .child(self.render_fan_control_card(cx))
            .child(self.render_settings_card(cx));

        if let Some(msg) = &self.message {
            let color = if msg.is_error { danger } else { success };
            content = content.child(div().text_xs().text_color(color).child(msg.text.clone()));
        }

        div()
            .size_full()
            .bg(bg)
            .text_color(fg)
            .overflow_y_scrollbar()
            .child(content)
    }
}

fn main() {
    if let Some(code) = asus_fan_control_core::ec::maybe_handle_helper_args() {
        std::process::exit(code);
    }

    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(|cx| {
            gpui_kit::init(cx);
            Theme::change(ThemeMode::Dark, None, cx);

            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(460.0), px(580.0)),
                    cx,
                ))),
                window_min_size: Some(size(px(380.0), px(420.0))),
                titlebar: Some(TitlebarOptions {
                    title: Some("ASUS Fan Control".into()),
                    ..Default::default()
                }),
                ..Default::default()
            };

            let app_entity: std::rc::Rc<std::cell::RefCell<Option<Entity<FanControlView>>>> =
                std::rc::Rc::new(std::cell::RefCell::new(None));
            let quit_ref = app_entity.clone();

            cx.on_app_quit(move |cx| {
                if let Some(view) = quit_ref.borrow().as_ref() {
                    view.read(cx).restore_on_exit();
                }
                async {}
            })
            .detach();

            gpui_kit::open_window(options, cx, move |window, cx| {
                let view = cx.new(|cx| FanControlView::new(window, cx));
                *app_entity.borrow_mut() = Some(view.clone());
                view
            })
            .detach_and_log_err(cx);
        });
}
