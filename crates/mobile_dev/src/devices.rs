//! Simulators, emulators and physical devices: booting, polling and selection.

use super::*;

impl MobileDevPanel {
    pub fn start_spotlight(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(project) = self.mobile_project.clone() else {
            return;
        };
        self.run_in_terminal("Spotlight", vec![commands::spotlight(&project)], window, cx);
    }

    pub(super) fn boot_selected_simulator(&mut self, cx: &mut Context<Self>) {
        let Some(device) = self.selected_apple_device().cloned() else {
            log::warn!("mobile_dev: no iOS simulator selected to boot");
            return;
        };
        if device.kind != AppleDeviceKind::Simulator {
            log::warn!("mobile_dev: the selected iOS device is not a simulator");
            return;
        }
        let udid = device.udid.to_string();
        cx.background_spawn(async move { apple::boot_simulator(&udid).await })
            .detach_and_log_err(cx);
    }

    pub(super) fn shutdown_selected_simulator(&mut self, cx: &mut Context<Self>) {
        let Some(device) = self.selected_apple_device().cloned() else {
            return;
        };
        if device.kind != AppleDeviceKind::Simulator {
            return;
        }
        let udid = device.udid.to_string();
        cx.background_spawn(async move { apple::shutdown_simulator(&udid).await })
            .detach_and_log_err(cx);
    }

    pub(super) fn start_emulator(&mut self, name: SharedString, cx: &mut Context<Self>) {
        let env = toolchain::build_env(self.toolchain_status.as_ref());
        let name = name.to_string();
        cx.background_spawn(async move { emulator::launch_avd(&name, &env) })
            .detach_and_log_err(cx);
    }

    /// Create an Android phone, tablet, or foldable AVD entirely within Lathe (no Android
    /// Studio). The SDK download runs in a terminal tab, and the new AVD
    /// appears in the Android dropdown once the tracker next polls.
    pub(super) fn create_avd(
        &mut self,
        profile: emulator::AvdProfile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(sdkmanager), Some(avdmanager), Some(sdk)) = (
            emulator::sdkmanager_path(),
            emulator::avdmanager_path(),
            toolchain::sdk_dir(),
        ) else {
            log::warn!(
                "mobile_dev: Android SDK command-line tools not found; install the Android \
                 toolchain first"
            );
            return;
        };
        let image = emulator::default_system_image();
        let name = profile.avd_name();
        let device_id = profile.device_id();
        let (cmdline_tools_package, avdmanager) = match profile.cmdline_tools_version() {
            Some(version) => (
                format!(" 'cmdline-tools;{version}'"),
                sdk.join(format!(
                    "cmdline-tools/{version}/bin/{}",
                    toolchain::tool_script("avdmanager")
                )),
            ),
            None => (String::new(), avdmanager),
        };
        let sdkmanager = shell_quote(&sdkmanager.to_string_lossy());
        let avdmanager = shell_quote(&avdmanager.to_string_lossy());
        // Accept licenses, install the emulator + system image, then create the
        // AVD, answering avdmanager's hardware-profile prompt with the default.
        let command = format!(
            "yes | {sdkmanager} --licenses >/dev/null 2>&1; \
             {sdkmanager} 'emulator' '{image}'{cmdline_tools_package} && \
             echo no | {avdmanager} create avd -n '{name}' -k '{image}' -d {device_id} --force"
        );
        self.run_shell_in_terminal(
            format!("Create AVD ({})", profile.label()),
            command,
            sdk,
            true,
            window,
            cx,
        );
    }

    pub(super) fn apply_device_poll(&mut self, result: Result<Vec<AdbDevice>>) {
        match result {
            Ok(devices) => {
                self.device_state.devices = devices;
                self.device_state.error = None;
                self.device_state.loaded = true;
                self.reconcile_selection();
            }
            Err(err) => {
                self.device_state.error = Some(SharedString::from(format!("{err:#}")));
                self.device_state.loaded = true;
            }
        }
    }

    pub(super) fn apply_apple_device_poll(&mut self, result: Result<Vec<AppleDevice>>) {
        match result {
            Ok(devices) => {
                self.apple_device_state.devices = devices;
                self.apple_device_state.error = None;
                self.apple_device_state.loaded = true;
                self.reconcile_selection();
            }
            Err(err) => {
                self.apple_device_state.error = Some(SharedString::from(format!("{err:#}")));
                self.apple_device_state.loaded = true;
            }
        }
    }

    pub(super) fn selected_platform(&self) -> MobilePlatform {
        self.selected_device
            .as_ref()
            .map(|device| device.platform)
            .unwrap_or(MobilePlatform::Android)
    }

    pub(super) fn selected_android_device(&self) -> Option<&AdbDevice> {
        let selected = self.selected_device.as_ref()?;
        if selected.platform != MobilePlatform::Android {
            return None;
        }
        self.device_state
            .devices
            .iter()
            .find(|d| d.serial == selected.id)
    }

    pub(super) fn selected_apple_device(&self) -> Option<&AppleDevice> {
        let selected = self.selected_device.as_ref()?;
        if selected.platform != MobilePlatform::Ios {
            return None;
        }
        self.apple_device_state
            .devices
            .iter()
            .find(|d| d.udid == selected.id)
    }

    fn reconcile_selection(&mut self) {
        if let Some(selected) = self.selected_device.as_ref()
            && !self.device_exists(selected)
        {
            self.selected_device = None;
        }
        if self.selected_device.is_none() {
            self.selected_device = self.default_selection();
        }
    }

    fn device_exists(&self, selected: &SelectedDevice) -> bool {
        match selected.platform {
            MobilePlatform::Android => self
                .device_state
                .devices
                .iter()
                .any(|d| d.serial == selected.id),
            MobilePlatform::Ios => self
                .apple_device_state
                .devices
                .iter()
                .any(|d| d.udid == selected.id),
        }
    }

    /// Prefer targets that are running right now (online Android device,
    /// booted simulator, connected iPhone) over ones that merely exist.
    fn default_selection(&self) -> Option<SelectedDevice> {
        let android = |device: &AdbDevice| SelectedDevice {
            platform: MobilePlatform::Android,
            id: device.serial.clone(),
        };
        let apple = |device: &AppleDevice| SelectedDevice {
            platform: MobilePlatform::Ios,
            id: device.udid.clone(),
        };
        self.device_state
            .devices
            .iter()
            .find(|d| d.is_usable())
            .map(android)
            .or_else(|| {
                self.apple_device_state
                    .devices
                    .iter()
                    .find(|d| {
                        matches!(
                            d.state,
                            AppleDeviceState::Booted | AppleDeviceState::Connected
                        )
                    })
                    .map(apple)
            })
            .or_else(|| self.device_state.devices.first().map(android))
            .or_else(|| self.apple_device_state.devices.first().map(apple))
    }

    pub(super) fn select_device(&mut self, device: SelectedDevice, cx: &mut Context<Self>) {
        self.selected_device = Some(device);
        cx.notify();
    }

    pub(super) fn cycle_selected_device(&mut self, cx: &mut Context<Self>) {
        let all: Vec<SelectedDevice> = self
            .device_state
            .devices
            .iter()
            .map(|d| SelectedDevice {
                platform: MobilePlatform::Android,
                id: d.serial.clone(),
            })
            .chain(
                self.apple_device_state
                    .devices
                    .iter()
                    .map(|d| SelectedDevice {
                        platform: MobilePlatform::Ios,
                        id: d.udid.clone(),
                    }),
            )
            .collect();
        if all.is_empty() {
            return;
        }
        let next_index = match self
            .selected_device
            .as_ref()
            .and_then(|selected| all.iter().position(|d| d == selected))
        {
            Some(index) => (index + 1) % all.len(),
            None => 0,
        };
        self.selected_device = all.into_iter().nth(next_index);
        cx.notify();
    }
}
