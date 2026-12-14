//! Streaming logcat and iOS device logs into the panel.

use super::*;

impl MobileDevPanel {
    /// Start streaming the selected device's log. Dispatches on the selected
    /// device's platform; resets any previous tail.
    pub fn start_logcat(&mut self, cx: &mut Context<Self>) {
        match self.selected_platform() {
            MobilePlatform::Android => self.start_android_logcat(cx),
            MobilePlatform::Ios => self.start_ios_log_stream(cx),
        }
    }

    /// Start streaming logcat for the active project's package on the
    /// selected device. Bails (with a warning) if the project, device, or
    /// package isn't known yet.
    fn start_android_logcat(&mut self, cx: &mut Context<Self>) {
        let Some(project) = self.mobile_project.clone() else {
            log::warn!("mobile_dev: cannot start logcat without a detected mobile project");
            return;
        };
        let Some(package) = project.android_package else {
            log::warn!("mobile_dev: cannot start logcat; no Android application id detected");
            return;
        };
        let Some(device) = self
            .selected_android_device()
            .filter(|d| d.is_usable())
            .cloned()
        else {
            log::warn!("mobile_dev: cannot start logcat; no online device selected");
            return;
        };

        let serial = device.serial.clone();
        let package_owned = package.clone();

        let forwarder = cx.spawn(async move |this, cx| {
            let pid = adb::pid_of(&serial, &package_owned).await.ok().flatten();
            let stream = adb::logcat(&serial, pid);
            this.update(cx, |panel, cx| {
                if let Some(state) = panel.logcat_state.as_mut() {
                    state.pid = pid;
                    state.error = None;
                }
                cx.notify();
            })
            .ok();

            pin_mut!(stream);
            while let Some(item) = stream.next().await {
                let Ok(_) = this.update(cx, |panel, cx| {
                    panel.push_log_item(item);
                    cx.notify();
                }) else {
                    break;
                };
            }
        });

        self.logcat_state = Some(LogcatUiState {
            platform: MobilePlatform::Android,
            device_label: device.serial,
            target: SharedString::from(package),
            pid: None,
            lines: VecDeque::new(),
            error: None,
            _forwarder: forwarder,
        });
        cx.notify();
    }

    /// Start streaming the unified log of the selected iOS simulator,
    /// filtered to the project's process. Physical iOS devices are not
    /// supported (CoreDevice has no stable log-streaming CLI).
    fn start_ios_log_stream(&mut self, cx: &mut Context<Self>) {
        let Some(project) = self.mobile_project.clone() else {
            log::warn!("mobile_dev: cannot stream logs without a detected mobile project");
            return;
        };
        let Some(device) = self.selected_apple_device().cloned() else {
            log::warn!("mobile_dev: cannot stream logs; no iOS device selected");
            return;
        };
        if device.kind != AppleDeviceKind::Simulator {
            log::warn!("mobile_dev: log streaming is only supported for iOS simulators");
            return;
        }
        if device.state != AppleDeviceState::Booted {
            log::warn!("mobile_dev: cannot stream logs; the selected simulator is not booted");
            return;
        }

        let udid = device.udid.clone();
        let process_hint = project.display_name.clone();

        let forwarder = cx.spawn(async move |this, cx| {
            let stream = apple::log_stream(&udid, Some(&process_hint));
            pin_mut!(stream);
            while let Some(item) = stream.next().await {
                let Ok(_) = this.update(cx, |panel, cx| {
                    panel.push_log_item(item);
                    cx.notify();
                }) else {
                    break;
                };
            }
        });

        self.logcat_state = Some(LogcatUiState {
            platform: MobilePlatform::Ios,
            device_label: device.name,
            target: SharedString::from(project.display_name),
            pid: None,
            lines: VecDeque::new(),
            error: None,
            _forwarder: forwarder,
        });
        cx.notify();
    }

    fn push_log_item(&mut self, item: Result<String>) {
        let Some(state) = self.logcat_state.as_mut() else {
            return;
        };
        match item {
            Ok(line) => {
                state.lines.push_back(SharedString::from(line));
                if state.lines.len() > LOGCAT_LINE_CAP {
                    state.lines.pop_front();
                }
            }
            Err(err) => {
                state.error = Some(SharedString::from(format!("{err:#}")));
            }
        }
    }
}
