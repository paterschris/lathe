//! File previews from Lathe extensions. An extension registers a preview for
//! file name endings; "<Extension>: <Preview>" in the command palette, or the
//! button in the editor's toolbar, opens it in a tab beside the file's
//! editor, the way Markdown previews open. The text editor stays available,
//! since a preview can't edit the file.

mod persistence;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::{Context as _, Result};
use editor::Editor;
use extension_host::ExtensionStore;
use extension_host::wasm_host::lathe::{
    InterruptHandle, LatheEditorDelegate, LathePreview, LatheSurfaceEvent,
};
use gpui::{
    App, Context, Entity, EventEmitter, FocusHandle, Focusable, Global, IntoElement, Render,
    SharedString, Subscription, Task, WeakEntity, Window,
};
use language::{Buffer, BufferEvent};
use project::{Project, ProjectPath};
use schemars::JsonSchema;
use serde::Deserialize;
use ui::{Icon, IconName, Label, prelude::*, v_flex};
use util::ResultExt as _;
use workspace::Workspace;
use workspace::item::{Item, ItemEvent, SerializableItem};

use crate::lathe_editor::{ExtensionBufferDelegate, ExtensionEditedBuffers, file_location};
use crate::lathe_ui::{CHANGE_DEBOUNCE, GlobalExtensionViews};
use crate::lathe_view_renderer::ExtensionViewHost;

/// Opens a preview an extension registered, beside the active file's editor.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, JsonSchema, gpui::Action)]
#[action(namespace = extension)]
#[serde(deny_unknown_fields)]
pub struct OpenPreview {
    /// The id of the extension that registered the preview.
    pub extension_id: String,
    /// The preview's id within that extension.
    pub preview: String,
}

/// A preview an extension registered, with the extension's name for titles.
#[derive(Clone, Debug)]
pub struct AvailablePreview {
    pub extension_id: Arc<str>,
    pub extension_name: SharedString,
    pub preview: LathePreview,
    /// The loaded copy of the extension that registered it. A new one means
    /// the extension was reloaded and has forgotten its open previews.
    pub instance: Option<InterruptHandle>,
}

fn same_instance(left: &Option<InterruptHandle>, right: &Option<InterruptHandle>) -> bool {
    match (left, right) {
        (Some(left), Some(right)) => left.is_same(right),
        (None, None) => true,
        _ => false,
    }
}

impl AvailablePreview {
    /// "<Extension>: <Preview>", as shown in the palette and the toolbar.
    pub fn label(&self) -> SharedString {
        format!("{}: {}", self.extension_name, self.preview.title).into()
    }

    pub fn action(&self) -> OpenPreview {
        OpenPreview {
            extension_id: self.extension_id.to_string(),
            preview: self.preview.id.to_string(),
        }
    }
}

type SendSurfaceEvent = Arc<
    dyn Fn(
        Arc<str>,
        LatheSurfaceEvent,
        Option<Arc<dyn LatheEditorDelegate>>,
        &mut App,
    ) -> Task<Result<()>>,
>;

/// Calls back whenever the set of available previews may have changed.
pub(crate) type ObserveAvailability =
    Arc<dyn Fn(Box<dyn Fn(&mut App)>, &mut App) -> Option<Subscription>>;

/// What previews need from the extension store. Tests swap in their own.
#[derive(Clone)]
pub struct PreviewBackend {
    pub previews: Arc<dyn Fn(&App) -> Vec<AvailablePreview>>,
    pub send: SendSurfaceEvent,
    pub observe: ObserveAvailability,
    pub edited_by_extensions: ExtensionEditedBuffers,
}

impl Global for PreviewBackend {}

pub(crate) fn init(edited_by_extensions: ExtensionEditedBuffers, cx: &mut App) {
    cx.set_global(PreviewBackend {
        previews: Arc::new(|cx| {
            let Some(store) = ExtensionStore::try_global(cx) else {
                return Vec::new();
            };
            let store = store.read(cx);
            store
                .lathe_previews()
                .map(|(manifest, preview)| AvailablePreview {
                    extension_id: manifest.id.clone(),
                    extension_name: manifest.name.clone().into(),
                    preview: preview.clone(),
                    instance: store.lathe_instance(&manifest.id),
                })
                .collect()
        }),
        send: Arc::new(|extension_id, event, buffer, cx| {
            let Some(store) = ExtensionStore::try_global(cx) else {
                return Task::ready(Err(anyhow::anyhow!("extensions are not available")));
            };
            store.update(cx, |store, cx| {
                store.dispatch_lathe_surface_event(&extension_id, event, buffer, None, cx)
            })
        }),
        observe: Arc::new(|callback, cx| {
            let store = ExtensionStore::try_global(cx)?;
            Some(cx.observe(&store, move |_, cx| callback(cx)))
        }),
        edited_by_extensions,
    });
    register(cx);
}

/// Registers the palette entries, the workspace action and restoring open
/// previews. Separate from [`init`] so tests can install their own backend.
pub(crate) fn register(cx: &mut App) {
    command_palette_hooks::register_extra_commands(cx, |cx| {
        let Some(backend) = cx.try_global::<PreviewBackend>() else {
            return Vec::new();
        };
        (backend.previews)(cx)
            .into_iter()
            .map(|available| command_palette_hooks::ExtraCommand {
                name: available.label(),
                action: Box::new(available.action()),
            })
            .collect()
    });
    command_palette_hooks::CommandPaletteFilter::update_global(cx, |filter, _| {
        filter.hide_action_types(&[std::any::TypeId::of::<OpenPreview>()]);
    });
    workspace::register_serializable_item::<ExtensionPreview>(cx);
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace.register_action(open_preview);
    })
    .detach();
}

/// The previews that can open the file `editor` shows, for the toolbar.
pub fn matching_previews(editor: &Entity<Editor>, cx: &App) -> Vec<AvailablePreview> {
    let Some(backend) = cx.try_global::<PreviewBackend>() else {
        return Vec::new();
    };
    let Some(file_name) = editor_file_name(editor, cx) else {
        return Vec::new();
    };
    (backend.previews)(cx)
        .into_iter()
        .filter(|available| available.preview.matches(&file_name))
        .collect()
}

fn editor_file_name(editor: &Entity<Editor>, cx: &App) -> Option<String> {
    let buffer = editor.read(cx).buffer().read(cx).as_singleton()?;
    let buffer = buffer.read(cx);
    buffer.file().map(|file| file.file_name(cx).to_string())
}

fn open_preview(
    workspace: &mut Workspace,
    action: &OpenPreview,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if let Err(error) = try_open_preview(workspace, action, window, cx) {
        workspace.show_error(format!("{error:#}"), cx);
    }
}

fn try_open_preview(
    workspace: &mut Workspace,
    action: &OpenPreview,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Result<()> {
    let backend = cx
        .try_global::<PreviewBackend>()
        .cloned()
        .context("previews are not available")?;
    let available = (backend.previews)(cx)
        .into_iter()
        .find(|available| {
            available.extension_id.as_ref() == action.extension_id
                && available.preview.id.as_ref() == action.preview
        })
        .with_context(|| {
            format!(
                "{}'s preview {:?} isn't available: the extension isn't loaded, or isn't \
                 allowed to show views",
                action.extension_id, action.preview
            )
        })?;
    let editor = workspace
        .active_item_as::<Editor>(cx)
        .context("open a file to preview first")?;
    let buffer = editor
        .read(cx)
        .buffer()
        .read(cx)
        .as_singleton()
        .context("previews work on a single file")?;
    let file_name = editor_file_name(&editor, cx).context("save the file before previewing it")?;
    if !available.preview.matches(&file_name) {
        anyhow::bail!(
            "{} opens files ending in {}",
            available.preview.title,
            available
                .preview
                .file_suffixes
                .iter()
                .map(|suffix| suffix.as_ref())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }

    let existing = workspace.panes().iter().find_map(|pane| {
        pane.read(cx)
            .items_of_type::<ExtensionPreview>()
            .find(|preview| {
                let preview = preview.read(cx);
                preview.extension_id == available.extension_id
                    && preview.preview_id == available.preview.id
                    && preview.buffer == buffer
            })
            .map(|preview| (pane.clone(), preview))
    });
    if let Some((pane, preview)) = existing {
        pane.update(cx, |pane, cx| {
            if let Some(index) = pane.index_for_item(&preview) {
                pane.activate_item(index, true, false, window, cx);
            }
        });
        return Ok(());
    }

    let title = format!("{}: {file_name}", available.preview.title).into();
    let preview = cx.new(|cx| {
        ExtensionPreview::new(
            available.extension_id,
            available.preview.id,
            title,
            buffer,
            backend,
            window,
            cx,
        )
    });
    let origin = workspace.active_pane().clone();
    let target = workspace.adjacent_pane_of(&origin, window, cx);
    target.update(cx, |pane, cx| {
        pane.add_item(Box::new(preview), true, false, None, window, cx)
    });
    editor.focus_handle(cx).focus(window, cx);
    Ok(())
}

static NEXT_PREVIEW: AtomicUsize = AtomicUsize::new(1);

enum PreviewState {
    /// The extension hasn't loaded yet (or isn't allowed to show views), as
    /// happens when Lathe restores a preview at startup.
    Waiting,
    Opening,
    Ready(Entity<ExtensionViewHost>),
    Failed(SharedString),
}

/// A tab showing an extension's view of one file.
pub struct ExtensionPreview {
    extension_id: Arc<str>,
    preview_id: Arc<str>,
    view_id: Arc<str>,
    title: SharedString,
    /// Held strongly: after a restart, or once its editor is closed, the
    /// preview may be the only thing keeping the file open.
    buffer: Entity<Buffer>,
    backend: PreviewBackend,
    state: PreviewState,
    /// The copy of the extension that last heard `preview-opened`.
    opened_with: Option<InterruptHandle>,
    focus_handle: FocusHandle,
    pending_change: Option<Task<()>>,
    _open: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl ExtensionPreview {
    fn new(
        extension_id: Arc<str>,
        preview_id: Arc<str>,
        title: SharedString,
        buffer: Entity<Buffer>,
        backend: PreviewBackend,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let view_id: Arc<str> =
            format!("preview-{}", NEXT_PREVIEW.fetch_add(1, Ordering::Relaxed)).into();
        let mut subscriptions = vec![cx.subscribe(&buffer, |this, buffer, event, cx| {
            if matches!(event, BufferEvent::Edited { .. } | BufferEvent::Reloaded) {
                this.schedule_change(buffer, cx);
            }
        })];
        let this = cx.weak_entity();
        let window_handle = window.window_handle();
        subscriptions.extend((backend.observe)(
            Box::new(move |cx| {
                window_handle
                    .update(cx, |_, window, cx| {
                        this.update(cx, |this, cx| this.open_when_available(window, cx))
                    })
                    .ok();
            }),
            cx,
        ));
        cx.on_release({
            let send = backend.send.clone();
            let extension_id = extension_id.clone();
            let view_id = view_id.clone();
            move |this, cx| {
                // Only an extension that heard `preview-opened` hears this.
                if matches!(this.state, PreviewState::Waiting) {
                    return;
                }
                if let Some(views) = cx
                    .try_global::<GlobalExtensionViews>()
                    .map(|views| views.0.clone())
                {
                    views.update(cx, |views, cx| {
                        if views.remove(extension_id.clone(), view_id.clone()) {
                            cx.notify();
                        }
                    });
                }
                let closed = send(
                    extension_id,
                    LatheSurfaceEvent::PreviewClosed(view_id),
                    None,
                    cx,
                );
                cx.background_spawn(async move { closed.await.log_err() })
                    .detach();
            }
        })
        .detach();
        let mut this = Self {
            extension_id,
            preview_id,
            view_id,
            title,
            buffer,
            backend,
            state: PreviewState::Waiting,
            opened_with: None,
            focus_handle: cx.focus_handle(),
            pending_change: None,
            _open: None,
            _subscriptions: subscriptions,
        };
        this.open_when_available(window, cx);
        this
    }

    fn buffer_delegate(&self) -> Arc<dyn LatheEditorDelegate> {
        Arc::new(ExtensionBufferDelegate::new(
            self.buffer.downgrade(),
            self.backend.edited_by_extensions.clone(),
        ))
    }

    /// Sends `preview-opened` once the extension is loaded and allowed to
    /// show views, then shows its view. Sends it again when the extension is
    /// rebuilt or otherwise reloaded, since the new copy knows nothing of
    /// the previews the old one drew, so they'd stay as they were.
    fn open_when_available(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(available) = (self.backend.previews)(cx).into_iter().find(|available| {
            available.extension_id == self.extension_id && available.preview.id == self.preview_id
        }) else {
            return;
        };
        match &self.state {
            PreviewState::Waiting => {}
            PreviewState::Opening => return,
            PreviewState::Ready(_) | PreviewState::Failed(_) => {
                if same_instance(&self.opened_with, &available.instance) {
                    return;
                }
            }
        }
        self.opened_with = available.instance;
        let location = file_location(self.buffer.read(cx), cx);
        let opened = (self.backend.send)(
            self.extension_id.clone(),
            LatheSurfaceEvent::PreviewOpened {
                preview_id: self.preview_id.clone(),
                view_id: self.view_id.clone(),
                path: location.path,
                abs_path: location.abs_path,
            },
            Some(self.buffer_delegate()),
            cx,
        );
        // A preview that's showing keeps its view host, so the old drawing
        // stays up until the reloaded extension replaces it.
        let reopening = matches!(self.state, PreviewState::Ready(_));
        if !reopening {
            self.state = PreviewState::Opening;
        }
        cx.notify();
        // The view host is created only once the extension has heard about
        // the preview, so it never gets `view-shown` for a view id it hasn't
        // been told about.
        let extension_id = self.extension_id.clone();
        let view_id = self.view_id.clone();
        self._open = Some(cx.spawn_in(window, async move |this, cx| {
            let result = opened.await;
            this.update_in(cx, |this, window, cx| {
                if result.is_ok() && matches!(this.state, PreviewState::Ready(_)) {
                    // Reopened after a reload; the host already shows the view.
                    this.open_when_available(window, cx);
                    return;
                }
                let views = cx
                    .try_global::<GlobalExtensionViews>()
                    .map(|views| views.0.clone());
                this.state = match (result, views) {
                    (Ok(()), Some(views)) => PreviewState::Ready(cx.new(|cx| {
                        ExtensionViewHost::for_extension(extension_id, view_id, views, window, cx)
                    })),
                    (Ok(()), None) => {
                        PreviewState::Failed("extension views are not available".into())
                    }
                    (Err(error), _) => PreviewState::Failed(format!("{error:#}").into()),
                };
                cx.notify();
                // The extension may have been reloaded while it was opening.
                this.open_when_available(window, cx);
            })
            .log_err();
        }));
    }

    /// Tells the extension the file changed, once edits pause. Changes the
    /// extension made itself are skipped, so redrawing can't loop.
    fn schedule_change(&mut self, buffer: Entity<Buffer>, cx: &mut Context<Self>) {
        if !matches!(self.state, PreviewState::Ready(_)) {
            return;
        }
        self.pending_change = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(CHANGE_DEBOUNCE).await;
            this.update(cx, |this, cx| {
                this.pending_change = None;
                if this
                    .backend
                    .edited_by_extensions
                    .is_unchanged_since_extension_edit(buffer.read(cx))
                {
                    return;
                }
                let changed = (this.backend.send)(
                    this.extension_id.clone(),
                    LatheSurfaceEvent::PreviewChanged(this.view_id.clone()),
                    Some(this.buffer_delegate()),
                    cx,
                );
                cx.background_spawn(async move { changed.await.log_err() })
                    .detach();
            })
            .log_err();
        }));
    }
}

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

#[cfg(test)]
mod tests;
