use crate::{
    AnyElement, AnyView, App, AppContext, AvailableSpace, Context, CursorStyle, Empty,
    ExternalDragPayload, ExternalPaths, IntoElement, Pixels, Point, Render, Window, WindowId,
};
use std::{any::Any, mem, sync::Arc};

/// Contains state associated with an active drag operation, started by dragging an element
/// within the window or by dragging into the app from the underlying platform.
pub struct AnyDrag {
    /// The view used to render this drag
    pub view: AnyView,

    /// The value of the dragged item, to be dropped
    pub value: Arc<dyn Any>,

    /// This is used to render the dragged item in the same place
    /// on the original element that the drag was initiated
    pub cursor_offset: Point<Pixels>,

    /// The cursor style to use while dragging
    pub cursor_style: Option<CursorStyle>,

    /// Resolves the payload to offer the platform if the drag leaves the window.
    /// Invoked at most once per drag gesture, at promotion time.
    pub external_payload_source: Option<ExternalDragPayloadSource>,
}

/// Lazily resolves the payload handed to the platform when an internal drag is
/// promoted to a native drag session.
pub type ExternalDragPayloadSource =
    Box<dyn FnOnce(&mut Window, &mut App) -> Option<ExternalDragPayload> + 'static>;

#[derive(Default)]
pub(super) struct DragState {
    active: Option<AnyDrag>,
    platform: Option<PlatformDrag>,
}

struct PlatformDrag {
    source_window: WindowId,
    state: PlatformDragState,
}

enum PlatformDragState {
    Suspended(AnyDrag),
    /// A drop can consume the active drag before the platform ends the session.
    RestoredInSourceWindow,
}

impl Render for ExternalPaths {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        // the platform will render icons for the dragged files
        Empty
    }
}

impl App {
    /// Is there currently something being dragged?
    pub fn has_active_drag(&self) -> bool {
        self.drag.active.is_some()
    }

    /// Gets the cursor style of the currently active drag operation.
    pub fn active_drag_cursor_style(&self) -> Option<CursorStyle> {
        self.drag.active.as_ref().and_then(|drag| drag.cursor_style)
    }

    /// Stops active drag and clears any related effects.
    pub fn stop_active_drag(&mut self, window: &mut Window) -> bool {
        if !self.has_active_drag() {
            return false;
        }
        self.drag.active = None;
        if self.drag.platform.as_ref().is_some_and(|drag| {
            drag.source_window == window.window_handle().window_id()
                && matches!(&drag.state, PlatformDragState::RestoredInSourceWindow)
        }) {
            self.drag.platform = None;
        }
        window.refresh();
        true
    }

    /// Sets the cursor style for the currently active drag operation.
    pub fn set_active_drag_cursor_style(
        &mut self,
        cursor_style: CursorStyle,
        window: &mut Window,
    ) -> bool {
        let Some(drag) = &mut self.drag.active else {
            return false;
        };
        drag.cursor_style = Some(cursor_style);
        window.refresh();
        true
    }

    pub(crate) fn active_drag_value(&self) -> Option<&Arc<dyn Any>> {
        self.drag.active.as_ref().map(|drag| &drag.value)
    }

    pub(crate) fn start_local_drag(&mut self, drag: AnyDrag) {
        self.drag.active = Some(drag);
    }

    pub(crate) fn prepaint_drag_preview(&mut self, window: &mut Window) -> Option<AnyElement> {
        self.with_active_drag_hidden(|drag, cx| {
            let mut element = drag.view.clone().into_any_element();
            let offset = window.mouse_position() - drag.cursor_offset;
            element.prepaint_as_root(offset, AvailableSpace::min_size(), window, cx);
            element
        })
    }

    /// Evaluates drag-over styles with the drag hidden from callbacks, then restores it.
    pub(crate) fn style_drag_over(
        &mut self,
        style: impl FnOnce(&dyn Any, &mut App),
    ) -> Option<Option<CursorStyle>> {
        self.with_active_drag_hidden(|drag, cx| {
            style(drag.value.as_ref(), cx);
            drag.cursor_style
        })
    }

    fn with_active_drag_hidden<R>(
        &mut self,
        callback: impl FnOnce(&AnyDrag, &mut Self) -> R,
    ) -> Option<R> {
        let drag = self.drag.active.take()?;
        let result = callback(&drag, self);
        self.drag.active = Some(drag);
        Some(result)
    }

    /// Consumes the drag before dispatching drop predicates and listeners, even if they reject it.
    /// The platform session, if any, remains until the platform ends it.
    pub(crate) fn dispatch_drag_drop(
        &mut self,
        dispatch: impl FnOnce(&dyn Any, &mut Self),
    ) -> Option<()> {
        let drag = self.drag.active.take()?;
        dispatch(drag.value.as_ref(), self);
        Some(())
    }

    pub(crate) fn finish_mouse_drag(&mut self, window: &mut Window) {
        if self.has_active_drag() {
            self.drag.active = None;
            window.refresh();
        }
    }

    pub(crate) fn promote_active_drag(
        &mut self,
        window: &mut Window,
        start_platform_drag: impl FnOnce(&mut Window, &ExternalDragPayload) -> bool,
    ) {
        let Some(payload_source) = self
            .drag
            .active
            .as_mut()
            .and_then(|drag| drag.external_payload_source.take())
        else {
            return;
        };
        let Some(payload) = payload_source(window, self) else {
            return;
        };
        if !start_platform_drag(window, &payload) {
            return;
        }
        let Some(drag) = self.drag.active.take() else {
            return;
        };
        self.drag.platform = Some(PlatformDrag {
            source_window: window.window_handle().window_id(),
            state: PlatformDragState::Suspended(drag),
        });
        window.refresh();
    }

    pub(crate) fn enter_platform_file_drag(
        &mut self,
        window_id: WindowId,
        position: Point<Pixels>,
        paths: ExternalPaths,
    ) {
        if let Some(drag) = self.restore_platform_drag(window_id) {
            self.drag.active = Some(drag);
        } else if !self.has_active_drag() {
            self.drag.active = Some(AnyDrag {
                value: Arc::new(paths.clone()),
                view: self.new(|_| paths).into(),
                cursor_offset: position,
                cursor_style: None,
                external_payload_source: None,
            });
        }
    }

    fn restore_platform_drag(&mut self, window_id: WindowId) -> Option<AnyDrag> {
        let platform_drag = self
            .drag
            .platform
            .as_mut()
            .filter(|drag| drag.source_window == window_id)?;
        match mem::replace(
            &mut platform_drag.state,
            PlatformDragState::RestoredInSourceWindow,
        ) {
            PlatformDragState::Suspended(drag) => Some(drag),
            PlatformDragState::RestoredInSourceWindow => None,
        }
    }

    pub(crate) fn exit_platform_file_drag(&mut self, window_id: WindowId) {
        let Some(drag) = self.drag.active.take() else {
            return;
        };
        if let Some(platform_drag) = self.drag.platform.as_mut().filter(|drag| {
            drag.source_window == window_id
                && matches!(&drag.state, PlatformDragState::RestoredInSourceWindow)
        }) {
            platform_drag.state = PlatformDragState::Suspended(drag);
        }
    }

    pub(crate) fn end_platform_drag(&mut self, source_window: WindowId) -> bool {
        if !self
            .drag
            .platform
            .as_ref()
            .is_some_and(|drag| drag.source_window == source_window)
        {
            return false;
        }
        self.drag.platform = None;
        self.drag.active = None;
        true
    }
}
