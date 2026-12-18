//! The UI side of the Lathe extension API: status bar text, notifications,
//! prompts, and delivering buffer events from projects to extensions.

mod buffer_events;
mod consent;
mod prompt_picker;
mod status_bar;
mod ui_delegate;

pub use buffer_events::*;
pub use consent::*;
use prompt_picker::*;
pub use status_bar::*;

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result};
use collections::{HashMap, HashSet};
use extension_host::ExtensionStore;
use extension_host::wasm_host::lathe::{
    LatheBufferEvent, LatheCapability, LatheLocation, LatheStatusItem, LatheSurfaceEvent,
    LatheUiDelegate, NotificationLevel, PickItem, TaskReveal, TaskSpec,
};
use extension_host::wasm_host::lathe_views::LatheView;
use futures::channel::oneshot;
use fuzzy::{StringMatch, StringMatchCandidate, match_strings};
use gpui::AnyElement;
use gpui::{
    App, AppContext as _, AsyncApp, Context, DismissEvent, Entity, Global, IntoElement, Render,
    SharedString, Subscription, Task, WeakEntity, Window,
};
use language::{Buffer, BufferEvent};
use picker::{Picker, PickerDelegate};
use project::Project;
use project::buffer_store::BufferStoreEvent;
use ui::{ListItem, ListItemSpacing, Tooltip, prelude::*};
use util::ResultExt as _;
use workspace::notifications::{NotificationId, simple_message_notification::MessageNotification};
use workspace::{ItemHandle, MultiWorkspace, StatusItemView, Toast, Workspace};

use crate::lathe_editor::{ExtensionBufferDelegate, ExtensionEditedBuffers};

/// How long typing must pause before extensions get a `changed` event.
pub const CHANGE_DEBOUNCE: Duration = Duration::from_millis(300);

pub fn init(cx: &mut App) {
    let status_texts = cx.new(|_| ExtensionStatusTexts::default());
    cx.set_global(GlobalExtensionStatusTexts(status_texts.clone()));

    let views = cx.new(|_| ExtensionViews {
        surface_sink: Some(Arc::new(|extension_id, event, cx| {
            send_surface_event(extension_id, event, None, cx)
        })),
        ..ExtensionViews::default()
    });
    cx.set_global(GlobalExtensionViews(views.clone()));

    let store = ExtensionStore::global(cx);
    let delegate = Arc::new(LatheUi {
        status_texts: status_texts.downgrade(),
        views: views.downgrade(),
    });
    store.read(cx).wasm_host.set_lathe_ui(delegate);
    crate::lathe_decorations::init(cx);
    crate::lathe_diagnostics::init(cx);
    crate::lathe_workspace::init(cx);

    // Buffer and diagnostics events both pause extensions; tell the user from
    // one place, whichever path did it.
    cx.subscribe(&store, |_, event, cx| {
        if let extension_host::Event::LatheEventsPaused { extension_id, name } = event {
            show_paused_extension(extension_id, name, cx);
        }
    })
    .detach();

    // Drop status text of extensions that were unloaded.
    cx.observe(&store, move |store, cx| {
        let loaded = store
            .read(cx)
            .wasm_extensions
            .iter()
            .map(|(manifest, _)| manifest.id.clone())
            .collect::<collections::HashSet<_>>();
        status_texts.update(cx, |status_texts, cx| {
            let before = status_texts.texts.len();
            status_texts.texts.retain(|id, _| loaded.contains(id));
            let loaded: HashSet<Arc<str>> = loaded.iter().cloned().collect();
            let loaded_changed = status_texts.loaded.as_ref() != Some(&loaded);
            status_texts.loaded = Some(loaded);
            if status_texts.texts.len() != before || loaded_changed {
                cx.notify();
            }
        });
        views.update(cx, |views, cx| {
            let before = views.views.len();
            views
                .views
                .retain(|(extension_id, _), _| loaded.contains(extension_id));
            views
                .shown
                .retain(|(extension_id, _), _| loaded.contains(extension_id));
            if views.views.len() != before {
                cx.notify();
            }
        });
    })
    .detach();

    let edited_by_extensions = ExtensionEditedBuffers::default();
    crate::lathe_preview::init(edited_by_extensions.clone(), cx);
    crate::lathe_panels::init(cx);
    // Panels are shared by every window and drawn for the active one's
    // folders, so extensions redraw them when the user switches windows.
    cx.observe_new(|_: &mut Workspace, window, cx| {
        let Some(window) = window else {
            return;
        };
        cx.observe_window_activation(window, |_, window, cx| {
            if !window.is_window_active() {
                return;
            }
            let Some(store) = ExtensionStore::try_global(cx) else {
                return;
            };
            let deliveries = store.update(cx, |store, cx| store.dispatch_lathe_window_changed(cx));
            let Some(views) = cx
                .try_global::<GlobalExtensionViews>()
                .map(|views| views.0.clone())
            else {
                for (_, delivery) in deliveries {
                    delivery.detach();
                }
                return;
            };
            for (extension_id, delivery) in deliveries {
                views.update(cx, |views, cx| {
                    views.start_window_redraw(extension_id.clone());
                    cx.notify();
                });
                cx.spawn({
                    let views = views.clone();
                    async move |_, cx| {
                        delivery.await;
                        views.update(cx, |views, cx| {
                            views.finish_window_redraw(&extension_id);
                            cx.notify();
                        });
                    }
                })
                .detach();
            }
        })
        .detach();
    })
    .detach();
    let edited_by_extensions_for_catch_up = edited_by_extensions.clone();
    let edited_by_extensions_for_tabs = edited_by_extensions.clone();
    let open_tabs = crate::lathe_tabs::init(
        Arc::new(move |event, buffer, (path, abs_path), cx| {
            let wants = ExtensionStore::try_global(cx)
                .is_some_and(|store| wants(store.read(cx), LatheCapability::EventsOpen));
            if !wants {
                return;
            }
            match buffer {
                Some(buffer) => dispatch(event, &buffer, &edited_by_extensions_for_tabs, cx),
                None => dispatch_without_buffer(event, path, abs_path, cx),
            }
        }),
        cx,
    );
    let sink = EventSink {
        wants: Arc::new(|capability, cx| {
            ExtensionStore::try_global(cx).is_some_and(|store| wants(store.read(cx), capability))
        }),
        dispatch: Arc::new(dispatch),
        closed: Arc::new(dispatch_closed),
        edited_by_extensions,
    };
    let projects = Rc::new(RefCell::new(Vec::<WeakEntity<Project>>::new()));
    cx.observe_new({
        let projects = projects.clone();
        move |project: &mut Project, _window, cx| {
            if project.is_local() {
                watch_project_buffers(project, sink.clone(), cx);
                let mut projects = projects.borrow_mut();
                projects.retain(|project| project.upgrade().is_some());
                projects.push(cx.weak_entity());
            }
        }
    })
    .detach();

    // An extension that loads after files are open (tabs restored at startup,
    // or an extension installed mid-session) would otherwise never hear
    // `opened` for them. Tell each newly loaded instance about them.
    let caught_up = Rc::new(RefCell::new(
        collections::HashSet::<(Arc<str>, usize)>::default(),
    ));
    cx.observe(&store, move |store, cx| {
        let newly_loaded = store
            .read(cx)
            .wasm_extensions
            .iter()
            .filter(|(_, extension)| {
                extension
                    .lathe_capabilities
                    .contains(&LatheCapability::EventsOpen)
            })
            .map(|(manifest, extension)| {
                // Each load creates a new capability set, so its address
                // tells a reloaded extension from the instance before it.
                (
                    manifest.id.clone(),
                    Arc::as_ptr(&extension.lathe_capabilities) as usize,
                )
            })
            .filter(|instance| !caught_up.borrow().contains(instance))
            .collect::<Vec<_>>();
        if newly_loaded.is_empty() {
            return;
        }
        let open_files = projects
            .borrow()
            .iter()
            .filter_map(|project| project.upgrade())
            .flat_map(|project| {
                project
                    .read(cx)
                    .buffer_store()
                    .read(cx)
                    .buffers()
                    .filter(|buffer| buffer.read(cx).file().is_some())
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        let open_tabs = open_tabs.read(cx).open_files();
        for instance in newly_loaded {
            for buffer in &open_files {
                dispatch_to(
                    LatheBufferEvent::Opened,
                    buffer,
                    &edited_by_extensions_for_catch_up,
                    Some(instance.0.clone()),
                    cx,
                );
            }
            for (_, buffer) in &open_tabs {
                dispatch_to(
                    LatheBufferEvent::TabOpened,
                    buffer,
                    &edited_by_extensions_for_catch_up,
                    Some(instance.0.clone()),
                    cx,
                );
            }
            caught_up.borrow_mut().insert(instance);
        }
    })
    .detach();
}

/// Where buffer events go. Production sends them to the extension store;
/// tests record them.
#[derive(Clone)]
pub struct EventSink {
    pub wants: Arc<dyn Fn(LatheCapability, &App) -> bool>,
    pub dispatch: Arc<dyn Fn(LatheBufferEvent, &Entity<Buffer>, &ExtensionEditedBuffers, &mut App)>,
    /// A file closed: (project path, absolute path) as it was when it opened.
    pub closed: Arc<dyn Fn(Option<String>, Option<String>, &mut App)>,
    pub edited_by_extensions: ExtensionEditedBuffers,
}

/// Stands in for a file that has closed, so `closed` travels the same way as
/// other buffer events (timeouts, pausing). There's no buffer to read.
struct ClosedFileDelegate {
    path: Option<String>,
    abs_path: Option<String>,
}

impl extension_host::wasm_host::lathe::LatheEditorDelegate for ClosedFileDelegate {
    fn snapshot(
        &self,
        _cx: &mut AsyncApp,
    ) -> Result<Option<extension_host::wasm_host::lathe::ActiveBufferSnapshot>> {
        Ok(None)
    }

    fn edit(
        &self,
        _version: u64,
        _edits: Vec<(std::ops::Range<usize>, String)>,
        _cx: &mut AsyncApp,
    ) -> Result<()> {
        anyhow::bail!("the file was closed")
    }

    fn select(
        &self,
        _version: u64,
        _ranges: Vec<std::ops::Range<usize>>,
        _cx: &mut AsyncApp,
    ) -> Result<()> {
        anyhow::bail!("the file was closed")
    }

    fn file_paths(&self, _cx: &mut AsyncApp) -> (Option<String>, Option<String>) {
        (self.path.clone(), self.abs_path.clone())
    }
}

fn dispatch_closed(path: Option<String>, abs_path: Option<String>, cx: &mut App) {
    dispatch_without_buffer(LatheBufferEvent::BufferClosed, path, abs_path, cx);
}

/// Sends a file event that has no buffer to read: the file is gone, or
/// (for `tab-closed`) no longer shown.
fn dispatch_without_buffer(
    event: LatheBufferEvent,
    path: Option<String>,
    abs_path: Option<String>,
    cx: &mut App,
) {
    let Some(store) = ExtensionStore::try_global(cx) else {
        return;
    };
    let delegate = Arc::new(ClosedFileDelegate { path, abs_path });
    let task = store.update(cx, |store, cx| {
        store.dispatch_lathe_buffer_event(event, delegate, cx)
    });
    cx.background_spawn(async move {
        task.await;
    })
    .detach();
}

struct LatheUi {
    status_texts: WeakEntity<ExtensionStatusTexts>,
    views: WeakEntity<ExtensionViews>,
}

/// Every view extensions have sent, keyed by (extension id, view id). Surfaces
/// that show views (panels, previews) read from here and redraw on notify.
/// Where `view-shown`/`view-hidden` go. Production sends them to the
/// extension; tests record them.
pub type SurfaceEventSink = Arc<dyn Fn(Arc<str>, LatheSurfaceEvent, &mut App)>;

#[derive(Default)]
pub struct ExtensionViews {
    views: BTreeMap<(Arc<str>, Arc<str>), LatheView>,
    /// How many surfaces show each view.
    shown: HashMap<(Arc<str>, Arc<str>), usize>,
    surface_sink: Option<SurfaceEventSink>,
    /// Extensions told about a window switch whose handler hasn't finished,
    /// counted in case switches overlap.
    window_redraws: HashMap<Arc<str>, usize>,
}

impl ExtensionViews {
    #[cfg(test)]
    pub(crate) fn with_surface_sink(sink: SurfaceEventSink) -> Self {
        Self {
            surface_sink: Some(sink),
            ..Self::default()
        }
    }

    /// Records that a surface started showing a view. The first one tells
    /// the extension the view is shown.
    pub(crate) fn attach(&mut self, extension_id: Arc<str>, view_id: Arc<str>, cx: &mut App) {
        let count = self
            .shown
            .entry((extension_id.clone(), view_id.clone()))
            .or_default();
        *count += 1;
        if *count == 1
            && let Some(sink) = &self.surface_sink
        {
            sink(extension_id, LatheSurfaceEvent::ViewShown(view_id), cx);
        }
    }

    /// Tells the extension again that a view some surface shows is shown, for
    /// a newly loaded copy of the extension that never heard it.
    pub(crate) fn announce_shown(&self, extension_id: Arc<str>, view_id: Arc<str>, cx: &mut App) {
        let shown = self
            .shown
            .get(&(extension_id.clone(), view_id.clone()))
            .is_some_and(|count| *count > 0);
        if shown && let Some(sink) = &self.surface_sink {
            sink(extension_id, LatheSurfaceEvent::ViewShown(view_id), cx);
        }
    }

    /// Records that a surface stopped showing a view. The last one tells the
    /// extension the view is hidden.
    pub(crate) fn detach(&mut self, extension_id: Arc<str>, view_id: Arc<str>, cx: &mut App) {
        let key = (extension_id.clone(), view_id.clone());
        let Some(count) = self.shown.get_mut(&key) else {
            return;
        };
        *count -= 1;
        if *count == 0 {
            self.shown.remove(&key);
            if let Some(sink) = &self.surface_sink {
                sink(extension_id, LatheSurfaceEvent::ViewHidden(view_id), cx);
            }
        }
    }

    /// Records that `extension_id` is redrawing its panels for a newly
    /// active window. Callers notify.
    pub(crate) fn start_window_redraw(&mut self, extension_id: Arc<str>) {
        *self.window_redraws.entry(extension_id).or_default() += 1;
    }

    /// Records that one of `extension_id`'s window switch handlers finished.
    /// Callers notify.
    pub(crate) fn finish_window_redraw(&mut self, extension_id: &Arc<str>) {
        if let Some(count) = self.window_redraws.get_mut(extension_id) {
            *count -= 1;
            if *count == 0 {
                self.window_redraws.remove(extension_id);
            }
        }
    }

    /// Whether `extension_id`'s panels may still be drawn for the previously
    /// active window.
    pub(crate) fn awaiting_window_redraw(&self, extension_id: &str) -> bool {
        self.window_redraws.contains_key(extension_id)
    }

    /// Stores or replaces a view. Callers notify.
    pub(crate) fn set_view(&mut self, extension_id: Arc<str>, view_id: Arc<str>, view: LatheView) {
        self.views.insert((extension_id, view_id), view);
    }

    pub(crate) fn remove(&mut self, extension_id: Arc<str>, view_id: Arc<str>) -> bool {
        self.views.remove(&(extension_id, view_id)).is_some()
    }

    pub fn view(&self, extension_id: &str, view_id: &str) -> Option<&LatheView> {
        self.views
            .iter()
            .find(|((extension, view), _)| {
                extension.as_ref() == extension_id && view.as_ref() == view_id
            })
            .map(|(_, view)| view)
    }
}

pub struct GlobalExtensionViews(pub Entity<ExtensionViews>);

impl Global for GlobalExtensionViews {}

/// The workspace of the focused window, or of the first open window.
fn active_workspace(
    cx: &mut App,
) -> Option<(gpui::WindowHandle<MultiWorkspace>, Entity<Workspace>)> {
    let windows = cx
        .active_window()
        .into_iter()
        .chain(cx.windows())
        .filter_map(|window| window.downcast::<MultiWorkspace>())
        .collect::<Vec<_>>();
    windows.into_iter().find_map(|window| {
        let workspace = window.read(cx).ok()?.workspace().clone();
        Some((window, workspace))
    })
}

struct ExtensionNotification;

fn wants(store: &ExtensionStore, capability: LatheCapability) -> bool {
    store
        .wasm_extensions
        .iter()
        .any(|(_, extension)| extension.lathe_capabilities.contains(&capability))
}

fn dispatch(
    event: LatheBufferEvent,
    buffer: &Entity<Buffer>,
    edited_by_extensions: &ExtensionEditedBuffers,
    cx: &mut App,
) {
    dispatch_to(event, buffer, edited_by_extensions, None, cx);
}

/// Sends a buffer event to extensions that declared it, or only to `only`.
fn dispatch_to(
    event: LatheBufferEvent,
    buffer: &Entity<Buffer>,
    edited_by_extensions: &ExtensionEditedBuffers,
    only: Option<Arc<str>>,
    cx: &mut App,
) {
    let Some(store) = ExtensionStore::try_global(cx) else {
        return;
    };
    let delegate = Arc::new(ExtensionBufferDelegate::new(
        buffer.downgrade(),
        edited_by_extensions.clone(),
    ));
    let task = store.update(cx, |store, cx| {
        store.dispatch_lathe_buffer_event_to(event, delegate, only.as_deref(), cx)
    });
    // The store reports pauses through `Event::LatheEventsPaused`.
    cx.background_spawn(async move {
        task.await;
    })
    .detach();
}

/// Tells the user an extension's events were paused for taking too long.
fn show_paused_extension(extension_id: &str, extension_name: &str, cx: &mut App) {
    let Some((_, workspace)) = active_workspace(cx) else {
        return;
    };
    workspace.update(cx, |workspace, cx| {
        workspace.show_notification(
            NotificationId::composite::<ExtensionNotification>(SharedString::from(format!(
                "paused-{extension_id}"
            ))),
            cx,
            |cx| {
                cx.new(|cx| {
                    MessageNotification::new(
                        format!(
                            "{extension_name} kept taking too long to respond to events. \
                             Its events are paused until it is reloaded."
                        ),
                        cx,
                    )
                })
            },
        );
    });
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod task_tests;

#[cfg(test)]
mod settings_trust_tests;
