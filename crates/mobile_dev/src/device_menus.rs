//! The device section and its Android and Apple device dropdowns.

use super::*;

impl MobileDevPanel {
    pub(super) fn render_devices_section(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut row = h_flex()
            .w_full()
            .gap_4()
            .items_start()
            .child(self.render_android_dropdown(cx));
        if cfg!(target_os = "macos") {
            row = row.child(self.render_apple_dropdown(cx));
        }
        v_flex()
            .w_full()
            .gap_1()
            .px_3()
            .py_2()
            .child(
                Label::new("Devices")
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .child(row)
    }

    /// Android device + emulator picker as a compact dropdown.
    fn render_android_dropdown(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let devices = self.device_state.devices.clone();
        let avds = self.avds.clone();
        let selected = self.selected_device.clone();
        let trigger_label = selected
            .as_ref()
            .filter(|selection| selection.platform == MobilePlatform::Android)
            .and_then(|selection| {
                devices
                    .iter()
                    .find(|device| device.serial == selection.id)
                    .map(|device| device.label())
            })
            .unwrap_or_else(|| SharedString::from("Select device"));
        let panel = cx.entity();
        let menu = PopoverMenu::new("mobile-android-devices")
            .trigger(
                Button::new("mobile-android-devices-trigger", trigger_label)
                    .style(ui::ButtonStyle::Filled)
                    .label_size(LabelSize::Small)
                    .end_icon(
                        ui::Icon::new(IconName::ChevronDown)
                            .size(ui::IconSize::XSmall)
                            .color(Color::Muted),
                    ),
            )
            .menu(move |window, cx| {
                let panel = panel.clone();
                let devices = devices.clone();
                let avds = avds.clone();
                let selected = selected.clone();
                Some(ContextMenu::build(
                    window,
                    cx,
                    move |mut menu, _window, _cx| {
                        if devices.is_empty() {
                            menu = menu.label("No devices connected");
                        }
                        for device in &devices {
                            let selection = SelectedDevice {
                                platform: MobilePlatform::Android,
                                id: device.serial.clone(),
                            };
                            let toggled = selected.as_ref() == Some(&selection);
                            let panel = panel.clone();
                            menu = menu.toggleable_entry(
                                device.label(),
                                toggled,
                                IconPosition::Start,
                                None,
                                move |_window, cx| {
                                    panel.update(cx, |panel, cx| {
                                        panel.select_device(selection.clone(), cx)
                                    });
                                },
                            );
                        }
                        if !avds.is_empty() {
                            menu = menu.separator().header("Emulators");
                            for avd in &avds {
                                let name = avd.clone();
                                let panel = panel.clone();
                                menu =
                                    menu.entry(format!("Start {avd}"), None, move |_window, cx| {
                                        panel.update(cx, |panel, cx| {
                                            panel.start_emulator(name.clone(), cx)
                                        });
                                    });
                            }
                        }
                        let phone_panel = panel.clone();
                        menu = menu.separator().entry(
                            "Create AVD (Phone, Pixel API 35)",
                            None,
                            move |window, cx| {
                                phone_panel.update(cx, |panel, cx| {
                                    panel.create_avd(emulator::AvdProfile::Phone, window, cx)
                                });
                            },
                        );
                        let tablet_panel = panel.clone();
                        menu = menu.entry(
                            "Create AVD (Tablet, Pixel Tablet API 35)",
                            None,
                            move |window, cx| {
                                tablet_panel.update(cx, |panel, cx| {
                                    panel.create_avd(emulator::AvdProfile::Tablet, window, cx)
                                });
                            },
                        );
                        menu = menu.entry(
                            "Create AVD (Foldable, Pixel 9 Pro Fold API 35)",
                            None,
                            move |window, cx| {
                                panel.update(cx, |panel, cx| {
                                    panel.create_avd(emulator::AvdProfile::Foldable, window, cx)
                                });
                            },
                        );
                        menu
                    },
                ))
            });
        let mut column = v_flex().flex_1().gap_1().child(
            Label::new("Android")
                .size(LabelSize::XSmall)
                .color(Color::Muted),
        );
        if let Some(project) = self.mobile_project.as_ref()
            && project.kind == ProjectKind::BareReactNative
            && !project.android_variants.is_empty()
        {
            let options: Vec<SharedString> = project
                .android_variants
                .iter()
                .cloned()
                .map(SharedString::from)
                .collect();
            let selected_variant = self
                .selected_variant
                .clone()
                .or_else(|| options.first().cloned());
            column = column.child(self.render_selection_dropdown(
                "Variant",
                "mobile-variant",
                options,
                selected_variant,
                false,
                cx,
            ));
        }
        column.child(menu)
    }

    /// iOS simulator + device picker as a compact dropdown.
    fn render_apple_dropdown(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let devices = self.apple_device_state.devices.clone();
        let selected = self.selected_device.clone();
        let trigger_label = selected
            .as_ref()
            .filter(|selection| selection.platform == MobilePlatform::Ios)
            .and_then(|selection| {
                devices
                    .iter()
                    .find(|device| device.udid == selection.id)
                    .map(|device| device.label())
            })
            .unwrap_or_else(|| SharedString::from("Select device"));
        let panel = cx.entity();
        let menu = PopoverMenu::new("mobile-apple-devices")
            .trigger(
                Button::new("mobile-apple-devices-trigger", trigger_label)
                    .style(ui::ButtonStyle::Filled)
                    .label_size(LabelSize::Small)
                    .end_icon(
                        ui::Icon::new(IconName::ChevronDown)
                            .size(ui::IconSize::XSmall)
                            .color(Color::Muted),
                    ),
            )
            .menu(move |window, cx| {
                let panel = panel.clone();
                let devices = devices.clone();
                let selected = selected.clone();
                Some(ContextMenu::build(
                    window,
                    cx,
                    move |mut menu, _window, _cx| {
                        if devices.is_empty() {
                            menu = menu.label("No simulators or devices");
                        }
                        for device in &devices {
                            let selection = SelectedDevice {
                                platform: MobilePlatform::Ios,
                                id: device.udid.clone(),
                            };
                            let toggled = selected.as_ref() == Some(&selection);
                            let panel = panel.clone();
                            menu = menu.toggleable_entry(
                                device.label(),
                                toggled,
                                IconPosition::Start,
                                None,
                                move |_window, cx| {
                                    panel.update(cx, |panel, cx| {
                                        panel.select_device(selection.clone(), cx)
                                    });
                                },
                            );
                        }
                        menu
                    },
                ))
            });
        let mut column = v_flex().flex_1().gap_1().child(
            Label::new("iOS")
                .size(LabelSize::XSmall)
                .color(Color::Muted),
        );
        if let Some(project) = self.mobile_project.as_ref()
            && project.kind == ProjectKind::BareReactNative
            && !project.ios_schemes.is_empty()
        {
            let options: Vec<SharedString> = project
                .ios_schemes
                .iter()
                .cloned()
                .map(SharedString::from)
                .collect();
            let selected_scheme = self
                .selected_scheme
                .clone()
                .or_else(|| options.first().cloned());
            column = column.child(self.render_selection_dropdown(
                "Scheme",
                "mobile-scheme",
                options,
                selected_scheme,
                true,
                cx,
            ));
        }
        column.child(menu)
    }
}
