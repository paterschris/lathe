//! Draws extension views with Lathe's own components, so they follow the
//! theme. Views arrive validated (see `extension_host::wasm_host::lathe_views`),
//! so this walks them without bounds or cycle checks.
//!
//! [`ExtensionViewHost`] is the entity a surface (panel, preview, status bar)
//! embeds to show one view. It owns the state a view can't carry itself: the
//! editors behind text inputs and the focus handles for keyboard navigation.
//!
//! File previews (`lathe_preview`) embed it; panels will too.

mod images;
mod inputs;
mod menus;
mod render_node;
mod virtual_list;

use std::str::FromStr as _;
use std::sync::Arc;
use std::time::Duration;

use collections::{HashMap, HashSet};
use editor::{Editor, EditorEvent};
use extension_host::ExtensionStore;
use extension_host::wasm_host::lathe_views::{
    Disclosure, LatheView, MenuEntry, NodeKind, ROWS_PER_REQUEST, SelectOption, TextStyle, Tone,
    ViewEvent, ViewImage,
};
use gpui::{
    AnyElement, AnyWindowHandle, App, Context, Entity, FocusHandle, Focusable, IntoElement,
    ParentElement, Render, SharedString, Styled, Subscription, Task, UniformListScrollHandle,
    Window, div, px, uniform_list,
};
use markdown::{Markdown, MarkdownElement, MarkdownFont, MarkdownStyle};
use ui::{
    Button, Checkbox, Chip, ContextMenu, Divider, DropdownMenu, Headline, HeadlineSize, Icon,
    IconButton, IconName, IconSize, Label, LabelCommon as _, LabelSize, ListItem, ListItemSpacing,
    ProgressBar, SpinnerLabel, ToggleState, Tooltip, h_flex, prelude::*, right_click_menu, v_flex,
};
use util::ResultExt as _;

use crate::lathe_ui::ExtensionViews;
use images::ImageState;

/// Width of one tree indent level; matches the 1rem the arrow is drawn left of
/// a row's content.
const TREE_INDENT_STEP: gpui::Pixels = px(16.);

/// How long typing must pause before an input sends `input-changed`.
pub const INPUT_DEBOUNCE: Duration = Duration::from_millis(150);

/// Where virtual lists get their rows: (extension, view, list, start, count).
/// Production asks the extension; tests answer directly.
pub type RowSource = Arc<
    dyn Fn(Arc<str>, Arc<str>, Arc<str>, u32, u32, &mut App) -> Task<anyhow::Result<Vec<NodeKind>>>,
>;

fn rows_from_extension(
    extension_id: Arc<str>,
    view_id: Arc<str>,
    list_id: Arc<str>,
    start: u32,
    count: u32,
    cx: &mut App,
) -> Task<anyhow::Result<Vec<NodeKind>>> {
    let Some(store) = ExtensionStore::try_global(cx) else {
        return Task::ready(Err(anyhow::anyhow!("extensions are not available")));
    };
    store.update(cx, |store, cx| {
        store.lathe_provide_rows(&extension_id, view_id, list_id, start, count, cx)
    })
}

/// Rows of one virtual list fetched so far, in pages of `ROWS_PER_REQUEST`.
struct VirtualListState {
    revision: u32,
    pages: HashMap<u32, Vec<NodeKind>>,
    /// Pages asked for and not answered yet, or that failed (so a broken
    /// extension isn't asked again on every frame).
    requested: HashSet<u32>,
    scroll: UniformListScrollHandle,
}

/// Where a view's events go, with the window they happened in. Production
/// sends them to the extension; tests record them.
pub type ViewEventSink =
    Arc<dyn Fn(Arc<str>, Arc<str>, Arc<str>, ViewEvent, AnyWindowHandle, &mut App)>;

fn send_to_extension(
    extension_id: Arc<str>,
    view_id: Arc<str>,
    element_id: Arc<str>,
    event: ViewEvent,
    window: AnyWindowHandle,
    cx: &mut App,
) {
    let Some(store) = ExtensionStore::try_global(cx) else {
        return;
    };
    let task = store.update(cx, |store, cx| {
        store.dispatch_lathe_view_event(&extension_id, view_id, element_id, event, Some(window), cx)
    });
    cx.background_spawn(async move { task.await.log_err() })
        .detach();
}

struct InputState {
    editor: Entity<Editor>,
    /// Where the input sits in Tab order. Applied by the wrapper element,
    /// which tracks the editor's focus handle.
    tab_index: isize,
    disabled: bool,
    /// The value the extension last sent, so its own echo of what the user
    /// typed doesn't reset the field.
    last_value: Arc<str>,
    pending_change: Option<Task<()>>,
    _subscription: Subscription,
}

/// Shows one extension view and turns what the user does into view events.
pub struct ExtensionViewHost {
    extension_id: Arc<str>,
    view_id: Arc<str>,
    views: Entity<ExtensionViews>,
    sink: ViewEventSink,
    row_source: RowSource,
    virtual_lists: HashMap<Arc<str>, VirtualListState>,
    focus_handle: FocusHandle,
    inputs: HashMap<Arc<str>, InputState>,
    element_focus: HashMap<Arc<str>, FocusHandle>,
    /// Markdown nodes, by node index, so their parsed form survives redraws.
    markdown: HashMap<u32, Entity<Markdown>>,
    /// Set at the start of each render, for markdown nodes.
    markdown_style: Option<MarkdownStyle>,
    /// Decoded images, by `ViewImage::id`, so an image is decoded once
    /// however often the extension sends it.
    images: HashMap<u64, ImageState>,
    /// The image id each image node draws, by node index. It moves to a new
    /// image only once that one is decoded, so a node whose image changes
    /// keeps the old one on screen instead of flashing empty.
    image_shown: HashMap<u32, u64>,
    /// Image nodes that are direct children of a `scroll`, drawn at full size.
    images_in_scroll: HashSet<u32>,
    /// Image nodes laid out in a row, which share its width with their
    /// siblings.
    images_in_row: HashSet<u32>,
    _image_release_subscription: Subscription,
    /// The window this host draws in, sent with its events.
    window: AnyWindowHandle,
    _views_subscription: Subscription,
    _release_subscription: Subscription,
    /// Set for panels: while the window isn't active, keep showing the view
    /// as it was when the window last was. A panel's view is shared by every
    /// window, and extensions draw it for the active window's folders.
    follows_active_window: bool,
    /// What this host last showed while its window was active.
    last_active_view: Option<LatheView>,
    _activation_subscription: Option<Subscription>,
}

impl ExtensionViewHost {
    /// A host that sends events to the extension and asks it for rows.
    pub fn for_extension(
        extension_id: Arc<str>,
        view_id: Arc<str>,
        views: Entity<ExtensionViews>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::with_sink(
            extension_id,
            view_id,
            views,
            Arc::new(send_to_extension),
            window,
            cx,
        )
        .with_row_source(Arc::new(rows_from_extension))
    }

    pub fn with_sink(
        extension_id: Arc<str>,
        view_id: Arc<str>,
        views: Entity<ExtensionViews>,
        sink: ViewEventSink,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let subscription = cx.observe(&views, |_, _, cx| cx.notify());
        // Count this host as showing the view, so the extension hears when its
        // view becomes visible and when nothing shows it anymore.
        views.update(cx, |views, cx| {
            views.attach(extension_id.clone(), view_id.clone(), cx)
        });
        let release_subscription = cx.on_release(|this, cx| {
            let (extension_id, view_id) = (this.extension_id.clone(), this.view_id.clone());
            this.views
                .update(cx, |views, cx| views.detach(extension_id, view_id, cx));
        });
        let image_release_subscription = cx.on_release_in(window, |this, window, _| {
            this.drop_all_images(window);
        });
        Self {
            extension_id,
            view_id,
            views,
            sink,
            row_source: Arc::new(|_, _, _, _, _, _| {
                Task::ready(Err(anyhow::anyhow!("no row source")))
            }),
            virtual_lists: HashMap::default(),
            focus_handle: cx.focus_handle(),
            inputs: HashMap::default(),
            element_focus: HashMap::default(),
            markdown: HashMap::default(),
            markdown_style: None,
            images: HashMap::default(),
            image_shown: HashMap::default(),
            images_in_scroll: HashSet::default(),
            images_in_row: HashSet::default(),
            _image_release_subscription: image_release_subscription,
            window: window.window_handle(),
            _views_subscription: subscription,
            _release_subscription: release_subscription,
            follows_active_window: false,
            last_active_view: None,
            _activation_subscription: None,
        }
    }

    /// Shows the shared view only while the host's window is active, and
    /// keeps the last one it showed otherwise. See `follows_active_window`.
    pub fn follow_active_window(mut self, window: &mut Window, cx: &mut Context<Self>) -> Self {
        self.follows_active_window = true;
        self._activation_subscription =
            Some(cx.observe_window_activation(window, |_, _, cx| cx.notify()));
        self
    }

    /// (extension id, view id) of the view this host shows.
    pub fn key(&self) -> (Arc<str>, Arc<str>) {
        (self.extension_id.clone(), self.view_id.clone())
    }

    pub fn with_row_source(mut self, row_source: RowSource) -> Self {
        self.row_source = row_source;
        self
    }

    fn current_view(&self, cx: &App) -> Option<LatheView> {
        self.views
            .read(cx)
            .view(&self.extension_id, &self.view_id)
            .cloned()
    }

    /// Creates editors and focus handles for new elements, drops ones for
    /// elements that are gone, and syncs input values the extension changed.
    fn prepare(&mut self, view: &LatheView, window: &mut Window, cx: &mut Context<Self>) {
        let mut seen_inputs = Vec::new();
        let mut seen_focusable = Vec::new();
        let mut seen_markdown = Vec::new();
        let mut seen_lists = Vec::new();
        let mut seen_images = Vec::new();
        self.images_in_scroll.clear();
        self.images_in_row.clear();
        let mut tab_index = 0_isize;
        for index in 0..view.len() as u32 {
            match &view.node(index).kind {
                NodeKind::TextInput {
                    id,
                    value,
                    placeholder,
                    disabled,
                } => {
                    tab_index += 1;
                    seen_inputs.push(id.clone());
                    self.prepare_input(
                        id,
                        value,
                        placeholder.as_deref(),
                        *disabled,
                        tab_index,
                        window,
                        cx,
                    );
                }
                NodeKind::Button { id, .. }
                | NodeKind::ListItem { id, .. }
                | NodeKind::Checkbox { id, .. } => {
                    tab_index += 1;
                    seen_focusable.push(id.clone());
                    let handle = self
                        .element_focus
                        .entry(id.clone())
                        .or_insert_with(|| cx.focus_handle());
                    *handle = handle.clone().tab_index(tab_index).tab_stop(true);
                }
                NodeKind::Select { .. } => tab_index += 1,
                NodeKind::VirtualList { id, revision, .. } => {
                    seen_lists.push(id.clone());
                    let state =
                        self.virtual_lists
                            .entry(id.clone())
                            .or_insert_with(|| VirtualListState {
                                revision: *revision,
                                pages: HashMap::default(),
                                requested: HashSet::default(),
                                scroll: UniformListScrollHandle::new(),
                            });
                    if state.revision != *revision {
                        state.revision = *revision;
                        state.pages.clear();
                        state.requested.clear();
                    }
                }
                NodeKind::Scroll | NodeKind::Row => {
                    let images =
                        view.node(index).children.iter().copied().filter(|child| {
                            matches!(view.node(*child).kind, NodeKind::Image { .. })
                        });
                    if matches!(view.node(index).kind, NodeKind::Scroll) {
                        self.images_in_scroll.extend(images);
                    } else {
                        self.images_in_row.extend(images);
                    }
                }
                NodeKind::Image { image, .. } => {
                    seen_images.push((index, image.id()));
                    self.prepare_image(index, image, window, cx);
                }
                NodeKind::Markdown(source) => {
                    seen_markdown.push(index);
                    let source = SharedString::from(source.to_string());
                    match self.markdown.get(&index) {
                        Some(markdown) => {
                            if markdown.read(cx).source().as_ref() != source.as_ref() {
                                markdown.update(cx, |markdown, cx| markdown.reset(source, cx));
                            }
                        }
                        None => {
                            let markdown = cx.new(|cx| Markdown::new(source, None, None, cx));
                            self.markdown.insert(index, markdown);
                        }
                    }
                }
                _ => {}
            }
        }
        self.markdown
            .retain(|index, _| seen_markdown.contains(index));
        self.retain_images(&seen_images, window);
        self.virtual_lists.retain(|id, _| seen_lists.contains(id));
        self.inputs.retain(|id, _| seen_inputs.contains(id));
        self.element_focus
            .retain(|id, _| seen_focusable.contains(id));
    }
}

impl Focusable for ExtensionViewHost {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ExtensionViewHost {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Right after the user switches to this window, the shared view is
        // still drawn for the previous one until the extension redraws, so
        // keep this window's own until then.
        let keep_own = self.follows_active_window
            && (!window.is_window_active()
                || self
                    .views
                    .read(cx)
                    .awaiting_window_redraw(&self.extension_id));
        let view = if keep_own {
            self.last_active_view
                .clone()
                .or_else(|| self.current_view(cx))
        } else {
            let view = self.current_view(cx);
            if self.follows_active_window {
                self.last_active_view = view.clone();
            }
            view
        };
        if let Some(view) = &view {
            self.prepare(view, window, cx);
        }
        if self.markdown_style.is_none() && !self.markdown.is_empty() {
            self.markdown_style = Some(MarkdownStyle::themed(MarkdownFont::Agent, window, cx));
        }
        v_flex()
            .key_context("ExtensionView")
            .track_focus(&self.focus_handle)
            .size_full()
            .on_action(cx.listener(|_, _: &menu::SelectNext, window, cx| window.focus_next(cx)))
            .on_action(cx.listener(|_, _: &menu::SelectPrevious, window, cx| window.focus_prev(cx)))
            .children(view.map(|view| self.render_node(&view, 0, false, window, cx)))
    }
}

/// Markdown links extensions may open: web pages and email, never local
/// files or app URLs.
fn is_openable_url(url: &str) -> bool {
    let url = url.trim_start().to_ascii_lowercase();
    ["https://", "http://", "mailto:"]
        .iter()
        .any(|scheme| url.starts_with(scheme))
}

fn element_id(view_id: &str, id: &str) -> gpui::ElementId {
    gpui::ElementId::Name(format!("lathe-view:{view_id}:{id}").into())
}

pub(crate) fn tone_color(tone: Tone) -> Color {
    match tone {
        Tone::Neutral => Color::Default,
        Tone::Accent => Color::Accent,
        Tone::Success => Color::Success,
        Tone::Warning => Color::Warning,
        Tone::Error => Color::Error,
    }
}

/// Splits an extension's icon string, such as `"check"` or `"check:success"`,
/// into the icon's name and the tone it asked for. Tones are a suffix rather
/// than a field so extensions built against earlier 0.2 alphas, whose view
/// records have no tone for icons, keep loading.
fn split_icon(spec: &str) -> (&str, Option<Tone>) {
    let Some((name, tone)) = spec.split_once(':') else {
        return (spec, None);
    };
    let tone = match tone {
        "neutral" => Tone::Neutral,
        "accent" => Tone::Accent,
        "success" => Tone::Success,
        "warning" => Tone::Warning,
        "error" => Tone::Error,
        _ => return (name, None),
    };
    (name, Some(tone))
}

/// Lathe's icon for a snake_case name such as `"plus"` or `"file_code"`,
/// ignoring any `:tone` suffix. Unknown names render nothing rather than
/// failing the view.
pub fn icon_name(spec: &str) -> Option<IconName> {
    IconName::from_str(split_icon(spec).0).ok()
}

/// The color an icon string asks for with its `:tone` suffix, or `default`.
pub(crate) fn icon_color(spec: &str, default: Color) -> Color {
    split_icon(spec).1.map_or(default, tone_color)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod node_tests;

#[cfg(test)]
mod list_item_tests;

#[cfg(test)]
mod virtual_list_tests;

#[cfg(test)]
mod image_tests;

#[cfg(test)]
mod input_tests;
