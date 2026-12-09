//! Diagnostics for the Lathe extension API: reading what language servers
//! reported, and telling extensions when it changes.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use collections::{HashMap, HashSet};
use extension_host::ExtensionStore;
use extension_host::wasm_host::lathe::{
    LatheDiagnostic, LatheDiagnosticSeverity, LatheFileDiagnostics,
};
use gpui::{App, AppContext as _, Global, Task, WeakEntity};
use language::{DiagnosticEntry, DiagnosticSeverity, PointUtf16, Unclipped};
use project::Project;

/// How long diagnostics must stop changing before extensions hear about it.
/// Language servers often publish in bursts, file by file.
const CHANGE_DEBOUNCE: Duration = Duration::from_millis(500);

#[derive(Default)]
struct LatheDiagnosticsState {
    projects: Vec<WeakEntity<Project>>,
    changed_servers: BTreeSet<String>,
    pending: Option<Task<()>>,
}

impl Global for LatheDiagnosticsState {}

pub fn init(cx: &mut App) {
    cx.set_global(LatheDiagnosticsState::default());
    cx.observe_new(|project: &mut Project, _window, cx| {
        if !project.is_local() {
            return;
        }
        let this = cx.weak_entity();
        let state = cx.global_mut::<LatheDiagnosticsState>();
        state.projects.retain(|project| project.upgrade().is_some());
        state.projects.push(this);

        cx.subscribe_self(|project, event, cx| {
            if let project::Event::DiagnosticsUpdated {
                language_server_id, ..
            } = event
            {
                let name = project
                    .lsp_store()
                    .read(cx)
                    .language_server_statuses()
                    .find(|(id, _)| id == language_server_id)
                    .map(|(_, status)| status.name.to_string());
                if let Some(name) = name {
                    note_change(name, cx);
                }
            }
        })
        .detach();
    })
    .detach();
}

fn note_change(server: String, cx: &mut App) {
    let wants = ExtensionStore::try_global(cx)
        .is_some_and(|store| store.read(cx).wants_lathe_diagnostics());
    if !wants {
        return;
    }
    // Restarting the timer on every change sends one notification per burst.
    let pending = cx.spawn(async move |cx| {
        cx.background_executor().timer(CHANGE_DEBOUNCE).await;
        cx.update(|cx| {
            let state = cx.global_mut::<LatheDiagnosticsState>();
            let servers = std::mem::take(&mut state.changed_servers);
            state.pending = None;
            if servers.is_empty() {
                return;
            }
            let Some(store) = ExtensionStore::try_global(cx) else {
                return;
            };
            store
                .update(cx, |store, cx| {
                    store.dispatch_lathe_diagnostics_changed(servers.into_iter().collect(), cx)
                })
                .detach();
        });
    });
    let state = cx.global_mut::<LatheDiagnosticsState>();
    state.changed_servers.insert(server);
    state.pending = Some(pending);
}

/// How long a language server gets to answer `workspace/executeCommand`.
/// Commands meant for long work should answer at once and work afterwards.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);

/// Sends `workspace/executeCommand` to every running instance of the
/// language server named `server` in local projects. Resolves to how many
/// accepted it, or the first error when none did.
pub fn execute_command(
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
                .filter_map(|(id, _)| lsp_store.language_server_for_id(id))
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
        let mut first_error = None;
        for result in futures::future::join_all(requests).await {
            match result.into_response() {
                Ok(_) => accepted += 1,
                Err(error) => {
                    first_error.get_or_insert(error);
                }
            }
        }
        match first_error {
            Some(error) if accepted == 0 => Err(error.context(format!("{server} rejected {command}"))),
            _ => Ok(accepted),
        }
    })
}

/// Diagnostics from the named language servers, or every server when
/// `servers` is empty, across all local projects. Sorted by file, then
/// position.
pub fn list(servers: &[String], cx: &App) -> Vec<LatheFileDiagnostics> {
    let Some(state) = cx.try_global::<LatheDiagnosticsState>() else {
        return Vec::new();
    };
    let wanted = servers.iter().map(String::as_str).collect::<HashSet<_>>();
    // Several windows can have the same folder open; report each file once.
    let mut seen = HashSet::default();
    let mut files = Vec::new();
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
    files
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
