use gpui::{AnyElement, Context, Hsla, SharedString, hsla, px};
use theme::{ActiveTheme, CustomizableColor};
use ui::prelude::*;

use super::{ThemeCustomizer, color_swatch};

impl ThemeCustomizer {
    pub(super) fn render_color_editor(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(field) = self.selected_field else {
            return v_flex()
                .flex_grow(1.0)
                .items_center()
                .justify_center()
                .child(
                    Label::new("Select a color to edit")
                        .size(LabelSize::Default)
                        .color(Color::Muted),
                )
                .into_any_element();
        };

        let color = self.current_color(field);
        let is_overridden = self.color_overrides.contains_key(&field);
        let original = self.base_theme.styles.customizable_color(field);

        v_flex()
            .id("color-editor")
            .flex_grow(1.0)
            .p_3()
            .gap_3()
            .overflow_y_scroll()
            // Header
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        Label::new(field.display_name(&self.base_theme.styles))
                            .size(LabelSize::Large),
                    )
                    .child(
                        Label::new(SharedString::from(field.key(&self.base_theme.styles)))
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    ),
            )
            // Preview swatches
            .child(
                h_flex()
                    .gap_3()
                    .child(
                        v_flex()
                            .gap_1()
                            .child(
                                Label::new("Current")
                                    .size(LabelSize::XSmall)
                                    .color(Color::Muted),
                            )
                            .child(color_swatch(color, px(48.0), cx)),
                    )
                    .child(
                        v_flex()
                            .gap_1()
                            .child(
                                Label::new("Original")
                                    .size(LabelSize::XSmall)
                                    .color(Color::Muted),
                            )
                            .child(color_swatch(original, px(48.0), cx)),
                    ),
            )
            // HSLA display
            .child(
                Label::new(format_hsla(color))
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            // Hue slider
            .child(self.render_slider(
                "Hue",
                format!("{:.0}", color.h * 360.0),
                color.h,
                field,
                SliderChannel::Hue,
                cx,
            ))
            // Saturation slider
            .child(self.render_slider(
                "Saturation",
                format!("{:.0}%", color.s * 100.0),
                color.s,
                field,
                SliderChannel::Saturation,
                cx,
            ))
            // Lightness slider
            .child(self.render_slider(
                "Lightness",
                format!("{:.0}%", color.l * 100.0),
                color.l,
                field,
                SliderChannel::Lightness,
                cx,
            ))
            // Alpha slider
            .child(self.render_slider(
                "Alpha",
                format!("{:.0}%", color.a * 100.0),
                color.a,
                field,
                SliderChannel::Alpha,
                cx,
            ))
            // Actions
            .child(
                h_flex()
                    .gap_2()
                    .pt_2()
                    .when(is_overridden, |this| {
                        this.child(
                            Button::new("reset-color", "Reset to Original")
                                .style(ButtonStyle::Filled)
                                .on_click(cx.listener(move |this, _, _window, cx| {
                                    this.reset_color(field, cx);
                                })),
                        )
                    })
                    .when(!self.color_overrides.is_empty(), |this| {
                        this.child(
                            Button::new("reset-all", "Reset All")
                                .style(ButtonStyle::Subtle)
                                .on_click(cx.listener(|this, _, _window, cx| {
                                    this.reset_all(cx);
                                })),
                        )
                    }),
            )
            // Override count
            .when(!self.color_overrides.is_empty(), |this| {
                this.child(
                    Label::new(format!(
                        "{} color{} modified",
                        self.color_overrides.len(),
                        if self.color_overrides.len() == 1 {
                            ""
                        } else {
                            "s"
                        }
                    ))
                    .size(LabelSize::XSmall)
                    .color(Color::Disabled),
                )
            })
            .into_any_element()
    }

    fn render_slider(
        &self,
        label: &str,
        value_text: String,
        value: f32,
        field: CustomizableColor,
        channel: SliderChannel,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let color = self.current_color(field);
        let gradient_stops = channel.gradient_stops(color);

        let step_small = match channel {
            SliderChannel::Hue => 1.0 / 360.0,
            _ => 0.01,
        };

        // Number of clickable segments in the gradient bar
        let segment_count = 50;

        v_flex()
            .gap_1()
            .child(
                h_flex()
                    .justify_between()
                    .child(
                        Label::new(label.to_string())
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .child(
                        Label::new(value_text)
                            .size(LabelSize::XSmall)
                            .color(Color::Disabled),
                    ),
            )
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    // Decrement button
                    .child(
                        IconButton::new(
                            SharedString::from(format!("dec-{label}")),
                            IconName::ChevronLeft,
                        )
                        .size(ButtonSize::Compact)
                        .on_click(cx.listener(
                            move |this, _, _window, cx| {
                                let mut current = this.current_color(field);
                                let val = channel.get_value(current);
                                channel.set_value(&mut current, (val - step_small).clamp(0.0, 1.0));
                                this.set_color(field, current, cx);
                            },
                        )),
                    )
                    // Clickable gradient segments
                    .child(
                        div()
                            .relative()
                            .flex_grow(1.0)
                            .h(px(28.0))
                            .rounded_md()
                            .border_1()
                            .border_color(cx.theme().colors().border)
                            .overflow_hidden()
                            .child(h_flex().size_full().children((0..segment_count).map(|i| {
                                let t = (i as f32 + 0.5) / segment_count as f32;
                                // Interpolate color for this segment from gradient stops
                                let stop_index_f = i as f32 / segment_count as f32
                                    * (gradient_stops.len() - 1) as f32;
                                let stop_low = stop_index_f.floor() as usize;
                                let stop_high = (stop_low + 1).min(gradient_stops.len() - 1);
                                let frac = stop_index_f - stop_low as f32;
                                let bg_color = lerp_hsla(
                                    gradient_stops[stop_low],
                                    gradient_stops[stop_high],
                                    frac,
                                );

                                let is_thumb_here =
                                    (value - t).abs() < (0.5 / segment_count as f32);

                                div()
                                    .id(SharedString::from(format!("seg-{label}-{i}")))
                                    .h_full()
                                    .flex_grow(1.0)
                                    .cursor_pointer()
                                    .bg(bg_color)
                                    .when(is_thumb_here, |this| {
                                        this.child(
                                            div()
                                                .size_full()
                                                .border_l_2()
                                                .border_r_2()
                                                .border_color(gpui::rgb(0xffffff)),
                                        )
                                    })
                                    .on_click(cx.listener(move |this, _, _window, cx| {
                                        let mut current = this.current_color(field);
                                        channel.set_value(&mut current, t);
                                        this.set_color(field, current, cx);
                                    }))
                            }))),
                    )
                    // Increment button
                    .child(
                        IconButton::new(
                            SharedString::from(format!("inc-{label}")),
                            IconName::ChevronRight,
                        )
                        .size(ButtonSize::Compact)
                        .on_click(cx.listener(
                            move |this, _, _window, cx| {
                                let mut current = this.current_color(field);
                                let val = channel.get_value(current);
                                channel.set_value(&mut current, (val + step_small).clamp(0.0, 1.0));
                                this.set_color(field, current, cx);
                            },
                        )),
                    ),
            )
    }
}

#[derive(Clone, Copy)]
enum SliderChannel {
    Hue,
    Saturation,
    Lightness,
    Alpha,
}

impl SliderChannel {
    fn get_value(self, color: Hsla) -> f32 {
        match self {
            Self::Hue => color.h,
            Self::Saturation => color.s,
            Self::Lightness => color.l,
            Self::Alpha => color.a,
        }
    }

    fn set_value(self, color: &mut Hsla, value: f32) {
        match self {
            Self::Hue => color.h = value,
            Self::Saturation => color.s = value,
            Self::Lightness => color.l = value,
            Self::Alpha => color.a = value,
        }
    }

    fn gradient_stops(self, color: Hsla) -> Vec<Hsla> {
        let steps = 12;
        (0..=steps)
            .map(|i| {
                let t = i as f32 / steps as f32;
                match self {
                    Self::Hue => hsla(t, color.s.max(0.5), color.l.clamp(0.3, 0.7), 1.0),
                    Self::Saturation => hsla(color.h, t, color.l, 1.0),
                    Self::Lightness => hsla(color.h, color.s, t, 1.0),
                    Self::Alpha => hsla(color.h, color.s, color.l, t),
                }
            })
            .collect()
    }
}

fn lerp_hsla(a: Hsla, b: Hsla, t: f32) -> Hsla {
    hsla(
        a.h + (b.h - a.h) * t,
        a.s + (b.s - a.s) * t,
        a.l + (b.l - a.l) * t,
        a.a + (b.a - a.a) * t,
    )
}

fn format_hsla(color: Hsla) -> String {
    format!(
        "H:{:.0} S:{:.0}% L:{:.0}% A:{:.0}%",
        color.h * 360.0,
        color.s * 100.0,
        color.l * 100.0,
        color.a * 100.0
    )
}
