use super::*;

/// A list item's right-click menu: each entry sends `menu-chosen`.
pub(super) fn entry_menu(
    this: gpui::WeakEntity<ExtensionViewHost>,
    id: Arc<str>,
    entries: &[MenuEntry],
    window: &mut Window,
    cx: &mut App,
) -> Entity<ContextMenu> {
    ContextMenu::build(window, cx, |mut menu, _, _| {
        for entry in entries {
            let this = this.clone();
            let id = id.clone();
            let entry_id = entry.id.to_string();
            menu = menu.entry(entry.label.to_string(), None, move |_, cx| {
                this.update(cx, |this, cx| {
                    this.emit(id.clone(), ViewEvent::MenuChosen(entry_id.clone()), cx)
                })
                .log_err();
            });
        }
        menu
    })
}

/// A select's dropdown: each option sends `selected`, and the chosen one is
/// checked.
pub(super) fn select_menu(
    this: gpui::WeakEntity<ExtensionViewHost>,
    id: Arc<str>,
    options: &[SelectOption],
    selected: Option<&str>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<ContextMenu> {
    ContextMenu::build(window, cx, |mut menu, _, _| {
        for option in options {
            let this = this.clone();
            let id = id.clone();
            let value = option.value.to_string();
            menu = menu.toggleable_entry(
                option.label.to_string(),
                Some(option.value.as_ref()) == selected,
                ui::IconPosition::Start,
                None,
                move |_, cx| {
                    this.update(cx, |this, cx| {
                        this.emit(id.clone(), ViewEvent::Selected(value.clone()), cx)
                    })
                    .log_err();
                },
            );
        }
        menu
    })
}

impl ExtensionViewHost {
    /// Opens `menu` when `child` is right-clicked; choosing an entry sends
    /// `menu-chosen` for the element `id`.
    pub(super) fn with_menu(
        &self,
        id: &Arc<str>,
        menu: &[MenuEntry],
        child: AnyElement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let this = cx.entity().downgrade();
        let id = id.clone();
        let entries = menu.to_vec();
        right_click_menu(gpui::ElementId::Name(
            format!("lathe-view-menu:{}:{id}", self.view_id).into(),
        ))
        .trigger(move |_, _, _| child)
        .menu(move |window, cx| entry_menu(this.clone(), id.clone(), &entries, window, cx))
        .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_select(
        &self,
        id: &Arc<str>,
        options: &[SelectOption],
        selected: Option<&str>,
        placeholder: Option<&str>,
        disabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let label = selected
            .and_then(|selected| {
                options
                    .iter()
                    .find(|option| option.value.as_ref() == selected)
            })
            .map(|option| option.label.to_string())
            .or_else(|| placeholder.map(str::to_string))
            .unwrap_or_else(|| "Choose…".to_string());
        let menu = select_menu(
            cx.entity().downgrade(),
            id.clone(),
            options,
            selected,
            window,
            cx,
        );
        div()
            .debug_selector({
                let id = id.clone();
                move || format!("lathe-view-element-{id}")
            })
            .child(DropdownMenu::new(element_id(&self.view_id, id), label, menu).disabled(disabled))
            .into_any_element()
    }

    /// Wraps an element so it can take keyboard focus (Tab) and fires
    /// `on_enter` when Enter is pressed while it's focused.
    pub(super) fn focusable_wrapper(
        &self,
        id: &Arc<str>,
        disabled: bool,
        on_enter: ViewEvent,
        child: AnyElement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut wrapper = div().debug_selector({
            let id = id.clone();
            move || format!("lathe-view-element-{id}")
        });
        if let Some(handle) = self.element_focus.get(id) {
            wrapper = wrapper
                .track_focus(handle)
                .rounded_sm()
                .focus(|style| style.border_1().border_color(gpui::blue()));
        }
        if !disabled {
            wrapper = wrapper.on_action(cx.listener({
                let id = id.clone();
                move |this, _: &menu::Confirm, _, cx| this.emit(id.clone(), on_enter.clone(), cx)
            }));
        }
        wrapper.child(child).into_any_element()
    }
}
