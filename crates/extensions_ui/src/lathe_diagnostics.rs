//! Diagnostics for the Lathe extension API: reading what language servers
//! reported, and telling extensions when it changes.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use collections::{HashMap, HashSet};
use extension_host::ExtensionStore;
use extension_host::wasm_host::lathe::{
    LatheDiagnostic, LatheDiagnosticSeverity, LatheFileDiagnostics, MAX_LISTED_DIAGNOSTICS,
};
use gpui::{App, AppContext as _, Global, Task, WeakEntity};
use language::{DiagnosticEntry, DiagnosticSeverity, PointUtf16, Unclipped};
use lsp::{LanguageServerId, LanguageServerName};
use project::Project;

/// How long diagnostics must stop changing before extensions hear about it.
/// Language servers often publish in bursts, file by file.
const CHANGE_DEBOUNCE: Duration = Duration::from_millis(500);
/// The longest a change waits, so a server that never stops publishing
/// (one that reports as you type, say) still gets its changes delivered.
const CHANGE_MAX_DELAY: Duration = Duration::from_secs(2);

#[derive(Default)]
struct LatheDiagnosticsState {
    projects: Vec<WeakEntity<Project>>,
    changed_servers: BTreeSet<String>,
    /// When the oldest change in `changed_servers` arrived.
    first_change_at: Option<Instant>,
    pending: Option<Task<()>>,
}

impl Global for LatheDiagnosticsState {}

pub fn init(cx: &mut App) {
    cx.set_global(LatheDiagnosticsState::default());
    // An extension whose handler timed out gets the changes it missed once
    // it has been reloaded; the store notifies when that load finishes.
    if let Some(store) = ExtensionStore::try_global(cx) {
        cx.observe(&store, |store, cx| {
            if !store.read(cx).has_lathe_diagnostics_to_redeliver() {
                return;
            }
            store
                .update(cx, |store, cx| store.redeliver_lathe_diagnostics(cx))
                .detach();
        })
        .detach();
    }
    cx.observe_new(|project: &mut Project, _window, cx| {
        if !project.is_local() {
            return;
        }
        let this = cx.weak_entity();
        let state = cx.global_mut::<LatheDiagnosticsState>();
        state.projects.retain(|project| project.upgrade().is_some());
        state.projects.push(this);

        // A stopping server's status is gone by the time the event that
        // clears its diagnostics arrives, so remember names until the server
        // is removed, which comes after.
        let server_names = Rc::new(RefCell::new(
            HashMap::<LanguageServerId, LanguageServerName>::default(),
        ));
        // Diagnostics also disappear without a `DiagnosticsUpdated` when a
        // server is removed, a folder is closed or the project is.
        cx.on_release({
            let server_names = server_names.clone();
            move |_, cx| note_changes(server_names.borrow().values(), cx)
        })
        .detach();
        cx.subscribe_self(move |project, event, cx| match event {
            project::Event::LanguageServerAdded(server_id, name, _) => {
                server_names.borrow_mut().insert(*server_id, name.clone());
            }
            project::Event::LanguageServerRemoved(server_id) => {
                let name = server_names.borrow_mut().remove(server_id);
                note_changes(name.iter(), cx);
            }
            project::Event::WorktreeRemoved(_) => {
                note_changes(server_names.borrow().values(), cx);
            }
            project::Event::DiagnosticsUpdated {
                language_server_id, ..
            } => {
                let name = server_names
                    .borrow()
                    .get(language_server_id)
                    .cloned()
                    .or_else(|| {
                        project
                            .lsp_store()
                            .read(cx)
                            .language_server_statuses()
                            .find(|(id, _)| id == language_server_id)
                            .map(|(_, status)| status.name.clone())
                    });
                if let Some(name) = name {
                    note_change(name.to_string(), cx);
                }
            }
            _ => {}
        })
        .detach();
    })
    .detach();
}

fn note_changes<'a>(servers: impl Iterator<Item = &'a LanguageServerName>, cx: &mut App) {
    for server in servers {
        note_change(server.to_string(), cx);
    }
}

fn note_change(server: String, cx: &mut App) {
    let wants = ExtensionStore::try_global(cx)
        .is_some_and(|store| store.read(cx).wants_lathe_diagnostics());
    if !wants {
        return;
    }
    let now = cx.background_executor().now();
    let state = cx.global_mut::<LatheDiagnosticsState>();
    state.changed_servers.insert(server);
    let first_change_at = *state.first_change_at.get_or_insert(now);
    let delay = change_delay(now.saturating_duration_since(first_change_at));
    let pending = cx.spawn(async move |cx| {
        cx.background_executor().timer(delay).await;
        cx.update(deliver_changes);
    });
    cx.global_mut::<LatheDiagnosticsState>().pending = Some(pending);
}

/// How long to wait before delivering, `since_first_change` into a burst.
/// Restarting the timer on every change sends one notification per burst,
/// but never later than [`CHANGE_MAX_DELAY`] after the burst began.
fn change_delay(since_first_change: Duration) -> Duration {
    CHANGE_DEBOUNCE.min(CHANGE_MAX_DELAY.saturating_sub(since_first_change))
}

fn deliver_changes(cx: &mut App) {
    let state = cx.global_mut::<LatheDiagnosticsState>();
    let servers = std::mem::take(&mut state.changed_servers);
    state.first_change_at = None;
    state.pending = None;
    if servers.is_empty() {
        return;
    }
    let Some(store) = ExtensionStore::try_global(cx) else {
        return;
    };
    store
        .update(cx, |store, cx| {
            store.dispatch_lathe_diagnostics_changed(servers, cx)
        })
        .detach();
}

/// How long a language server gets to answer `workspace/executeCommand`.
/// Commands meant for long work should answer at once and work afterwards.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);

/// Sends `workspace/executeCommand` to every running instance of the
/// language server named `server` that `extension_id` started, in local
/// projects. Resolves to how many accepted it, or the first error when none
/// did.
pub fn execute_command(
    extension_id: Arc<str>,
    server: String,
    command: String,
    arguments: Vec<serde_json::Value>,
    cx: &App,
) -> Task<anyhow::Result<u32>> {
    let Some(state) = cx.try_global::<LatheDiagnosticsState>() else {
        return Task::ready(Err(anyhow::anyhow!("no projects are open")));
    };
    let servers = state
        .projects
        .iter()
        .filter_map(|project| project.upgrade())
        .flat_map(|project| {
            let lsp_store = project.read(cx).lsp_store().read(cx);
            lsp_store
                .language_server_statuses()
                .filter(|(_, status)| status.name.0.as_ref() == server.as_str())
                .filter_map(|(id, _)| {
                    let language_server = lsp_store.language_server_for_id(id)?;
                    // The name is whatever the extension declared, so it can
                    // match a built-in server or another extension's. Only
                    // command instances this extension's adapter started.
                    let adapter = lsp_store.language_server_adapter_for_id(id)?;
                    (adapter.adapter.extension_id().as_deref() == Some(extension_id.as_ref()))
                        .then_some(language_server)
                })
                .collect::<Vec<Arc<lsp::LanguageServer>>>()
        })
        .collect::<Vec<_>>();
    if servers.is_empty() {
        return Task::ready(Err(anyhow::anyhow!(
            "{server} isn't running; open a file it handles first"
        )));
    }
    cx.background_spawn(async move {
        let requests = servers.iter().map(|language_server| {
            language_server.request::<lsp::request::ExecuteCommand>(
                lsp::ExecuteCommandParams {
                    command: command.clone(),
                    arguments: arguments.clone(),
                    ..Default::default()
                },
                COMMAND_TIMEOUT,
            )
        });
        let mut accepted = 0;
        let mut errors = Vec::new();
        for result in futures::future::join_all(requests).await {
            match result.into_response() {
                Ok(_) => accepted += 1,
                Err(error) => errors.push(error),
            }
        }
        if accepted == 0 && !errors.is_empty() {
            let error = errors.swap_remove(0);
            return Err(error.context(format!("{server} rejected {command}")));
        }
        for error in errors {
            log::warn!("an instance of {server} rejected {command}: {error:#}");
        }
        Ok(accepted)
    })
}

/// Diagnostics from the named language servers, or every server when
/// `servers` is empty, across all local projects. Sorted by file, then
/// position. Fails once there are more than [`MAX_LISTED_DIAGNOSTICS`].
pub fn list(servers: &[String], cx: &App) -> anyhow::Result<Vec<LatheFileDiagnostics>> {
    let Some(state) = cx.try_global::<LatheDiagnosticsState>() else {
        return Ok(Vec::new());
    };
    let wanted = servers.iter().map(String::as_str).collect::<HashSet<_>>();
    // Several windows can have the same folder open; report each file once.
    let mut seen = HashSet::default();
    let mut files = Vec::new();
    let mut total = 0;
    for project in state
        .projects
        .iter()
        .filter_map(|project| project.upgrade())
    {
        let project = project.read(cx);
        let lsp_store = project.lsp_store().read(cx);
        let server_names = lsp_store
            .language_server_statuses()
            .map(|(id, status)| (id, status.name.to_string()))
            .collect::<HashMap<_, _>>();
        for (worktree_id, path, server_id, entries) in lsp_store.local_diagnostics() {
            let Some(server) = server_names.get(&server_id) else {
                continue;
            };
            if !wanted.is_empty() && !wanted.contains(server.as_str()) {
                continue;
            }
            let Some(worktree) = project.worktree_for_id(worktree_id, cx) else {
                continue;
            };
            let worktree = worktree.read(cx);
            let abs_path = worktree.absolutize(path).to_string_lossy().into_owned();
            if !seen.insert((abs_path.clone(), server.clone())) {
                continue;
            }
            let diagnostics = to_lathe_diagnostics(entries);
            if diagnostics.is_empty() {
                continue;
            }
            total += diagnostics.len();
            if total > MAX_LISTED_DIAGNOSTICS {
                anyhow::bail!(
                    "there are more than {MAX_LISTED_DIAGNOSTICS} diagnostics; \
                     ask for fewer language servers"
                );
            }
            files.push(LatheFileDiagnostics {
                path: path.as_unix_str().to_string(),
                abs_path,
                project: worktree.root_name_str().to_string(),
                server: server.clone(),
                diagnostics,
            });
        }
    }
    files.sort_by(|a, b| (&a.project, &a.path, &a.server).cmp(&(&b.project, &b.path, &b.server)));
    Ok(files)
}

fn to_lathe_diagnostics(
    entries: &[DiagnosticEntry<Unclipped<PointUtf16>>],
) -> Vec<LatheDiagnostic> {
    let mut diagnostics = entries
        .iter()
        // Related information is stored as extra, non-primary entries;
        // report each problem once.
        .filter(|entry| entry.diagnostic.is_primary)
        .map(|entry| {
            let diagnostic = &entry.diagnostic;
            LatheDiagnostic {
                line: entry.range.start.0.row + 1,
                column: entry.range.start.0.column + 1,
                end_line: entry.range.end.0.row + 1,
                end_column: entry.range.end.0.column + 1,
                severity: to_lathe_severity(diagnostic.severity),
                message: diagnostic.message.as_str().to_string(),
                source: diagnostic.source.clone(),
                // The code is a number or a string; both serialize as that
                // value alone.
                code: diagnostic.code.as_ref().and_then(|code| {
                    match serde_json::to_value(code).ok()? {
                        serde_json::Value::String(text) => Some(text),
                        other => Some(other.to_string()),
                    }
                }),
                code_url: diagnostic
                    .code_description
                    .as_ref()
                    .map(|url| url.to_string()),
            }
        })
        .collect::<Vec<_>>();
    diagnostics.sort_by_key(|diagnostic| (diagnostic.line, diagnostic.column));
    diagnostics
}

fn to_lathe_severity(severity: DiagnosticSeverity) -> LatheDiagnosticSeverity {
    if severity == DiagnosticSeverity::ERROR {
        LatheDiagnosticSeverity::Error
    } else if severity == DiagnosticSeverity::WARNING {
        LatheDiagnosticSeverity::Warning
    } else if severity == DiagnosticSeverity::INFORMATION {
        LatheDiagnosticSeverity::Information
    } else {
        LatheDiagnosticSeverity::Hint
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_change_delay() {
        assert_eq!(change_delay(Duration::ZERO), CHANGE_DEBOUNCE);
        assert_eq!(change_delay(Duration::from_millis(1200)), CHANGE_DEBOUNCE);
        assert_eq!(
            change_delay(Duration::from_millis(1800)),
            Duration::from_millis(200)
        );
        assert_eq!(change_delay(Duration::from_secs(5)), Duration::ZERO);
    }
}
