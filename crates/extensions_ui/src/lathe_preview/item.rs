use gpui::{
    App, Context, EventEmitter, FocusHandle, Focusable, IntoElement, Render, SharedString, Window,
};
use ui::{Icon, IconName, Label, prelude::*, v_flex};
use workspace::item::{Item, ItemEvent};

use super::{ExtensionPreview, PreviewState};

impl EventEmitter<ItemEvent> for ExtensionPreview {}

impl Focusable for ExtensionPreview {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ExtensionPreview {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = match &self.state {
            PreviewState::Waiting => Label::new(format!(
                "Waiting for the {} extension to load…",
                self.extension_id
            ))
            .color(Color::Muted)
            .into_any_element(),
            PreviewState::Opening => Label::new("Opening preview…")
                .color(Color::Muted)
                .into_any_element(),
            PreviewState::Ready(host) => host.clone().into_any_element(),
            PreviewState::Failed(error) => v_flex()
                .gap_1()
                .child(Label::new("The extension couldn't open this preview.").color(Color::Error))
                .child(Label::new(error.clone()).color(Color::Muted))
                .into_any_element(),
        };
        v_flex()
            .key_context("ExtensionPreview")
            .track_focus(&self.focus_handle)
            .size_full()
            .p_2()
            .bg(cx.theme().colors().editor_background)
            .child(content)
    }
}

impl Item for ExtensionPreview {
    type Event = ItemEvent;

    fn tab_content_text(&self, _detail: usize, _cx: &App) -> SharedString {
        self.title.clone()
    }

    fn tab_icon(&self, _window: &Window, _cx: &App) -> Option<Icon> {
        Some(Icon::new(IconName::Eye))
    }

    fn show_toolbar(&self) -> bool {
        false
    }

    fn to_item_events(event: &Self::Event, f: &mut dyn FnMut(ItemEvent)) {
        f(*event)
    }
}
