//! Dock panels from Lathe extensions.
//!
//! Every extension panel is a dock panel of its own, with its own button,
//! placement and size. Dropping one panel's button on another's combines them
//! into one panel with tabs, and dragging a tab out to a dock splits it off
//! again. The workspace keys placement and sizes by `Panel::instance_key`,
//! which here comes from a panel's first tab, so a panel keeps its place
//! across restarts and extension reloads.

use std::sync::Arc;

use db::kvp::KeyValueStore;
use extension_host::ExtensionStore;
use extension_host::wasm_host::lathe::{LatheDockSide, LathePanel};
use gpui::{
    Action, App, AppContext as _, Context, Entity, EntityId, EventEmitter, FocusHandle, Focusable,
    Global, IntoElement, Pixels, Render, SharedString, Subscription, WeakEntity, Window, px,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use ui::{Button, IconName, Label, LabelSize, prelude::*, v_flex};
use util::ResultExt as _;
use workspace::Workspace;
use workspace::dock::{DockPosition, DraggedPanelTab, Panel, PanelDrop, PanelEvent};

use crate::lathe_preview::ObserveAvailability;
use crate::lathe_ui::GlobalExtensionViews;
use crate::lathe_view_renderer::ExtensionViewHost;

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

/// Identifies an extension panel across reloads and restarts.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PanelRef {
    extension_id: Arc<str>,
    panel_id: Arc<str>,
}

impl PanelRef {
    fn of(available: &AvailablePanel) -> Self {
        Self {
            extension_id: available.extension_id.clone(),
            panel_id: available.panel.id.clone(),
        }
    }

    /// The workspace's key for the dock panel this is the first tab of.
    fn key(&self) -> &'static str {
        intern(&format!(
            "LatheExtensionPanel:{}/{}",
            self.extension_id, self.panel_id
        ))
    }

    /// Names this tab to `detach_tab` when it's dragged out.
    fn tab_id(&self) -> SharedString {
        format!("{}/{}", self.extension_id, self.panel_id).into()
    }

    fn toggle_action(&self) -> TogglePanel {
        TogglePanel {
            extension_id: self.extension_id.to_string(),
            panel: self.panel_id.to_string(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum SavedSide {
    Left,
    Right,
    Bottom,
}

impl From<LatheDockSide> for SavedSide {
    fn from(side: LatheDockSide) -> Self {
        match side {
            LatheDockSide::Left => Self::Left,
            LatheDockSide::Right => Self::Right,
            LatheDockSide::Bottom => Self::Bottom,
        }
    }
}

impl From<SavedSide> for DockPosition {
    fn from(side: SavedSide) -> Self {
        match side {
            SavedSide::Left => DockPosition::Left,
            SavedSide::Right => DockPosition::Right,
            SavedSide::Bottom => DockPosition::Bottom,
        }
    }
}

/// Activation priorities must be unique across all panels (the dock panics
/// in debug builds otherwise). Zed's and Lathe's own panels use 0 to 9 and
/// 200, so extension panels count up from here.
const FIRST_PRIORITY: u32 = 1000;

/// Which extension panels have been seen, and which the user combined.
/// Shared by every window and saved, so a combined panel stays combined and a
/// panel whose extension hasn't loaded yet still has a dock panel for the
/// workspace to restore.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct PanelLayout {
    /// Every extension panel seen, oldest first, with the dock it asked for.
    /// The order fixes each one's dock button order.
    known: Vec<(PanelRef, SavedSide)>,
    /// Panels shown together, two or more to a group, in tab order.
    combined: Vec<Vec<PanelRef>>,
}

impl Global for PanelLayout {}

impl PanelLayout {
    const SCOPE: &str = "lathe_extension_panels";
    const KEY: &str = "layout";

    fn load(cx: &App) -> Self {
        KeyValueStore::global(cx)
            .scoped(Self::SCOPE)
            .read(Self::KEY)
            .log_err()
            .flatten()
            .and_then(|json| serde_json::from_str(&json).log_err())
            .unwrap_or_default()
    }

    fn save(&self, cx: &mut App) {
        let Some(json) = serde_json::to_string(self).log_err() else {
            return;
        };
        let kvp = KeyValueStore::global(cx);
        cx.background_spawn(async move {
            kvp.scoped(Self::SCOPE)
                .write(Self::KEY.to_string(), json)
                .await
        })
        .detach_and_log_err(cx);
    }

    /// Records panels it hasn't seen before.
    fn learn(&mut self, available: &[AvailablePanel]) {
        for available in available {
            let panel = PanelRef::of(available);
            if !self.known.iter().any(|(known, _)| *known == panel) {
                self.known.push((panel, available.panel.dock.into()));
            }
        }
    }

    /// The tabs of each dock panel: every combined group, and every other
    /// known panel on its own, in the order they were first seen.
    fn groups(&self) -> Vec<Vec<PanelRef>> {
        let mut groups = Vec::new();
        for (panel, _) in &self.known {
            match self.combined.iter().find(|group| group.contains(panel)) {
                Some(group) if group.first() == Some(panel) => groups.push(group.clone()),
                Some(_) => {}
                None => groups.push(vec![panel.clone()]),
            }
        }
        groups
    }

    fn side(&self, panel: &PanelRef) -> Option<SavedSide> {
        self.known
            .iter()
            .find(|(known, _)| known == panel)
            .map(|(_, side)| *side)
    }

    fn priority(&self, panel: &PanelRef) -> u32 {
        let index = self
            .known
            .iter()
            .position(|(known, _)| known == panel)
            .unwrap_or(self.known.len());
        FIRST_PRIORITY.saturating_add(u32::try_from(index).unwrap_or(u32::MAX))
    }

    /// Moves `moved` into the group whose tabs are `target`, after its tabs.
    fn combine(&mut self, target: &[PanelRef], moved: &[PanelRef]) {
        let Some(anchor) = target.first() else {
            return;
        };
        for group in &mut self.combined {
            group.retain(|panel| !moved.contains(panel));
        }
        match self
            .combined
            .iter_mut()
            .find(|group| group.contains(anchor))
        {
            Some(group) => group.extend(moved.iter().cloned()),
            None => self
                .combined
                .push(target.iter().chain(moved).cloned().collect()),
        }
        self.combined.retain(|group| group.len() > 1);
    }

    /// Takes `panel` out of its group, so it gets a dock panel of its own.
    fn separate(&mut self, panel: &PanelRef) {
        for group in &mut self.combined {
            group.retain(|grouped| grouped != panel);
        }
        self.combined.retain(|group| group.len() > 1);
    }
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
                let position = layout
                    .side(anchor)
                    .map(DockPosition::from)
                    .unwrap_or(DockPosition::Right);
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

/// One dock panel: a single extension panel, or several the user combined,
/// shown as tabs.
pub struct ExtensionPanel {
    key: &'static str,
    priority: u32,
    tabs: Vec<PanelRef>,
    /// The tabs whose extension has the panel registered right now.
    shown: Vec<AvailablePanel>,
    selected: Option<PanelRef>,
    /// The selected panel's view, only while the dock shows this panel, so
    /// extensions hear `view-hidden` when it's closed.
    host: Option<Entity<ExtensionViewHost>>,
    active: bool,
    position: DockPosition,
    entity_id: EntityId,
    focus_handle: FocusHandle,
    workspace: WeakEntity<Workspace>,
    workspace_panels: WeakEntity<WorkspacePanels>,
}

impl ExtensionPanel {
    fn new(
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

    fn set_tabs(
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

    fn select(&mut self, tab: PanelRef, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected.as_ref() == Some(&tab) {
            return;
        }
        self.selected = Some(tab);
        self.update_host(window, cx);
        cx.notify();
    }

    /// Shows the selected panel's view while this panel is visible, and
    /// nothing otherwise.
    fn update_host(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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

    fn selected_panel(&self) -> Option<&AvailablePanel> {
        let selected = self.selected.as_ref()?;
        self.shown.iter().find(|shown| shown.is(selected))
    }

    /// The tabs a drop would move into this panel, if it's one this panel
    /// takes.
    fn dropped_tabs(&self, drop: &PanelDrop, cx: &App) -> Option<Vec<PanelRef>> {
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

    fn render_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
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
        let selected = moved.first().cloned();
        let panel_id = self.entity_id;
        let workspace = self.workspace.clone();
        let workspace_panels = self.workspace_panels.clone();
        // Syncing updates this panel, which is mid-update here.
        window.defer(cx, move |window, cx| {
            cx.update_global::<PanelLayout, _>(|layout, cx| {
                layout.combine(&target, &moved);
                layout.save(cx);
            });
            workspace
                .update(cx, |workspace, cx| {
                    let Some(panels) = workspace_panels.upgrade() else {
                        return;
                    };
                    sync_panels(workspace, &panels, window, cx);
                    if let (Some(panel), Some(selected)) =
                        (panels.read(cx).find(panel_id).cloned(), selected)
                    {
                        panel.update(cx, |panel, cx| panel.select(selected, window, cx));
                    }
                    workspace.focus_panel_with_id(panel_id, window, cx);
                })
                .log_err();
        });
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
        // When the first tab leaves, the rest become a panel with a new key,
        // which should stay where the group was.
        let new_first = (self.tabs.first() == Some(&detached))
            .then(|| self.tabs.get(1).cloned())
            .flatten();
        let group_position = self.position;
        let workspace = self.workspace.clone();
        let workspace_panels = self.workspace_panels.clone();
        window.defer(cx, move |window, cx| {
            cx.update_global::<PanelLayout, _>(|layout, cx| {
                layout.separate(&detached);
                layout.save(cx);
            });
            workspace
                .update(cx, |workspace, cx| {
                    let Some(panels) = workspace_panels.upgrade() else {
                        return;
                    };
                    if let Some(new_first) = &new_first {
                        workspace.set_panel_dock_position(new_first.key(), group_position, cx);
                    }
                    workspace.set_panel_dock_position(detached.key(), position, cx);
                    sync_panels(workspace, &panels, window, cx);
                    let Some(panel) = panels.read(cx).with_key(detached.key(), cx) else {
                        return;
                    };
                    if panel.read(cx).position != position {
                        workspace.move_panel_to_position(&panel, position, cx);
                    }
                    workspace.focus_panel_with_id(panel.entity_id(), window, cx);
                })
                .log_err();
        });
    }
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
