use std::time::Duration;

use db::kvp::KeyValueStore;
use gpui::{App, Context, Window};
use serde::{Deserialize, Serialize};
use util::ResultExt as _;

use super::{DockSplit, MIN_FRACTION};
use crate::Workspace;
use crate::dock::{Dock, DockPosition};

const DOCK_SPLIT_KEY: &str = "dock_split";
const PERSIST_DEBOUNCE: Duration = Duration::from_millis(300);

/// Panels are stored by persistent name: indices shift as panels register.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(in crate::dock) struct PersistedDockSplit {
    primary: String,
    secondary: String,
    fraction: f32,
}

fn storage_key(workspace_id: i64, position: DockPosition) -> String {
    format!("{workspace_id}:{}", position.label())
}

impl Dock {
    fn persisted_split(&self, cx: &App) -> Option<PersistedDockSplit> {
        let split = self.split?;
        Some(PersistedDockSplit {
            primary: self.active_panel()?.persistent_name(cx).to_string(),
            secondary: self
                .panel_entries
                .get(split.panel_index)?
                .panel
                .persistent_name(cx)
                .to_string(),
            fraction: split.fraction,
        })
    }

    /// Debounced, since dragging the divider changes the fraction every frame.
    /// Uses the id cached by `load_persisted_split` rather than reading the
    /// workspace, which is often mid-update when the split changes.
    pub(super) fn persist_split(&mut self, cx: &mut Context<Self>) {
        let Some(workspace_id) = self.split_workspace_id else {
            return;
        };
        let key = storage_key(i64::from(workspace_id), self.position);
        let split = self.persisted_split(cx);
        let kvp = KeyValueStore::global(cx);
        self._persist_split_task = Some(cx.spawn(async move |_, cx| {
            cx.background_executor().timer(PERSIST_DEBOUNCE).await;
            let scope = kvp.scoped(DOCK_SPLIT_KEY);
            let result = match split {
                Some(split) => match serde_json::to_string(&split) {
                    Ok(json) => scope.write(key, json).await,
                    Err(error) => Err(error.into()),
                },
                None => scope.delete(key).await,
            };
            result.log_err();
        }));
    }

    /// Reads this workspace's saved split once. It is applied as soon as both
    /// of its panels have registered and the saved primary is the active panel.
    pub(crate) fn load_persisted_split(&mut self, workspace: &Workspace, cx: &mut Context<Self>) {
        let Some(workspace_id) = workspace.database_id() else {
            return;
        };
        if self.split_workspace_id == Some(workspace_id) {
            return;
        }
        self.split_workspace_id = Some(workspace_id);
        self.pending_split = KeyValueStore::global(cx)
            .scoped(DOCK_SPLIT_KEY)
            .read(&storage_key(i64::from(workspace_id), self.position))
            .log_err()
            .flatten()
            .and_then(|json| serde_json::from_str::<PersistedDockSplit>(&json).log_err());
    }

    pub(in crate::dock) fn apply_pending_split(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(pending) = self.pending_split.as_ref() else {
            return;
        };
        if self.split.is_some()
            || self
                .active_panel()
                .is_none_or(|panel| panel.persistent_name(cx) != pending.primary)
        {
            return;
        }
        let Some(panel_index) = self
            .panel_entries
            .iter()
            .position(|entry| entry.panel.persistent_name(cx) == pending.secondary)
        else {
            return;
        };
        if Some(panel_index) == self.active_panel_index {
            self.pending_split = None;
            return;
        }
        self.split = Some(DockSplit {
            panel_index,
            fraction: pending.fraction.clamp(MIN_FRACTION, 1. - MIN_FRACTION),
        });
        self.pending_split = None;
        if self.is_open
            && let Some(panel) = self.split_panel()
        {
            panel.set_active(true, window, cx);
        }
        cx.notify();
    }
}
