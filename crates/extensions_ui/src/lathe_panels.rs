//! Dock panels from Lathe extensions.
//!
//! Every extension panel is a dock panel of its own, with its own button,
//! placement and size. Dropping one panel's button on another's combines them
//! into one panel with tabs, and dragging a tab out to a dock splits it off
//! again. The workspace keys placement and sizes by `Panel::instance_key`,
//! which here comes from a panel's first tab, so a panel keeps its place
//! across restarts and extension reloads.

use std::sync::Arc;

use extension_host::ExtensionStore;
use extension_host::wasm_host::lathe::LathePanel;
use gpui::{
    App, AppContext as _, Context, Entity, EntityId, Global, SharedString, Subscription, Window,
};
use schemars::JsonSchema;
use serde::Deserialize;
use ui::{IconName, prelude::*};
use util::ResultExt as _;
use workspace::Workspace;
use workspace::dock::DockPosition;

use crate::lathe_preview::ObserveAvailability;

mod layout;
mod panel;

use layout::*;
use panel::*;

/// Opens an extension's panel, or closes it if it's showing.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, JsonSchema, gpui::Action)]
#[action(namespace = extension)]
#[serde(deny_unknown_fields)]
pub struct TogglePanel {
    /// The id of the extension that registered the panel.
    pub extension_id: String,
    /// The panel's id within that extension.
    pub panel: String,
}

/// A panel an extension registered, with the extension's name for titles.
#[derive(Clone, Debug, PartialEq)]
pub struct AvailablePanel {
    pub extension_id: Arc<str>,
    pub extension_name: SharedString,
    pub panel: LathePanel,
}

impl AvailablePanel {
    fn is(&self, panel: &PanelRef) -> bool {
        self.extension_id == panel.extension_id && self.panel.id == panel.panel_id
    }

    /// The icon without its tone. The dock button can't color its icon.
    fn icon(&self) -> IconName {
        self.panel
            .icon
            .as_deref()
            .and_then(crate::lathe_view_renderer::icon_name)
            .unwrap_or(IconName::Blocks)
    }

    fn icon_color(&self) -> Color {
        self.panel.icon.as_deref().map_or(Color::Default, |spec| {
            crate::lathe_view_renderer::icon_color(spec, Color::Default)
        })
    }
}

/// What panels need from the extension store. Tests swap in their own.
#[derive(Clone)]
pub struct PanelBackend {
    pub panels: Arc<dyn Fn(&App) -> Vec<AvailablePanel>>,
    pub observe: ObserveAvailability,
}

impl Global for PanelBackend {}

pub(crate) fn init(cx: &mut App) {
    cx.set_global(PanelBackend {
        panels: Arc::new(|cx| {
            let Some(store) = ExtensionStore::try_global(cx) else {
                return Vec::new();
            };
            store
                .read(cx)
                .lathe_panels()
                .map(|(manifest, panel)| AvailablePanel {
                    extension_id: manifest.id.clone(),
                    extension_name: manifest.name.clone().into(),
                    panel: panel.clone(),
                })
                .collect()
        }),
        observe: Arc::new(|callback, cx| {
            let store = ExtensionStore::try_global(cx)?;
            Some(cx.observe(&store, move |_, cx| callback(cx)))
        }),
    });
    cx.set_global(PanelLayout::load(cx));
    register(cx);
}

/// Registers the palette entries, the toggle action and every workspace's
/// panels. Separate from [`init`] so tests can install their own backend.
pub(crate) fn register(cx: &mut App) {
    if !cx.has_global::<PanelLayout>() {
        cx.set_global(PanelLayout::default());
    }
    command_palette_hooks::register_extra_commands(cx, |cx| {
        let Some(backend) = cx.try_global::<PanelBackend>() else {
            return Vec::new();
        };
        (backend.panels)(cx)
            .into_iter()
            .map(|available| command_palette_hooks::ExtraCommand {
                name: format!(
                    "{}: Toggle {}",
                    available.extension_name, available.panel.title
                )
                .into(),
                action: Box::new(PanelRef::of(&available).toggle_action()),
            })
            .collect()
    });
    command_palette_hooks::CommandPaletteFilter::update_global(cx, |filter, _| {
        filter.hide_action_types(&[std::any::TypeId::of::<TogglePanel>()]);
    });
    cx.observe_new(|workspace: &mut Workspace, window, cx| {
        let Some(window) = window else {
            return;
        };
        let Some(backend) = cx.try_global::<PanelBackend>().cloned() else {
            return;
        };
        let panels = cx.new(|_| WorkspacePanels {
            backend: backend.clone(),
            panels: Vec::new(),
            _subscriptions: Vec::new(),
        });
        sync_panels(workspace, &panels, window, cx);

        let availability = (backend.observe)(
            Box::new({
                let workspace = cx.weak_entity();
                let panels = panels.downgrade();
                let window_handle = window.window_handle();
                move |cx| {
                    let (Some(workspace), Some(panels)) = (workspace.upgrade(), panels.upgrade())
                    else {
                        return;
                    };
                    window_handle
                        .update(cx, |_, window, cx| {
                            workspace.update(cx, |workspace, cx| {
                                sync_panels(workspace, &panels, window, cx)
                            })
                        })
                        .log_err();
                }
            }),
            cx,
        );
        let layout = cx.observe_global_in::<PanelLayout>(window, {
            let panels = panels.downgrade();
            move |workspace, window, cx| {
                if let Some(panels) = panels.upgrade() {
                    sync_panels(workspace, &panels, window, cx);
                }
            }
        });
        panels.update(cx, |panels, _| {
            panels._subscriptions.extend(availability);
            panels._subscriptions.push(layout);
        });

        // The action handler is what keeps this workspace's panel list alive.
        workspace.register_action(move |workspace, action: &TogglePanel, window, cx| {
            toggle_panel(workspace, &panels, action, window, cx)
        });
    })
    .detach();
}

/// One workspace's extension panels, one per group in the layout.
struct WorkspacePanels {
    backend: PanelBackend,
    panels: Vec<Entity<ExtensionPanel>>,
    _subscriptions: Vec<Subscription>,
}

impl WorkspacePanels {
    fn find(&self, panel_id: EntityId) -> Option<&Entity<ExtensionPanel>> {
        self.panels
            .iter()
            .find(|panel| panel.entity_id() == panel_id)
    }

    fn containing(&self, tab: &PanelRef, cx: &App) -> Option<Entity<ExtensionPanel>> {
        self.panels
            .iter()
            .find(|panel| panel.read(cx).tabs.contains(tab))
            .cloned()
    }

    fn with_key(&self, key: &str, cx: &App) -> Option<Entity<ExtensionPanel>> {
        self.panels
            .iter()
            .find(|panel| panel.read(cx).key == key)
            .cloned()
    }
}

/// Brings the workspace's dock panels in line with the layout and with which
/// extension panels are registered right now.
fn sync_panels(
    workspace: &mut Workspace,
    panels: &Entity<WorkspacePanels>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let available = (panels.read(cx).backend.panels)(cx);
    // Only touched when there's something new: updating the layout notifies
    // its observers, which sync again.
    let has_new = available.iter().any(|available| {
        cx.global::<PanelLayout>()
            .side(&PanelRef::of(available))
            .is_none()
    });
    if has_new {
        cx.update_global::<PanelLayout, _>(|layout, cx| {
            layout.learn(&available);
            layout.save(cx);
        });
    }
    let layout = cx.global::<PanelLayout>().clone();

    let mut existing = panels.read(cx).panels.clone();
    // Each panel's tabs before this sync, so a group whose first tab changed
    // (and with it the key its placement and size are saved under) can take
    // them over from the panel it was.
    let before = existing
        .iter()
        .map(|panel| (panel.clone(), panel.read(cx).tabs.clone()))
        .collect::<Vec<_>>();
    let mut kept = Vec::new();
    for tabs in layout.groups() {
        let Some(anchor) = tabs.first() else {
            continue;
        };
        let key = anchor.key();
        let shown = tabs
            .iter()
            .filter_map(|tab| available.iter().find(|available| available.is(tab)))
            .cloned()
            .collect::<Vec<_>>();
        match existing.iter().position(|panel| panel.read(cx).key == key) {
            Some(index) => {
                let panel = existing.remove(index);
                panel.update(cx, |panel, cx| panel.set_tabs(tabs, shown, window, cx));
                kept.push(panel);
            }
            None => {
                let was = before
                    .iter()
                    .find(|(_, tabs)| tabs.contains(anchor))
                    .map(|(panel, _)| panel.clone());
                // The dock it's in, which a move between docks may not have
                // told the panel itself.
                let inherited = was.as_ref().and_then(|was| {
                    workspace.all_docks().into_iter().find_map(|dock| {
                        let dock = dock.read(cx);
                        dock.panel_index_for_id(was.entity_id())
                            .map(|_| (dock.position(), dock.stored_panel_size_state(was)))
                    })
                });
                let position = inherited
                    .map(|(position, _)| position)
                    .or_else(|| layout.side(anchor).map(DockPosition::from))
                    .unwrap_or(DockPosition::Right);
                if inherited.is_some() {
                    workspace.set_panel_dock_position(key, position, cx);
                }
                let priority = layout.priority(anchor);
                let workspace_handle = cx.weak_entity();
                let workspace_panels = panels.downgrade();
                let panel = cx.new(|cx| {
                    ExtensionPanel::new(
                        key,
                        priority,
                        position,
                        workspace_handle,
                        workspace_panels,
                        cx,
                    )
                });
                panel.update(cx, |panel, cx| panel.set_tabs(tabs, shown, window, cx));
                workspace.add_panel(panel.clone(), window, cx);
                if let Some((_, Some(size))) = inherited {
                    workspace.dock_at_position(position).update(cx, |dock, cx| {
                        dock.set_panel_size_state(&panel, size, cx);
                    });
                    workspace.persist_panel_size_state(key, size, cx);
                }
                kept.push(panel);
            }
        }
    }
    for gone in existing {
        workspace.remove_panel(&gone, window, cx);
    }
    panels.update(cx, |panels, _| panels.panels = kept);
}

/// Closes the panel if it's showing; otherwise selects its tab, opens the
/// dock and focuses it. Running it from the palette means the palette has
/// focus, so this goes by what's showing rather than by focus.
fn toggle_panel(
    workspace: &mut Workspace,
    panels: &Entity<WorkspacePanels>,
    action: &TogglePanel,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let tab = PanelRef {
        extension_id: action.extension_id.as_str().into(),
        panel_id: action.panel.as_str().into(),
    };
    let available = (panels.read(cx).backend.panels)(cx)
        .into_iter()
        .any(|available| available.is(&tab));
    let panel = panels.read(cx).containing(&tab, cx);
    let Some(panel) = panel.filter(|_| available) else {
        workspace.show_error(
            format!(
                "{}'s panel {:?} isn't available: the extension isn't loaded, or isn't \
                 allowed to show views",
                action.extension_id, action.panel
            ),
            cx,
        );
        return;
    };
    let showing = panel.read(cx).active && panel.read(cx).selected.as_ref() == Some(&tab);
    if showing {
        workspace.close_panel_with_id(panel.entity_id(), window, cx);
        return;
    }
    panel.update(cx, |panel, cx| panel.select(tab, window, cx));
    workspace.focus_panel_with_id(panel.entity_id(), window, cx);
}

/// The dock asks for `&'static str` names and tooltips, but extension panels
/// and their titles come from extensions at runtime. Each distinct string is
/// leaked once and reused, so the leak is bounded by the panels extensions
/// have ever registered.
fn intern(text: &str) -> &'static str {
    static INTERNED: std::sync::LazyLock<parking_lot::Mutex<collections::HashSet<&'static str>>> =
        std::sync::LazyLock::new(Default::default);
    let mut interned = INTERNED.lock();
    if let Some(text) = interned.get(text) {
        return text;
    }
    let text: &'static str = Box::leak(text.to_owned().into_boxed_str());
    interned.insert(text);
    text
}

#[cfg(test)]
mod tests;
