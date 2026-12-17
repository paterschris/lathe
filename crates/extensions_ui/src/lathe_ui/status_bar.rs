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
    let views = cx
        .try_global::<GlobalExtensionViews>()
        .map(|views| views.0.clone());
    let item = cx.new(|cx| ExtensionStatusBarItem::new(status_texts, views, window, cx));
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
    /// The extensions currently loaded, once known. Windows that aren't
    /// active keep their own copies of entries, and drop those of
    /// extensions that are no longer loaded.
    pub(super) loaded: Option<HashSet<Arc<str>>>,
}

pub(super) struct GlobalExtensionStatusTexts(pub(super) Entity<ExtensionStatusTexts>);

impl Global for GlobalExtensionStatusTexts {}

/// One window's status bar slot for extensions. The entries are shared by
/// every window, and extensions with panels set them for the active window's
/// folders, so, like panels, a window that isn't active keeps showing what it
/// showed when it last was.
pub(super) struct ExtensionStatusBarItem {
    status_texts: Entity<ExtensionStatusTexts>,
    views: Option<Entity<ExtensionViews>>,
    /// What this window showed while it was last active; none until it has
    /// been. Kept apart from "showed nothing", which an inactive window keeps
    /// showing too.
    last_active: Option<BTreeMap<Arc<str>, StatusEntry>>,
    _subscriptions: Vec<Subscription>,
}

impl ExtensionStatusBarItem {
    fn new(
        status_texts: Entity<ExtensionStatusTexts>,
        views: Option<Entity<ExtensionViews>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut subscriptions = vec![
            cx.observe(&status_texts, |_, _, cx| cx.notify()),
            cx.observe_window_activation(window, |_, _, cx| cx.notify()),
        ];
        // A window redraw finishing means its entries are current again.
        if let Some(views) = &views {
            subscriptions.push(cx.observe(views, |_, _, cx| cx.notify()));
        }
        Self {
            status_texts,
            views,
            last_active: None,
            _subscriptions: subscriptions,
        }
    }
}

/// The entries a window shows. While it's active: the current ones, except
/// that an extension still redrawing for this window (just switched to)
/// keeps its entry from when the window was last active. While it isn't
/// active: what it last showed (even if that was nothing), or the current
/// entries if it has never been active. Entries of extensions that are no
/// longer loaded are left out either way. Returns the entries to show and
/// whether they are what the window shows while active.
pub(super) fn status_entries_to_show(
    current: &BTreeMap<Arc<str>, StatusEntry>,
    last_active: Option<&BTreeMap<Arc<str>, StatusEntry>>,
    window_active: bool,
    awaiting_redraw: impl Fn(&str) -> bool,
    is_loaded: impl Fn(&str) -> bool,
) -> (BTreeMap<Arc<str>, StatusEntry>, bool) {
    let keep = |entries: &BTreeMap<Arc<str>, StatusEntry>, wanted: &dyn Fn(&str) -> bool| {
        entries
            .iter()
            .filter(|(extension_id, _)| is_loaded(extension_id) && wanted(extension_id))
            .map(|(extension_id, entry)| (extension_id.clone(), entry.clone()))
            .collect::<BTreeMap<_, _>>()
    };
    if !window_active {
        return (keep(last_active.unwrap_or(current), &|_| true), false);
    }
    let mut shown = keep(current, &|extension_id| !awaiting_redraw(extension_id));
    if let Some(last_active) = last_active {
        shown.extend(keep(last_active, &|extension_id| {
            awaiting_redraw(extension_id)
        }));
    }
    (shown, true)
}

impl Render for ExtensionStatusBarItem {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let views = self.views.as_ref().map(|views| views.read(cx));
        let status_texts = self.status_texts.read(cx);
        let (shown, active) = status_entries_to_show(
            &status_texts.texts,
            self.last_active.as_ref(),
            window.is_window_active(),
            |extension_id| views.is_some_and(|views| views.awaiting_window_redraw(extension_id)),
            |extension_id| {
                status_texts
                    .loaded
                    .as_ref()
                    .is_none_or(|loaded| loaded.contains(extension_id))
            },
        );
        if active {
            self.last_active = Some(shown.clone());
        }
        h_flex().gap_2().children(
            shown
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

#[cfg(test)]
mod tests {
    use super::*;

    fn text(value: &str) -> StatusEntry {
        StatusEntry::Text {
            text: value.to_string().into(),
            tooltip: None,
        }
    }

    fn entries(pairs: &[(&str, &str)]) -> BTreeMap<Arc<str>, StatusEntry> {
        pairs
            .iter()
            .map(|(extension_id, value)| (Arc::from(*extension_id), text(value)))
            .collect()
    }

    #[test]
    fn test_status_entries_follow_the_active_window() {
        let current = entries(&[("actions", "backend run"), ("word-count", "12 words")]);
        let last = entries(&[("actions", "lathe run"), ("word-count", "9 words")]);
        let loaded = |_: &str| true;

        // Active and settled: the current entries.
        let (shown, active) =
            status_entries_to_show(&current, Some(&last), true, |_| false, loaded);
        assert!(active);
        assert_eq!(shown, current);

        // Inactive: this window's own entries, not another window's.
        let (shown, active) =
            status_entries_to_show(&current, Some(&last), false, |_| false, loaded);
        assert!(!active);
        assert_eq!(shown, last);

        // Just activated, one extension still redrawing for this window: it
        // keeps this window's entry; the rest are current.
        let (shown, _) = status_entries_to_show(
            &current,
            Some(&last),
            true,
            |extension_id| extension_id == "actions",
            loaded,
        );
        assert_eq!(
            shown,
            entries(&[("actions", "lathe run"), ("word-count", "12 words")])
        );

        // Never active yet: the current entries rather than nothing.
        let (shown, _) = status_entries_to_show(&current, None, false, |_| false, loaded);
        assert_eq!(shown, current);

        // An entry cleared while active disappears.
        let cleared = entries(&[("word-count", "12 words")]);
        let (shown, _) = status_entries_to_show(&cleared, Some(&last), true, |_| false, loaded);
        assert_eq!(shown, cleared);
    }

    #[test]
    fn test_window_that_showed_nothing_keeps_showing_nothing() {
        // Say the window's folder has no repository, so the extension
        // cleared its item while the window was active.
        let showed_nothing = BTreeMap::new();
        let current = entries(&[("actions", "backend run")]);
        let (shown, active) =
            status_entries_to_show(&current, Some(&showed_nothing), false, |_| false, |_| true);
        assert!(!active);
        assert!(
            shown.is_empty(),
            "another window's item leaked in: {shown:?}"
        );
    }

    #[test]
    fn test_unloaded_extensions_leave_every_window() {
        let current = entries(&[("word-count", "12 words")]);
        let last = entries(&[("actions", "lathe run"), ("word-count", "9 words")]);
        let loaded = |extension_id: &str| extension_id != "actions";
        let (shown, _) = status_entries_to_show(&current, Some(&last), false, |_| false, loaded);
        assert_eq!(shown, entries(&[("word-count", "9 words")]));
        let (shown, _) = status_entries_to_show(&current, Some(&last), true, |_| true, loaded);
        assert_eq!(shown, entries(&[("word-count", "9 words")]));
    }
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
