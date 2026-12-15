use super::*;

impl ExtensionViewHost {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn prepare_input(
        &mut self,
        id: &Arc<str>,
        value: &Arc<str>,
        placeholder: Option<&str>,
        disabled: bool,
        tab_index: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.inputs.contains_key(id) {
            let editor = cx.new(|cx| {
                let mut editor = Editor::single_line(window, cx);
                editor.set_text(value.to_string(), window, cx);
                editor
            });
            let subscription = cx.subscribe(&editor, {
                let id = id.clone();
                move |this, editor, event, cx| {
                    if matches!(event, EditorEvent::BufferEdited) {
                        this.schedule_input_changed(id.clone(), editor, cx);
                    }
                }
            });
            self.inputs.insert(
                id.clone(),
                InputState {
                    editor,
                    tab_index,
                    disabled,
                    last_value: value.clone(),
                    pending_change: None,
                    _subscription: subscription,
                },
            );
        }
        let Some(input) = self.inputs.get_mut(id) else {
            return;
        };
        input.tab_index = tab_index;
        input.disabled = disabled;
        let editor = input.editor.clone();
        let focused = editor.focus_handle(cx).is_focused(window);
        // Only take a new value from the extension while the user isn't typing
        // in the field, so a slow echo can't undo their keystrokes.
        if input.last_value != *value && !focused {
            input.last_value = value.clone();
            editor.update(cx, |editor, cx| {
                editor.set_text(value.to_string(), window, cx)
            });
        }
        editor.update(cx, |editor, cx| {
            editor.set_read_only(disabled);
            editor.set_placeholder_text(placeholder.unwrap_or_default(), window, cx);
        });
    }

    pub(super) fn schedule_input_changed(
        &mut self,
        id: Arc<str>,
        editor: Entity<Editor>,
        cx: &mut Context<Self>,
    ) {
        let task = cx.spawn({
            let id = id.clone();
            async move |this, cx| {
                cx.background_executor().timer(INPUT_DEBOUNCE).await;
                this.update(cx, |this, cx| {
                    let text = editor.read(cx).text(cx);
                    if let Some(input) = this.inputs.get_mut(&id) {
                        input.pending_change = None;
                    }
                    this.emit(id, ViewEvent::InputChanged(text), cx);
                })
                .log_err();
            }
        });
        if let Some(input) = self.inputs.get_mut(&id) {
            input.pending_change = Some(task);
        }
    }

    pub(super) fn emit(&self, element_id: Arc<str>, event: ViewEvent, cx: &mut App) {
        (self.sink)(
            self.extension_id.clone(),
            self.view_id.clone(),
            element_id,
            event,
            self.window,
            cx,
        );
    }

    pub(super) fn submit_input(&mut self, id: Arc<str>, cx: &mut Context<Self>) {
        let Some(input) = self.inputs.get_mut(&id) else {
            return;
        };
        let text = input.editor.read(cx).text(cx);
        // Flush a pending change first, so the extension sees the final text
        // as `input-changed` before `submitted`.
        if input.pending_change.take().is_some() {
            self.emit(id.clone(), ViewEvent::InputChanged(text.clone()), cx);
        }
        self.emit(id, ViewEvent::Submitted(text), cx);
    }

    #[cfg(test)]
    pub(super) fn element_focus_handle(&self, element_id: &str, cx: &App) -> Option<FocusHandle> {
        if let Some(input) = self.inputs.get(element_id) {
            return Some(input.editor.focus_handle(cx));
        }
        self.element_focus.get(element_id).cloned()
    }
}
