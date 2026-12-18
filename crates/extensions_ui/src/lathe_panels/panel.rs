//! One extension dock panel, alone or combined with others as tabs.

use gpui::{
    Action, App, AppContext as _, Context, Entity, EntityId, EventEmitter, FocusHandle, Focusable,
    IntoElement, Pixels, Render, SharedString, WeakEntity, Window, px,
};
use ui::{Button, IconName, Label, LabelSize, prelude::*, v_flex};
use util::ResultExt as _;
use workspace::Workspace;
use workspace::dock::{DockPosition, DraggedPanelTab, Panel, PanelDrop, PanelEvent};

use crate::lathe_ui::GlobalExtensionViews;
use crate::lathe_view_renderer::ExtensionViewHost;

use super::layout::{PanelLayout, PanelRef};
use super::{AvailablePanel, TogglePanel, WorkspacePanels, intern, sync_panels};

/// One dock panel: a single extension panel, or several the user combined,
/// shown as tabs.
pub struct ExtensionPanel {
    pub(super) key: &'static str,
    pub(super) priority: u32,
    pub(super) tabs: Vec<PanelRef>,
    /// The tabs whose extension has the panel registered right now.
    pub(super) shown: Vec<AvailablePanel>,
    pub(super) selected: Option<PanelRef>,
    /// The selected panel's view, only while the dock shows this panel, so
    /// extensions hear `view-hidden` when it's closed.
    pub(super) host: Option<Entity<ExtensionViewHost>>,
    pub(super) active: bool,
    pub(super) position: DockPosition,
    pub(super) entity_id: EntityId,
    pub(super) focus_handle: FocusHandle,
    pub(super) workspace: WeakEntity<Workspace>,
    pub(super) workspace_panels: WeakEntity<WorkspacePanels>,
}

impl ExtensionPanel {
    pub(super) fn new(
        key: &'static str,
        priority: u32,
        position: DockPosition,
        workspace: WeakEntity<Workspace>,
        workspace_panels: WeakEntity<WorkspacePanels>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            key,
            priority,
            tabs: Vec::new(),
            shown: Vec::new(),
            selected: None,
            host: None,
            active: false,
            position,
            entity_id: cx.entity_id(),
            focus_handle: cx.focus_handle(),
            workspace,
            workspace_panels,
        }
    }

    pub(super) fn set_tabs(
        &mut self,
        tabs: Vec<PanelRef>,
        shown: Vec<AvailablePanel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.tabs = tabs;
        self.shown = shown;
        let selection_gone = self
            .selected
            .as_ref()
            .is_none_or(|selected| !self.shown.iter().any(|shown| shown.is(selected)));
        if selection_gone {
            self.selected = self.shown.first().map(PanelRef::of);
        }
        self.update_host(window, cx);
        cx.notify();
    }

    pub(super) fn select(&mut self, tab: PanelRef, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected.as_ref() == Some(&tab) {
            return;
        }
        self.selected = Some(tab);
        self.update_host(window, cx);
        cx.notify();
    }

    /// Shows the selected panel's view while this panel is visible, and
    /// nothing otherwise.
    pub(super) fn update_host(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let wanted = self
            .selected
            .as_ref()
            .filter(|_| self.active)
            .map(|tab| (tab.extension_id.clone(), tab.panel_id.clone()));
        let current = self.host.as_ref().map(|host| host.read(cx).key());
        if current.as_ref() == wanted.as_ref() {
            return;
        }
        self.host = match (wanted, cx.try_global::<GlobalExtensionViews>()) {
            (Some((extension_id, panel_id)), Some(views)) => {
                let views = views.0.clone();
                Some(cx.new(|cx| {
                    ExtensionViewHost::for_extension(extension_id, panel_id, views, window, cx)
                        .follow_active_window(window, cx)
                }))
            }
            _ => None,
        };
    }

    pub(super) fn selected_panel(&self) -> Option<&AvailablePanel> {
        let selected = self.selected.as_ref()?;
        self.shown.iter().find(|shown| shown.is(selected))
    }

    /// The tabs a drop would move into this panel, if it's one this panel
    /// takes.
    pub(super) fn dropped_tabs(&self, drop: &PanelDrop, cx: &App) -> Option<Vec<PanelRef>> {
        let workspace_panels = self.workspace_panels.upgrade()?;
        let workspace_panels = workspace_panels.read(cx);
        match drop {
            PanelDrop::Panel(panel_id) if *panel_id != self.entity_id => {
                let source = workspace_panels.find(*panel_id)?.read(cx);
                (!source.shown.is_empty()).then(|| source.tabs.clone())
            }
            PanelDrop::Tab { source, tab } if *source != self.entity_id => {
                let source = workspace_panels.find(*source)?.read(cx);
                let tab = source.tabs.iter().find(|panel| panel.tab_id() == *tab)?;
                Some(vec![tab.clone()])
            }
            _ => None,
        }
    }

    pub(super) fn render_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .gap_1()
            .flex_wrap()
            .children(self.shown.iter().map(|available| {
                let tab = PanelRef::of(available);
                let selected = self.selected.as_ref() == Some(&tab);
                let button = Button::new(
                    SharedString::from(format!("extension-panel-tab-{}", tab.tab_id())),
                    available.panel.title.to_string(),
                )
                .label_size(LabelSize::Small)
                .toggle_state(selected)
                .start_icon(
                    Icon::new(available.icon())
                        .size(IconSize::Small)
                        .color(available.icon_color()),
                )
                .on_click(cx.listener({
                    let tab = tab.clone();
                    move |this, _, window, cx| this.select(tab.clone(), window, cx)
                }));
                let dragged = DraggedPanelTab {
                    source: self.entity_id,
                    tab: tab.tab_id(),
                    icon: available.icon(),
                    label: available.panel.title.to_string().into(),
                };
                div()
                    .id(SharedString::from(format!(
                        "extension-panel-tab-drag-{}",
                        tab.tab_id()
                    )))
                    .on_drag(dragged, |dragged, _, _, cx| {
                        dragged.begin(cx);
                        cx.new(|_| dragged.clone())
                    })
                    .child(button)
            }))
    }
}

impl EventEmitter<PanelEvent> for ExtensionPanel {}

impl Focusable for ExtensionPanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ExtensionPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let header = match self.shown.as_slice() {
            [] => None,
            [only] => Some(
                Label::new(only.panel.title.to_string())
                    .size(LabelSize::Small)
                    .color(Color::Muted)
                    .into_any_element(),
            ),
            _ => Some(self.render_tabs(cx).into_any_element()),
        };
        let has_view = self.selected.as_ref().is_some_and(|selected| {
            cx.try_global::<GlobalExtensionViews>()
                .is_some_and(|views| {
                    views
                        .0
                        .read(cx)
                        .view(&selected.extension_id, &selected.panel_id)
                        .is_some()
                })
        });
        let content = match (&self.host, self.selected_panel()) {
            (Some(host), Some(_)) if has_view => host.clone().into_any_element(),
            (_, Some(available)) => Label::new(format!(
                "{} hasn't shown anything here yet.",
                available.extension_name
            ))
            .color(Color::Muted)
            .into_any_element(),
            (_, None) => Label::new("This panel's extension isn't loaded.")
                .color(Color::Muted)
                .into_any_element(),
        };
        v_flex()
            .key_context("ExtensionPanels")
            .track_focus(&self.focus_handle)
            .size_full()
            .p_2()
            .gap_2()
            .children(header)
            .child(v_flex().flex_1().min_h_0().child(content))
    }
}

impl Panel for ExtensionPanel {
    fn persistent_name() -> &'static str {
        "LatheExtensionPanel"
    }

    fn panel_key() -> &'static str {
        "LatheExtensionPanel"
    }

    fn instance_key(&self) -> Option<&'static str> {
        Some(self.key)
    }

    fn position(&self, _: &Window, _: &App) -> DockPosition {
        self.position
    }

    fn position_is_valid(&self, _: DockPosition) -> bool {
        true
    }

    fn set_position(&mut self, position: DockPosition, _: &mut Window, cx: &mut Context<Self>) {
        self.position = position;
        cx.notify();
    }

    fn default_size(&self, _: &Window, _: &App) -> Pixels {
        match self.position {
            DockPosition::Bottom => px(240.),
            DockPosition::Left | DockPosition::Right => px(300.),
        }
    }

    fn icon(&self, _: &Window, _: &App) -> Option<IconName> {
        // The first tab's, so a combined panel keeps the button it was
        // dropped on.
        self.shown.first().map(AvailablePanel::icon)
    }

    fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> {
        let titles = self
            .shown
            .iter()
            .map(|available| available.panel.title.as_ref())
            .collect::<Vec<_>>();
        (!titles.is_empty()).then(|| intern(&titles.join(", ")))
    }

    fn toggle_action(&self) -> Box<dyn Action> {
        let tab = self
            .selected
            .clone()
            .or_else(|| self.shown.first().map(PanelRef::of));
        match tab {
            Some(tab) => Box::new(tab.toggle_action()),
            None => Box::new(TogglePanel::default()),
        }
    }

    fn set_active(&mut self, active: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.active = active;
        self.update_host(window, cx);
        cx.notify();
    }

    fn activation_priority(&self) -> u32 {
        self.priority
    }

    fn enabled(&self, _: &App) -> bool {
        !self.shown.is_empty()
    }

    fn accepts_drop(&self, drop: &PanelDrop, cx: &App) -> bool {
        self.dropped_tabs(drop, cx).is_some()
    }

    fn handle_drop(&mut self, drop: PanelDrop, window: &mut Window, cx: &mut Context<Self>) {
        let Some(moved) = self.dropped_tabs(&drop, cx) else {
            return;
        };
        let target = self.tabs.clone();
        let panel_id = self.entity_id;
        change_layout(
            self,
            window,
            cx,
            {
                let moved = moved.clone();
                move |layout| layout.combine(&target, &moved)
            },
            move |workspace, panels, window, cx| {
                if let Some(panel) = panels.read(cx).find(panel_id).cloned() {
                    // Show the first dropped tab whose extension is loaded.
                    let shown = moved
                        .iter()
                        .find(|tab| panel.read(cx).shown.iter().any(|shown| shown.is(tab)))
                        .cloned();
                    if let Some(shown) = shown {
                        panel.update(cx, |panel, cx| panel.select(shown, window, cx));
                    }
                }
                workspace.focus_panel_with_id(panel_id, window, cx);
            },
        );
    }

    fn detach_tab(
        &mut self,
        tab: SharedString,
        position: DockPosition,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(detached) = self
            .tabs
            .iter()
            .find(|panel| panel.tab_id() == tab)
            .cloned()
        else {
            return;
        };
        change_layout(
            self,
            window,
            cx,
            {
                let detached = detached.clone();
                move |layout| layout.separate(&detached)
            },
            move |workspace, panels, window, cx| {
                // The rest of the group keeps its place on its own: a group
                // whose first tab left takes over its old panel's placement.
                workspace.set_panel_dock_position(detached.key(), position, cx);
                sync_panels(workspace, panels, window, cx);
                let Some(panel) = panels.read(cx).with_key(detached.key(), cx) else {
                    return;
                };
                if panel.read(cx).position != position {
                    workspace.move_panel_to_position(&panel, position, cx);
                }
                workspace.focus_panel_with_id(panel.entity_id(), window, cx);
            },
        );
    }
}

/// Changes the saved layout, syncs this window's panels with it (other windows
/// follow through their layout observers), then runs `then`. Deferred, since
/// syncing updates the panel asking, which is mid-update.
pub(super) fn change_layout(
    panel: &ExtensionPanel,
    window: &mut Window,
    cx: &mut App,
    change: impl FnOnce(&mut PanelLayout) + 'static,
    then: impl FnOnce(&mut Workspace, &Entity<WorkspacePanels>, &mut Window, &mut Context<Workspace>)
    + 'static,
) {
    let workspace = panel.workspace.clone();
    let workspace_panels = panel.workspace_panels.clone();
    window.defer(cx, move |window, cx| {
        cx.update_global::<PanelLayout, _>(|layout, cx| {
            change(layout);
            layout.save(cx);
        });
        workspace
            .update(cx, |workspace, cx| {
                let Some(panels) = workspace_panels.upgrade() else {
                    return;
                };
                sync_panels(workspace, &panels, window, cx);
                then(workspace, &panels, window, cx);
            })
            .log_err();
    });
}
