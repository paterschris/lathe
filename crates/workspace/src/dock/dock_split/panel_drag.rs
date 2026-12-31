use gpui::{App, Context, Render, Window, px};
use ui::prelude::*;

use super::DockSlot;
use crate::Workspace;
use crate::dock::DockPosition;

/// A panel being dragged from its status-bar button to a spot in a dock.
#[derive(Clone)]
pub(crate) struct DraggedPanel {
    pub(crate) panel_id: gpui::EntityId,
    pub(crate) icon: IconName,
    pub(crate) label: SharedString,
}

impl Render for DraggedPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .gap_1()
            .px_2()
            .py_1()
            .rounded_md()
            .elevation_2(cx)
            .child(Icon::new(self.icon).size(IconSize::Small))
            .child(Label::new(self.label.clone()).size(LabelSize::Small))
    }
}

/// One tab being dragged out of a panel that shows several, to a dock of its
/// own or onto another panel's button.
#[derive(Clone)]
pub struct DraggedPanelTab {
    /// The panel the tab is in.
    pub source: gpui::EntityId,
    /// Identifies the tab to the source panel's `detach_tab`.
    pub tab: SharedString,
    pub icon: IconName,
    pub label: SharedString,
}

impl DraggedPanelTab {
    /// Call when the drag starts, so the workspace shows the dock drop zones.
    pub fn begin(&self, cx: &mut App) {
        cx.set_global(ActivePanelDrag(Some(self.source), true));
    }
}

impl Render for DraggedPanelTab {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .gap_1()
            .px_2()
            .py_1()
            .rounded_md()
            .elevation_2(cx)
            .child(Icon::new(self.icon).size(IconSize::Small))
            .child(Label::new(self.label.clone()).size(LabelSize::Small))
    }
}

/// Which panel is being dragged, and whether it's one of its tabs, so the
/// workspace knows to show drop zones. GPUI does not expose the type of the
/// active drag, so this is set when a drag starts and cleared once no drag is
/// active.
#[derive(Default)]
pub(crate) struct ActivePanelDrag(Option<gpui::EntityId>, bool);

impl gpui::Global for ActivePanelDrag {}

impl ActivePanelDrag {
    pub(crate) fn start(panel_id: gpui::EntityId, cx: &mut App) {
        cx.set_global(Self(Some(panel_id), false));
    }
}

impl Workspace {
    /// Moves a panel to one half of a dock, from wherever it is now. A panel
    /// already in the target dock is rearranged in place; one in another dock
    /// changes docks first and lands in `slot` once the move completes.
    pub fn move_panel_to(
        &mut self,
        panel_id: gpui::EntityId,
        position: DockPosition,
        slot: DockSlot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((source_position, panel_index, panel)) =
            self.all_docks().into_iter().find_map(|dock| {
                let dock = dock.read(cx);
                let index = dock
                    .panel_entries
                    .iter()
                    .position(|entry| entry.panel.panel_id() == panel_id)?;
                Some((
                    dock.position,
                    index,
                    dock.panel_entries[index].panel.clone(),
                ))
            })
        else {
            return;
        };
        if !panel.position_is_valid(position, cx) {
            return;
        }
        let target = self.dock_at_position(position).clone();
        if source_position == position {
            target.update(cx, |dock, cx| {
                dock.place_panel(panel_index, slot, window, cx)
            });
        } else {
            target.update(cx, |dock, _| dock.set_pending_placement(panel_id, slot));
            self.move_panel_to_position(panel.as_ref(), position, cx);
        }
        self.serialize_workspace(window, cx);
    }

    /// Asks the panel a tab was dragged out of to move it to `position`.
    pub(crate) fn detach_panel_tab(
        &mut self,
        dragged: &DraggedPanelTab,
        position: DockPosition,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(source) = self
            .all_docks()
            .into_iter()
            .find_map(|dock| dock.read(cx).panel_for_id(dragged.source).cloned())
        else {
            return;
        };
        source.detach_tab(dragged.tab.clone(), position, window, cx);
    }

    /// Drop targets for a panel being dragged from the status bar: the two
    /// halves of each dock it can live in, laid out where those halves sit.
    pub(crate) fn render_panel_drop_zones(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (dragged_panel, dragging_tab) = cx
            .try_global::<ActivePanelDrag>()
            .and_then(|drag| Some((drag.0?, drag.1)))?;
        if !cx.has_active_drag() {
            // The drag ended without a drop. Cleared on the next frame rather
            // than here, since globals can't change mid-render.
            cx.defer(|cx| cx.set_global(ActivePanelDrag::default()));
            return None;
        }
        let panel = self
            .all_docks()
            .into_iter()
            .find_map(|dock| dock.read(cx).panel_for_id(dragged_panel).cloned())?;
        let colors = cx.theme().colors();
        let zone_bg = colors.panel_background.opacity(0.85);
        let zone_border = colors.border_focused;
        let hover_bg = colors.drop_target_background;

        let zone = |position: DockPosition, slot: DockSlot, cx: &mut Context<Self>| {
            let valid = panel.position_is_valid(position, cx);
            div()
                .id(SharedString::from(format!(
                    "panel-drop-{}-{slot:?}",
                    position.label()
                )))
                .flex_1()
                .m_1()
                .flex()
                .items_center()
                .justify_center()
                .rounded_md()
                .border_2()
                .border_color(zone_border)
                .bg(zone_bg)
                .when(!valid, |this| this.opacity(0.35))
                .child(
                    Label::new(slot.label(position))
                        .size(LabelSize::Small)
                        .color(if valid {
                            Color::Default
                        } else {
                            Color::Disabled
                        }),
                )
                .when(valid && dragging_tab, |this| {
                    this.drag_over::<DraggedPanelTab>(move |style, _, _, _| style.bg(hover_bg))
                        .on_drop(cx.listener(
                            move |workspace, dragged: &DraggedPanelTab, window, cx| {
                                cx.set_global(ActivePanelDrag::default());
                                workspace.detach_panel_tab(dragged, position, window, cx);
                            },
                        ))
                })
                .when(valid && !dragging_tab, |this| {
                    this.drag_over::<DraggedPanel>(move |style, _, _, _| style.bg(hover_bg))
                        .on_drop(cx.listener(
                            move |workspace, dragged: &DraggedPanel, window, cx| {
                                cx.set_global(ActivePanelDrag::default());
                                workspace.move_panel_to(
                                    dragged.panel_id,
                                    position,
                                    slot,
                                    window,
                                    cx,
                                );
                            },
                        ))
                })
        };

        // A tab becomes a panel of its own in the dock it's dropped on, rather
        // than taking a chosen half, so it gets one zone per dock.
        let side = |position: DockPosition, cx: &mut Context<Self>| {
            v_flex()
                .w(px(220.))
                .h_full()
                .child(zone(position, DockSlot::Primary, cx))
                .when(!dragging_tab, |this| {
                    this.child(zone(position, DockSlot::Secondary, cx))
                })
        };
        let left = side(DockPosition::Left, cx);
        let right = side(DockPosition::Right, cx);
        let bottom = h_flex()
            .h(px(140.))
            .w_full()
            .child(zone(DockPosition::Bottom, DockSlot::Primary, cx))
            .when(!dragging_tab, |this| {
                this.child(zone(DockPosition::Bottom, DockSlot::Secondary, cx))
            });

        Some(
            h_flex()
                .absolute()
                .inset_0()
                .p_1()
                .child(left)
                .child(
                    v_flex()
                        .flex_1()
                        .h_full()
                        .child(div().flex_1())
                        .child(bottom),
                )
                .child(right)
                .into_any_element(),
        )
    }
}
