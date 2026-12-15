use std::{cmp, collections::BTreeMap, sync::Arc};

use anyhow::Context as _;
use client::{Client, accounts::CollabAccount};
use db::kvp::KeyValueStore;
use fuzzy_nucleo::{StringMatch, StringMatchCandidate};
use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, InteractiveElement,
    IntoElement, ParentElement, PromptLevel, Render, Styled, Subscription, Task, WeakEntity,
    Window, actions, rems,
};
use picker::{Picker, PickerDelegate};
use project::ProjectGroupKey;
use serde::{Deserialize, Serialize};
use ui::{HighlightedLabel, ListItem, ListItemSpacing, prelude::*};
use util::ResultExt;
use workspace::{
    ModalView, MultiWorkspace, OpenMode, SerializedProjectGroup, Workspace,
    with_active_or_new_workspace,
};

mod open_modal;
mod rename_modal;
mod save_modal;

pub use open_modal::OpenWorkspaceGroupModal;

pub use rename_modal::RenameWorkspaceGroupModal;

pub use save_modal::SaveWorkspaceGroupModal;

const INDEX_KEY: &str = "workspace_groups";
const BINDINGS_KEY: &str = "workspace_group_account_bindings";

actions!(
    workspace_groups,
    [
        /// Save the currently open projects as a named workspace group.
        SaveWorkspaceGroup,
        /// Open a saved workspace group in a new window.
        OpenWorkspaceGroup,
        /// Overwrite the window's active group with the current set of projects.
        UpdateCurrentWorkspaceGroup,
        /// Rename the window's active workspace group.
        RenameCurrentWorkspaceGroup,
        /// Bind the currently active collab account to the window's workspace group.
        BindWorkspaceGroupAccount,
        /// Remove any collab account binding for the window's workspace group.
        UnbindWorkspaceGroupAccount,
    ]
);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NamedWorkspaceGroup {
    pub name: String,
    pub key: SerializedProjectGroup,
}

fn load_map(kvp: &KeyValueStore) -> BTreeMap<String, SerializedProjectGroup> {
    let Ok(Some(raw)) = kvp.read_kvp(INDEX_KEY) else {
        return BTreeMap::new();
    };
    serde_json::from_str(&raw).unwrap_or_default()
}

pub fn list_groups(kvp: &KeyValueStore) -> Vec<NamedWorkspaceGroup> {
    load_map(kvp)
        .into_iter()
        .map(|(name, key)| NamedWorkspaceGroup { name, key })
        .collect()
}

async fn save_group_async(
    kvp: KeyValueStore,
    name: String,
    key: SerializedProjectGroup,
) -> anyhow::Result<()> {
    let mut map = load_map(&kvp);
    map.insert(name, key);
    let json = serde_json::to_string(&map).context("serialize workspace groups")?;
    kvp.write_kvp(INDEX_KEY.to_string(), json).await
}

async fn delete_group_async(kvp: KeyValueStore, name: String) -> anyhow::Result<bool> {
    let mut map = load_map(&kvp);
    let existed = map.remove(&name).is_some();
    if existed {
        let json = serde_json::to_string(&map).context("serialize workspace groups")?;
        kvp.write_kvp(INDEX_KEY.to_string(), json).await?;
        let mut bindings = load_bindings(&kvp);
        if bindings.remove(&name).is_some() {
            write_bindings(&kvp, &bindings).await.log_err();
        }
    }
    Ok(existed)
}

async fn rename_group_async(
    kvp: KeyValueStore,
    old_name: String,
    new_name: String,
) -> anyhow::Result<bool> {
    if old_name == new_name {
        return Ok(true);
    }
    let mut map = load_map(&kvp);
    let Some(key) = map.remove(&old_name) else {
        return Ok(false);
    };
    map.insert(new_name.clone(), key);
    let json = serde_json::to_string(&map).context("serialize workspace groups")?;
    kvp.write_kvp(INDEX_KEY.to_string(), json).await?;
    let mut bindings = load_bindings(&kvp);
    if let Some(account_id) = bindings.remove(&old_name) {
        bindings.insert(new_name, account_id);
        write_bindings(&kvp, &bindings).await.log_err();
    }
    Ok(true)
}

fn load_bindings(kvp: &KeyValueStore) -> BTreeMap<String, String> {
    let Ok(Some(raw)) = kvp.read_kvp(BINDINGS_KEY) else {
        return BTreeMap::new();
    };
    serde_json::from_str(&raw).unwrap_or_default()
}

async fn write_bindings(
    kvp: &KeyValueStore,
    bindings: &BTreeMap<String, String>,
) -> anyhow::Result<()> {
    let json = serde_json::to_string(bindings).context("serialize workspace group bindings")?;
    kvp.write_kvp(BINDINGS_KEY.to_string(), json).await
}

pub fn binding_for(kvp: &KeyValueStore, group_name: &str) -> Option<String> {
    load_bindings(kvp).remove(group_name)
}

async fn set_binding_async(
    kvp: KeyValueStore,
    group_name: String,
    account_id: String,
) -> anyhow::Result<()> {
    let mut bindings = load_bindings(&kvp);
    bindings.insert(group_name, account_id);
    write_bindings(&kvp, &bindings).await
}

async fn clear_binding_async(kvp: KeyValueStore, group_name: String) -> anyhow::Result<bool> {
    let mut bindings = load_bindings(&kvp);
    if bindings.remove(&group_name).is_none() {
        return Ok(false);
    }
    write_bindings(&kvp, &bindings).await?;
    Ok(true)
}

pub fn init(cx: &mut App) {
    cx.on_action(|_: &SaveWorkspaceGroup, cx| {
        handle_save(cx);
    });
    cx.on_action(|_: &OpenWorkspaceGroup, cx| {
        handle_open(cx);
    });
    cx.on_action(|_: &UpdateCurrentWorkspaceGroup, cx| {
        handle_update_current(cx);
    });
    cx.on_action(|_: &RenameCurrentWorkspaceGroup, cx| {
        handle_rename_current(cx);
    });
    cx.on_action(|_: &BindWorkspaceGroupAccount, cx| {
        handle_bind_account(cx);
    });
    cx.on_action(|_: &UnbindWorkspaceGroupAccount, cx| {
        handle_unbind_account(cx);
    });
}

fn active_multi_workspace(cx: &App) -> Option<gpui::WindowHandle<MultiWorkspace>> {
    cx.active_window()
        .and_then(|w| w.downcast::<MultiWorkspace>())
}

fn handle_update_current(cx: &mut App) {
    let Some(handle) = active_multi_workspace(cx) else {
        return;
    };
    cx.defer(move |cx| {
        let Ok(pair) = handle.update(cx, |mw, _, _| {
            let name = mw.workspace_group_name()?.to_owned();
            let key: ProjectGroupKey = mw.project_group_keys().into_iter().next()?;
            Some((name, SerializedProjectGroup::from_group(&key, true)))
        }) else {
            return;
        };
        let Some((name, key)) = pair else { return };
        let kvp = KeyValueStore::global(cx);
        cx.background_spawn(async move {
            save_group_async(kvp, name, key).await.log_err();
        })
        .detach();
    });
}

fn handle_rename_current(cx: &mut App) {
    let Some(handle) = active_multi_workspace(cx) else {
        return;
    };
    cx.defer(move |cx| {
        handle
            .update(cx, |mw, window, cx| {
                let Some(old_name) = mw.workspace_group_name().map(str::to_owned) else {
                    return;
                };
                let workspace = mw.workspace().clone();
                let mw_handle = cx.entity().downgrade();
                workspace.update(cx, |workspace, cx| {
                    let focus_handle = workspace.focus_handle(cx);
                    workspace.toggle_modal(window, cx, move |window, cx| {
                        RenameWorkspaceGroupModal::new(
                            old_name,
                            mw_handle,
                            focus_handle,
                            window,
                            cx,
                        )
                    });
                });
            })
            .log_err();
    });
}

fn handle_bind_account(cx: &mut App) {
    let Some(handle) = active_multi_workspace(cx) else {
        return;
    };
    let client = Client::global(cx);
    let Some(account_id) = client.active_account_id() else {
        log::warn!("bind_workspace_group_account: no active collab account");
        return;
    };
    cx.defer(move |cx| {
        let Ok(group_name) =
            handle.update(cx, |mw, _, _| mw.workspace_group_name().map(str::to_owned))
        else {
            return;
        };
        let Some(group_name) = group_name else {
            log::warn!("bind_workspace_group_account: current window has no workspace group");
            return;
        };
        let kvp = KeyValueStore::global(cx);
        cx.background_spawn(async move {
            set_binding_async(kvp, group_name, account_id)
                .await
                .log_err();
        })
        .detach();
    });
}

fn handle_unbind_account(cx: &mut App) {
    let Some(handle) = active_multi_workspace(cx) else {
        return;
    };
    cx.defer(move |cx| {
        let Ok(group_name) =
            handle.update(cx, |mw, _, _| mw.workspace_group_name().map(str::to_owned))
        else {
            return;
        };
        let Some(group_name) = group_name else {
            return;
        };
        let kvp = KeyValueStore::global(cx);
        cx.background_spawn(async move {
            clear_binding_async(kvp, group_name).await.log_err();
        })
        .detach();
    });
}

fn handle_save(cx: &mut App) {
    let Some(window) = cx.active_window() else {
        return;
    };
    let Some(multi_workspace) = window.downcast::<MultiWorkspace>() else {
        return;
    };
    cx.defer(move |cx| {
        multi_workspace
            .update(cx, |mw, window, cx| {
                let keys: Vec<ProjectGroupKey> = mw.project_group_keys();
                if keys.is_empty() {
                    return;
                }
                let serialized: Vec<SerializedProjectGroup> = keys
                    .iter()
                    .map(|k| SerializedProjectGroup::from_group(k, true))
                    .collect();
                let preset_name = mw.workspace_group_name().map(str::to_owned);
                let mw_handle = cx.entity().downgrade();
                let workspace = mw.workspace().clone();
                workspace.update(cx, |workspace, cx| {
                    let focus_handle = workspace.focus_handle(cx);
                    workspace.toggle_modal(window, cx, move |window, cx| {
                        SaveWorkspaceGroupModal::new(
                            serialized,
                            preset_name,
                            mw_handle,
                            focus_handle,
                            window,
                            cx,
                        )
                    });
                });
            })
            .log_err();
    });
}

fn handle_open(cx: &mut App) {
    with_active_or_new_workspace(cx, move |workspace, window, cx| {
        let weak = cx.entity().downgrade();
        let focus_handle = workspace.focus_handle(cx);
        workspace.toggle_modal(window, cx, move |window, cx| {
            OpenWorkspaceGroupModal::new(weak, focus_handle, window, cx)
        });
    });
}

// ============================= save modal =============================

// ============================= open modal =============================

// ============================= rename modal =============================
