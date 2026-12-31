mod color_editor;
mod color_list;

use std::collections::HashMap;
use std::mem;
use std::sync::Arc;
use std::time::Duration;

use fs::Fs;
use gpui::{
    App, Entity, EventEmitter, FocusHandle, Focusable, Hsla, SharedString, Subscription, Task,
    Window, actions, px,
};
use settings::Settings as _;
use theme::{ActiveTheme, ColorCategory, CustomizableColor, GlobalTheme, Theme, ThemeRegistry};
use theme_settings::{ThemeSettings, ThemeStyleContent};
use ui::prelude::*;
use ui::{Label, LabelCommon, LabelSize};
use ui_input::{ErasedEditorEvent, InputField};
use util::ResultExt as _;
use zed_actions::search::FocusSearch;

use crate::{Item, Workspace};

/// Slider drags produce a stream of edits, so saving waits for a pause rather
/// than rewriting settings.json on every step.
const SAVE_DEBOUNCE: Duration = Duration::from_millis(300);

actions!(
    theme_customizer,
    [
        /// Opens the theme color customizer.
        OpenThemeCustomizer
    ]
);

pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace.register_action(|workspace, _: &OpenThemeCustomizer, window, cx| {
            telemetry::lathe_feature_used(telemetry::LatheFeature::ThemeCustomizer);
            let fs = workspace.app_state().fs.clone();
            let customizer = cx.new(|cx| ThemeCustomizer::new(fs, window, cx));
            workspace.add_item_to_active_pane(Box::new(customizer), None, true, window, cx)
        });
    })
    .detach();
}

struct ThemeCustomizer {
    focus_handle: FocusHandle,
    fs: Arc<dyn Fs>,
    /// The active theme as registered, before `theme_overrides` are applied.
    base_theme: Arc<Theme>,
    /// Colors saved in `theme_overrides`, plus edits that aren't saved yet.
    color_overrides: HashMap<CustomizableColor, Hsla>,
    /// Edits waiting to be saved; `None` removes the saved override.
    unsaved_changes: HashMap<CustomizableColor, Option<Hsla>>,
    save_task: Option<Task<()>>,
    selected_field: Option<CustomizableColor>,
    active_category: Option<ColorCategory>,
    show_lathe_only: bool,
    search_input: Entity<InputField>,
    search_query: String,
    _theme_subscription: Subscription,
    _search_subscription: Subscription,
}

impl ThemeCustomizer {
    fn new(fs: Arc<dyn Fs>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.on_release(|this, cx| this.save(cx)).detach();
        let search_input = cx.new(|cx| {
            InputField::new(window, cx, "Search colors by name or key")
                .start_icon(IconName::MagnifyingGlass)
        });
        let search_subscription = {
            let this = cx.weak_entity();
            let editor = search_input.read(cx).editor().clone();
            editor.subscribe(
                Box::new(move |event, _window, cx| {
                    if matches!(event, ErasedEditorEvent::BufferEdited) {
                        this.update(cx, |this, cx| this.search_query_changed(cx))
                            .log_err();
                    }
                }),
                window,
                cx,
            )
        };
        let mut this = Self {
            focus_handle: cx.focus_handle(),
            fs,
            base_theme: registered_theme(cx),
            color_overrides: HashMap::new(),
            unsaved_changes: HashMap::new(),
            save_task: None,
            selected_field: None,
            active_category: None,
            show_lathe_only: false,
            search_input,
            search_query: String::new(),
            _theme_subscription: cx.observe_global::<GlobalTheme>(Self::sync_with_theme),
            _search_subscription: search_subscription,
        };
        this.load_saved_overrides(cx);
        this
    }

    /// Runs whenever the global theme changes, which covers switching themes
    /// and reloading after settings.json changes.
    fn sync_with_theme(&mut self, cx: &mut Context<Self>) {
        if cx.theme().name != self.base_theme.name {
            self.save(cx);
            self.base_theme = registered_theme(cx);
            self.selected_field = None;
        }
        self.load_saved_overrides(cx);
    }

    fn load_saved_overrides(&mut self, cx: &mut Context<Self>) {
        let mut color_overrides: HashMap<_, _> = ThemeSettings::get_global(cx)
            .theme_overrides
            .get(self.base_theme.name.as_ref())
            .map(|overrides| {
                theme_settings::customizable_color_overrides(overrides, &self.base_theme.styles)
            })
            .unwrap_or_default()
            .into_iter()
            .collect();
        for (&field, &color) in &self.unsaved_changes {
            match color {
                Some(color) => color_overrides.insert(field, color),
                None => color_overrides.remove(&field),
            };
        }
        self.color_overrides = color_overrides;
        cx.notify();
    }

    fn current_color(&self, field: CustomizableColor) -> Hsla {
        self.color_overrides
            .get(&field)
            .copied()
            .unwrap_or_else(|| self.base_theme.styles.customizable_color(field))
    }

    fn set_color(&mut self, field: CustomizableColor, color: Hsla, cx: &mut Context<Self>) {
        self.color_overrides.insert(field, color);
        self.unsaved_changes.insert(field, Some(color));
        self.apply_unsaved_changes(cx);
        self.save_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_DEBOUNCE).await;
            this.update(cx, |this, cx| this.save(cx)).log_err();
        }));
    }

    fn reset_color(&mut self, field: CustomizableColor, cx: &mut Context<Self>) {
        self.color_overrides.remove(&field);
        self.unsaved_changes.insert(field, None);
        self.apply_unsaved_changes(cx);
        self.save(cx);
    }

    fn reset_all(&mut self, cx: &mut Context<Self>) {
        self.unsaved_changes
            .extend(self.color_overrides.drain().map(|(field, _)| (field, None)));
        self.apply_unsaved_changes(cx);
        self.save(cx);
    }

    /// Previews edits right away. Saving them triggers a theme reload from
    /// settings, which ends up with the same colors.
    fn apply_unsaved_changes(&self, cx: &mut Context<Self>) {
        let mut theme = (**cx.theme()).clone();
        for (&field, &color) in &self.unsaved_changes {
            let color = color.unwrap_or_else(|| self.base_theme.styles.customizable_color(field));
            theme.styles.set_customizable_color(field, color);
        }
        GlobalTheme::update_theme(cx, Arc::new(theme));
        cx.refresh_windows();
        cx.notify();
    }

    fn save(&mut self, cx: &App) {
        self.save_task = None;
        if self.unsaved_changes.is_empty() {
            return;
        }
        let changes = mem::take(&mut self.unsaved_changes);
        let theme = self.base_theme.clone();
        settings::update_settings_file(self.fs.clone(), cx, move |settings, _| {
            let theme_name = theme.name.to_string();
            let theme_overrides = &mut settings.theme.theme_overrides;
            let overrides = theme_overrides.entry(theme_name.clone()).or_default();
            for (field, color) in changes {
                theme_settings::set_customizable_color_override(
                    overrides,
                    field,
                    color,
                    &theme.styles,
                )
                .log_err();
            }
            if *overrides == ThemeStyleContent::default() {
                theme_overrides.remove(&theme_name);
            }
        });
    }

    fn search_query_changed(&mut self, cx: &mut Context<Self>) {
        self.search_query = self.search_input.read(cx).text(cx);
        // Search spans every category, so a highlighted category pill would
        // misdescribe the list.
        if !self.search_query.trim().is_empty() {
            self.active_category = None;
        }
        cx.notify();
    }

    fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.search_query.is_empty() {
            let editor = self.search_input.read(cx).editor().clone();
            editor.clear(window, cx);
        }
    }

    fn focus_search(&mut self, _: &FocusSearch, window: &mut Window, cx: &mut Context<Self>) {
        let editor = self.search_input.read(cx).editor().clone();
        editor.focus_handle(cx).focus(window, cx);
        editor.select_all(window, cx);
    }

    /// Escape clears the query first, then leaves the search field.
    fn cancel(&mut self, _: &menu::Cancel, window: &mut Window, cx: &mut Context<Self>) {
        if !self.search_query.is_empty() {
            self.clear_search(window, cx);
        } else if self
            .search_input
            .read(cx)
            .focus_handle(cx)
            .contains_focused(window, cx)
        {
            self.focus_handle.focus(window, cx);
        } else {
            cx.propagate();
        }
    }
}

fn registered_theme(cx: &App) -> Arc<Theme> {
    let active_theme = cx.theme().clone();
    ThemeRegistry::global(cx)
        .get(&active_theme.name)
        .log_err()
        .unwrap_or(active_theme)
}

fn color_swatch(
    color: Hsla,
    size: gpui::Pixels,
    cx: &Context<ThemeCustomizer>,
) -> impl IntoElement {
    div()
        .size(size)
        .rounded_sm()
        .border_1()
        .border_color(cx.theme().colors().border)
        .bg(gpui::rgb(0xcccccc))
        .child(div().size_full().rounded_sm().bg(color))
}

impl EventEmitter<()> for ThemeCustomizer {}

impl Focusable for ThemeCustomizer {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Item for ThemeCustomizer {
    type Event = ();

    fn to_item_events(_: &Self::Event, _: &mut dyn FnMut(crate::item::ItemEvent)) {}

    fn tab_content_text(&self, _detail: usize, _cx: &App) -> SharedString {
        "Theme Customizer".into()
    }

    fn tab_icon(&self, _window: &Window, _cx: &App) -> Option<Icon> {
        Some(Icon::new(IconName::Sliders))
    }

    fn telemetry_event_text(&self) -> Option<&'static str> {
        None
    }

    fn can_split(&self) -> bool {
        true
    }

    fn clone_on_split(
        &self,
        _workspace_id: Option<crate::WorkspaceId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Option<Entity<Self>>>
    where
        Self: Sized,
    {
        let fs = self.fs.clone();
        Task::ready(Some(cx.new(|cx| Self::new(fs, window, cx))))
    }
}

impl Render for ThemeCustomizer {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .size_full()
            .key_context("ThemeCustomizer")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::focus_search))
            .on_action(cx.listener(Self::cancel))
            .bg(cx.theme().colors().editor_background)
            .text_color(cx.theme().colors().text)
            .child(
                // Left panel: color list
                v_flex()
                    .w(px(340.0))
                    .h_full()
                    .border_r_1()
                    .border_color(cx.theme().colors().border)
                    .flex_shrink_0()
                    .child(
                        h_flex()
                            .px_2()
                            .py_1()
                            .border_b_1()
                            .border_color(cx.theme().colors().border)
                            .child(Label::new("Theme Colors").size(LabelSize::Default)),
                    )
                    .child(self.render_search(cx))
                    .child(self.render_category_tabs(cx))
                    .child(self.render_color_list(cx)),
            )
            .child(
                // Right panel: color editor
                v_flex()
                    .flex_grow(1.0)
                    .h_full()
                    .child(
                        h_flex()
                            .px_2()
                            .py_1()
                            .border_b_1()
                            .border_color(cx.theme().colors().border)
                            .child(
                                Label::new(
                                    self.selected_field
                                        .map(|f| f.display_name(&self.base_theme.styles))
                                        .unwrap_or_else(|| "No selection".to_string()),
                                )
                                .size(LabelSize::Default)
                                .color(
                                    if self.selected_field.is_some() {
                                        Color::Default
                                    } else {
                                        Color::Muted
                                    },
                                ),
                            ),
                    )
                    .child(self.render_color_editor(cx)),
            )
    }
}
