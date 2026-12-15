use super::*;

/// Adds the extension status bar item to a workspace's status bar.
pub fn add_status_item(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(status_texts) = cx
        .try_global::<GlobalExtensionStatusTexts>()
        .map(|global| global.0.clone())
    else {
        return;
    };
    let item = cx.new(|cx| ExtensionStatusBarItem::new(status_texts, cx));
    workspace.status_bar().update(cx, |status_bar, cx| {
        status_bar.add_right_item(item, window, cx);
    });
}

/// What an extension shows in its status bar slot: plain text from 0.1's
/// `set-status-text`, or 0.2's clickable status item. Setting one replaces
/// the other.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum StatusEntry {
    Text {
        text: SharedString,
        tooltip: Option<SharedString>,
    },
    Item(LatheStatusItem),
}

#[derive(Default)]
pub struct ExtensionStatusTexts {
    pub(super) texts: BTreeMap<Arc<str>, StatusEntry>,
}

pub(super) struct GlobalExtensionStatusTexts(pub(super) Entity<ExtensionStatusTexts>);

impl Global for GlobalExtensionStatusTexts {}

pub(super) struct ExtensionStatusBarItem {
    status_texts: Entity<ExtensionStatusTexts>,
    _subscription: Subscription,
}

impl ExtensionStatusBarItem {
    fn new(status_texts: Entity<ExtensionStatusTexts>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe(&status_texts, |_, _, cx| cx.notify());
        Self {
            status_texts,
            _subscription: subscription,
        }
    }
}

impl Render for ExtensionStatusBarItem {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex().gap_2().children(
            self.status_texts
                .read(cx)
                .texts
                .iter()
                .map(|(extension_id, entry)| render_status_entry(extension_id, entry)),
        )
    }
}

pub(super) fn render_status_entry(extension_id: &Arc<str>, entry: &StatusEntry) -> AnyElement {
    let id = SharedString::from(format!("extension-status-{extension_id}"));
    match entry {
        StatusEntry::Text { text, tooltip } => {
            let tooltip = tooltip
                .clone()
                .unwrap_or_else(|| extension_id.to_string().into());
            div()
                .id(id)
                .child(Label::new(text.clone()).size(LabelSize::Small))
                .tooltip(Tooltip::text(tooltip))
                .into_any_element()
        }
        StatusEntry::Item(item) => {
            let tooltip: SharedString = item
                .tooltip
                .as_deref()
                .unwrap_or(extension_id.as_ref())
                .to_string()
                .into();
            let color = crate::lathe_view_renderer::tone_color(item.tone);
            let mut button = Button::new(id, item.label.to_string())
                .label_size(LabelSize::Small)
                .color(color)
                .tooltip(Tooltip::text(tooltip))
                .on_click({
                    let extension_id = extension_id.clone();
                    move |_, window, cx| {
                        send_surface_event(
                            extension_id.clone(),
                            LatheSurfaceEvent::StatusItemClicked,
                            Some(window.window_handle()),
                            cx,
                        )
                    }
                });
            if let Some(icon) = item
                .icon
                .as_deref()
                .and_then(crate::lathe_view_renderer::icon_name)
            {
                button = button.start_icon(Icon::new(icon).size(IconSize::Small).color(color));
            }
            button.into_any_element()
        }
    }
}

/// Sends a surface event to an extension, logging failures.
pub(super) fn send_surface_event(
    extension_id: Arc<str>,
    event: LatheSurfaceEvent,
    window: Option<gpui::AnyWindowHandle>,
    cx: &mut App,
) {
    let Some(store) = ExtensionStore::try_global(cx) else {
        return;
    };
    let task = store.update(cx, |store, cx| {
        store.dispatch_lathe_surface_event(&extension_id, event, None, window, cx)
    });
    cx.background_spawn(async move { task.await.log_err() })
        .detach();
}

impl StatusItemView for ExtensionStatusBarItem {
    fn set_active_pane_item(
        &mut self,
        _active_pane_item: Option<&dyn ItemHandle>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
    }

    // Each extension decides whether its text shows; uninstalling the extension
    // or the extension clearing its text hides it.
    fn hide_setting(&self, _cx: &App) -> Option<workspace::HideStatusItem> {
        None
    }
}
