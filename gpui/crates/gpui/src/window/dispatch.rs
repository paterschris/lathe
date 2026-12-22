use crate::{
    Action, App, CursorHideMode, DispatchPhase, Window,
    key_dispatch::{DispatchActionListener, DispatchNodeId},
};
use std::any::Any;

impl Window {
    pub(super) fn dispatch_action_on_node(
        &mut self,
        node_id: DispatchNodeId,
        action: &dyn Action,
        cx: &mut App,
    ) {
        let path = self.rendered_frame.dispatch_tree.dispatch_path(node_id);
        cx.propagate();
        cx.dispatch_global_action_phase(action, DispatchPhase::Capture, Some(self));
        if cx.is_propagating() {
            self.dispatch_action_phase(action, DispatchPhase::Capture, path.iter().copied(), cx);
        }
        if cx.is_propagating() {
            self.dispatch_action_phase(
                action,
                DispatchPhase::Bubble,
                path.iter().rev().copied(),
                cx,
            );
        }
        if cx.is_propagating() {
            cx.dispatch_global_action_phase(action, DispatchPhase::Bubble, Some(self));
        }

        if !cx.is_propagating()
            && cx.cursor_hide_mode == CursorHideMode::OnTypingAndAction
            && self.last_input_was_keyboard()
        {
            cx.platform.hide_cursor_until_mouse_moves();
        }
    }

    fn dispatch_action_phase(
        &mut self,
        action: &dyn Action,
        phase: DispatchPhase,
        path: impl Iterator<Item = DispatchNodeId>,
        cx: &mut App,
    ) {
        for node_id in path {
            let node = self.rendered_frame.dispatch_tree.node(node_id);
            for DispatchActionListener {
                action_type,
                listener,
            } in node.action_listeners.clone()
            {
                if action_type != action.as_any().type_id() {
                    continue;
                }
                self.invoke_action_handler(action, phase, cx, &*listener);
                if !cx.is_propagating() {
                    return;
                }
            }
        }
    }

    pub(crate) fn invoke_action_handler(
        &mut self,
        action: &dyn Action,
        phase: DispatchPhase,
        cx: &mut App,
        listener: impl FnOnce(&dyn Any, DispatchPhase, &mut Window, &mut App),
    ) {
        if phase.bubble() {
            cx.stop_propagation();
        }
        #[cfg(feature = "profiler")]
        self.window_profiler.begin_action_handler(action, cx);
        listener(action.as_any(), phase, self, cx);
        #[cfg(feature = "profiler")]
        self.window_profiler.end_action_handler();
    }
}
