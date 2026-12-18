//! Which extension panels exist, which are combined, and where that's saved.

use std::sync::Arc;

use db::kvp::KeyValueStore;
use extension_host::wasm_host::lathe::LatheDockSide;
use gpui::{App, AppContext as _, Global, SharedString, Task};
use serde::{Deserialize, Serialize};
use ui::prelude::*;
use util::ResultExt as _;
use workspace::dock::DockPosition;

use super::{AvailablePanel, TogglePanel, intern};

/// Identifies an extension panel across reloads and restarts.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PanelRef {
    pub(super) extension_id: Arc<str>,
    pub(super) panel_id: Arc<str>,
}

impl PanelRef {
    pub(super) fn of(available: &AvailablePanel) -> Self {
        Self {
            extension_id: available.extension_id.clone(),
            panel_id: available.panel.id.clone(),
        }
    }

    /// The workspace's key for the dock panel this is the first tab of.
    pub(super) fn key(&self) -> &'static str {
        intern(&format!(
            "LatheExtensionPanel:{}/{}",
            self.extension_id, self.panel_id
        ))
    }

    /// Names this tab to `detach_tab` when it's dragged out.
    pub(super) fn tab_id(&self) -> SharedString {
        format!("{}/{}", self.extension_id, self.panel_id).into()
    }

    pub(super) fn toggle_action(&self) -> TogglePanel {
        TogglePanel {
            extension_id: self.extension_id.to_string(),
            panel: self.panel_id.to_string(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum SavedSide {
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
pub(super) const FIRST_PRIORITY: u32 = 1000;

/// Which extension panels have been seen, and which the user combined.
/// Shared by every window and saved, so a combined panel stays combined and a
/// panel whose extension hasn't loaded yet still has a dock panel for the
/// workspace to restore.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct PanelLayout {
    /// Every extension panel seen, oldest first, with the dock it asked for.
    /// The order fixes each one's dock button order.
    pub(super) known: Vec<(PanelRef, SavedSide)>,
    /// Panels shown together, two or more to a group, in tab order.
    pub(super) combined: Vec<Vec<PanelRef>>,
}

impl Global for PanelLayout {}

/// The layout's latest background write, which the next one waits for.
#[derive(Default)]
pub(super) struct LayoutWrites(Option<Task<()>>);

impl Global for LayoutWrites {}

impl PanelLayout {
    pub(super) const SCOPE: &str = "lathe_extension_panels";
    pub(super) const KEY: &str = "layout";

    pub(super) fn load(cx: &App) -> Self {
        KeyValueStore::global(cx)
            .scoped(Self::SCOPE)
            .read(Self::KEY)
            .log_err()
            .flatten()
            .and_then(|json| serde_json::from_str(&json).log_err())
            .unwrap_or_default()
    }

    /// Writes the layout in the background. Each write waits for the one
    /// before it, so a quick second change can't be overwritten by the first.
    pub(super) fn save(&self, cx: &mut App) {
        let Some(json) = serde_json::to_string(self).log_err() else {
            return;
        };
        let kvp = KeyValueStore::global(cx);
        cx.update_default_global::<LayoutWrites, _>(|writes, cx| {
            let previous = writes.0.take();
            writes.0 = Some(cx.background_spawn(async move {
                if let Some(previous) = previous {
                    previous.await;
                }
                kvp.scoped(Self::SCOPE)
                    .write(Self::KEY.to_string(), json)
                    .await
                    .log_err();
            }));
        });
    }

    /// Records panels it hasn't seen before.
    pub(super) fn learn(&mut self, available: &[AvailablePanel]) {
        for available in available {
            let panel = PanelRef::of(available);
            if !self.known.iter().any(|(known, _)| *known == panel) {
                self.known.push((panel, available.panel.dock.into()));
            }
        }
    }

    /// The tabs of each dock panel: every combined group, and every other
    /// known panel on its own, in the order they were first seen.
    pub(super) fn groups(&self) -> Vec<Vec<PanelRef>> {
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

    pub(super) fn side(&self, panel: &PanelRef) -> Option<SavedSide> {
        self.known
            .iter()
            .find(|(known, _)| known == panel)
            .map(|(_, side)| *side)
    }

    pub(super) fn priority(&self, panel: &PanelRef) -> u32 {
        let index = self
            .known
            .iter()
            .position(|(known, _)| known == panel)
            .unwrap_or(self.known.len());
        FIRST_PRIORITY.saturating_add(u32::try_from(index).unwrap_or(u32::MAX))
    }

    /// Moves `moved` into the group whose tabs are `target`, after its tabs.
    pub(super) fn combine(&mut self, target: &[PanelRef], moved: &[PanelRef]) {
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
    pub(super) fn separate(&mut self, panel: &PanelRef) {
        for group in &mut self.combined {
            group.retain(|grouped| grouped != panel);
        }
        self.combined.retain(|group| group.len() > 1);
    }
}
