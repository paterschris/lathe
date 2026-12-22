use crate::{Action, App, DispatchPhase, Window};
use gpui_util::ResultExt;
use itertools::Either;
use std::any::TypeId;

impl App {
    /// Register a global handler at the end of the bubble phase. Handlers run newest first.
    /// With a window, each handler must call [`App::propagate`] to reach the next handler.
    /// Without a window, handlers continue until one calls [`App::stop_propagation`].
    pub fn on_action<A: Action>(
        &mut self,
        listener: impl Fn(&A, &mut Self) + 'static,
    ) -> &mut Self {
        self.global_action_listeners
            .entry(TypeId::of::<A>())
            .or_default()
            .push(Box::new(move |action, phase, cx| {
                if phase.bubble() {
                    listener(action.downcast_ref().unwrap(), cx);
                }
            }));
        self
    }

    /// Checks if the given action is bound in the current context, as defined by the app's current focus,
    /// the bindings in the element tree, and any global action listeners.
    pub fn is_action_available(&mut self, action: &dyn Action) -> bool {
        if let Some(window) = self.active_window()
            && let Ok(available) =
                window.update(self, |_, window, cx| window.is_action_available(action, cx))
        {
            return available;
        }

        self.has_global_action_listener(action)
    }

    pub(crate) fn has_global_action_listener(&self, action: &dyn Action) -> bool {
        self.global_action_listeners
            .contains_key(&action.as_any().type_id())
    }

    pub(crate) fn include_global_actions(&self, actions: &mut Vec<Box<dyn Action>>) {
        for action_type in self.global_action_listeners.keys() {
            if let Err(ix) = actions.binary_search_by_key(action_type, |a| a.as_any().type_id())
                && let Ok(action) = self.actions.build_action_type(action_type)
            {
                actions.insert(ix, action);
            }
        }
    }

    /// Dispatch an action to the currently active window or global action handlers.
    /// See [`crate::Action`] for more information on how actions work.
    pub fn dispatch_action(&mut self, action: &dyn Action) {
        if let Some(active_window) = self.active_window() {
            active_window
                .update(self, |_, window, cx| {
                    window.dispatch_action(action.boxed_clone(), cx)
                })
                .log_err();
            return;
        }

        self.propagate();
        self.dispatch_global_action_phase(action, DispatchPhase::Capture, None);
        if self.is_propagating() {
            self.dispatch_global_action_phase(action, DispatchPhase::Bubble, None);
        }
    }

    pub(crate) fn dispatch_global_action_phase(
        &mut self,
        action: &dyn Action,
        phase: DispatchPhase,
        mut window: Option<&mut Window>,
    ) {
        let action_type = action.as_any().type_id();
        let Some(mut listeners) = self.global_action_listeners.remove(&action_type) else {
            return;
        };
        let ordered = match phase {
            DispatchPhase::Capture => Either::Left(listeners.iter()),
            DispatchPhase::Bubble => Either::Right(listeners.iter().rev()),
        };
        for listener in ordered {
            match window.as_deref_mut() {
                Some(window) => {
                    window.invoke_action_handler(action, phase, self, |action, phase, _, cx| {
                        listener(action, phase, cx);
                    })
                }
                None => listener(action.as_any(), phase, self),
            }
            if !self.is_propagating() {
                break;
            }
        }

        if let Some(registered_during_dispatch) = self.global_action_listeners.remove(&action_type)
        {
            listeners.extend(registered_during_dispatch);
        }
        self.global_action_listeners.insert(action_type, listeners);
    }
}
