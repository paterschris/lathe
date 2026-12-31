use gpui::{AnyElement, ClickEvent, Context, Hsla, SharedString, Window, px};
use strum::IntoEnumIterator;
use theme::{ActiveTheme, ColorCategory, CustomizableColor, ThemeStyles};
use ui::prelude::*;

use super::{ThemeCustomizer, color_swatch};

#[cfg(test)]
mod tests;

impl ThemeCustomizer {
    fn filtered_fields(&self) -> Vec<CustomizableColor> {
        let filter = ColorFilter {
            lathe_only: self.show_lathe_only,
            category: self.active_category,
            query: &self.search_query,
        };
        let styles = &self.base_theme.styles;
        styles
            .all_customizable_colors()
            .into_iter()
            .filter(|field| filter.matches(*field, styles))
            .collect()
    }

    pub(super) fn render_category_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut row = h_flex()
            .gap_1()
            .px_2()
            .py_1()
            .border_b_1()
            .border_color(cx.theme().colors().border)
            .flex_wrap();

        // "All" tab
        let is_active = self.active_category.is_none() && !self.show_lathe_only;
        row = row.child(Self::category_pill(
            "cat-all",
            "All",
            is_active,
            false,
            cx,
            {
                move |this: &mut Self, _: &ClickEvent, _window, cx: &mut Context<Self>| {
                    this.active_category = None;
                    this.show_lathe_only = false;
                    cx.notify();
                }
            },
        ));

        // "Lathe" tab
        row = row.child(Self::category_pill(
            "cat-lathe",
            "Lathe",
            self.show_lathe_only,
            true,
            cx,
            {
                move |this: &mut Self, _: &ClickEvent, _window, cx: &mut Context<Self>| {
                    this.show_lathe_only = !this.show_lathe_only;
                    if this.show_lathe_only {
                        this.active_category = None;
                    }
                    cx.notify();
                }
            },
        ));

        for category in ColorCategory::iter() {
            if category == ColorCategory::Other {
                continue;
            }
            let is_active = self.active_category == Some(category) && !self.show_lathe_only;
            let label = category.label();
            row = row.child(Self::category_pill(
                SharedString::from(format!("cat-{label}")),
                label,
                is_active,
                false,
                cx,
                move |this: &mut Self, _: &ClickEvent, window, cx: &mut Context<Self>| {
                    if this.active_category == Some(category) {
                        this.active_category = None;
                    } else {
                        // A category only describes the list without a
                        // query, so picking one ends the search.
                        this.clear_search(window, cx);
                        this.active_category = Some(category);
                        this.show_lathe_only = false;
                    }
                    cx.notify();
                },
            ));
        }

        row
    }

    fn category_pill(
        id: impl Into<ElementId>,
        label: &str,
        is_active: bool,
        is_accent: bool,
        cx: &mut Context<Self>,
        on_click: impl Fn(&mut Self, &ClickEvent, &mut Window, &mut Context<Self>) + 'static,
    ) -> impl IntoElement {
        div()
            .id(id.into())
            .px_2()
            .py_0p5()
            .rounded_md()
            .cursor_pointer()
            .when(is_active, |this| {
                this.bg(cx.theme().colors().element_selected)
            })
            .when(!is_active, |this| {
                this.hover(|style| style.bg(cx.theme().colors().element_hover))
            })
            .on_click(cx.listener(on_click))
            .child(
                Label::new(label.to_string())
                    .size(LabelSize::Small)
                    .color(if is_active {
                        Color::Default
                    } else if is_accent {
                        Color::Accent
                    } else {
                        Color::Muted
                    }),
            )
    }

    pub(super) fn render_search(&self, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .px_2()
            .py_1()
            .border_b_1()
            .border_color(cx.theme().colors().border)
            .child(div().flex_1().child(self.search_input.clone()))
    }

    pub(super) fn render_color_list(&self, cx: &mut Context<Self>) -> AnyElement {
        let fields = self.filtered_fields();
        if fields.is_empty() {
            return v_flex()
                .flex_grow(1.0)
                .p_3()
                .child(
                    Label::new("No colors match")
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
                .into_any_element();
        }

        let mut list = v_flex()
            .id("color-list")
            .flex_grow(1.0)
            .overflow_y_scroll()
            .px_1()
            .py_1();

        for field in fields {
            let color = self.current_color(field);
            let is_selected = self.selected_field == Some(field);
            let is_overridden = self.color_overrides.contains_key(&field);
            let is_lathe = field.is_lathe_custom();

            list = list.child(
                div()
                    .id(SharedString::from(format!(
                        "color-{}",
                        field.key(&self.base_theme.styles)
                    )))
                    .w_full()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .when(is_selected, |this| {
                        this.bg(cx.theme().colors().element_selected)
                    })
                    .when(!is_selected, |this| {
                        this.hover(|style| style.bg(cx.theme().colors().element_hover))
                    })
                    .on_click(cx.listener(move |this, _, _window, cx| {
                        this.selected_field = Some(field);
                        cx.notify();
                    }))
                    .child(color_swatch(color, px(20.0), cx))
                    .child(
                        v_flex()
                            .flex_grow(1.0)
                            .child(
                                h_flex()
                                    .gap_1()
                                    .child(
                                        Label::new(field.display_name(&self.base_theme.styles))
                                            .size(LabelSize::Small)
                                            .color(if is_selected {
                                                Color::Default
                                            } else {
                                                Color::Muted
                                            }),
                                    )
                                    .when(is_lathe, |this| {
                                        this.child(
                                            Label::new("lathe")
                                                .size(LabelSize::XSmall)
                                                .color(Color::Accent),
                                        )
                                    })
                                    .when(is_overridden, |this| {
                                        this.child(
                                            Label::new("modified")
                                                .size(LabelSize::XSmall)
                                                .color(Color::Warning),
                                        )
                                    }),
                            )
                            .child(
                                Label::new(format_hsla_short(color))
                                    .size(LabelSize::XSmall)
                                    .color(Color::Disabled),
                            ),
                    ),
            );
        }

        list.into_any_element()
    }
}

/// What the color list shows. Each part narrows it further: Lathe-only and the
/// query combine, and a category is only set when there is no query.
struct ColorFilter<'a> {
    lathe_only: bool,
    category: Option<ColorCategory>,
    query: &'a str,
}

impl ColorFilter<'_> {
    fn matches(&self, field: CustomizableColor, styles: &ThemeStyles) -> bool {
        if self.lathe_only && !field.is_lathe_custom() {
            return false;
        }
        if self
            .category
            .is_some_and(|category| field.category() != category)
        {
            return false;
        }
        let query = self.query.trim();
        if query.is_empty() {
            return true;
        }
        // Keys are matched too, so a key copied out of settings.json finds
        // its color.
        let query = query.to_lowercase();
        field.display_name(styles).to_lowercase().contains(&query)
            || field.key(styles).to_lowercase().contains(&query)
    }
}

fn format_hsla_short(color: Hsla) -> String {
    format!(
        "{:.0} {:.0}% {:.0}% {:.0}%",
        color.h * 360.0,
        color.s * 100.0,
        color.l * 100.0,
        color.a * 100.0
    )
}
