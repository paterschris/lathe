use super::*;

pub(crate) async fn run_command(
    store: &mut Store<WasmState>,
    command_id: &str,
    editor: Option<Arc<dyn LatheEditorDelegate>>,
    window: Option<gpui::AnyWindowHandle>,
) -> Result<()> {
    let bindings = store
        .data_mut()
        .lathe
        .bindings
        .take()
        .ok_or_else(|| anyhow!("extension does not use the Lathe API"))?;
    store.data_mut().lathe.editor = editor;
    store.data_mut().lathe.running_command = true;
    store.data_mut().lathe.action_window = window;
    let result = match &bindings {
        LatheBindings::V0_1(bindings) => {
            bindings
                .lathe_extension_command_handler()
                .call_run_command(&mut *store, command_id)
                .await
        }
        LatheBindings::V0_2(bindings) => {
            bindings
                .lathe_extension0_1_0_command_handler()
                .call_run_command(&mut *store, command_id)
                .await
        }
    };
    store.data_mut().lathe.running_command = false;
    store.data_mut().lathe.action_window = None;
    store.data_mut().lathe.editor = None;
    store.data_mut().lathe.bindings = Some(bindings);
    result
        .map_err(anyhow::Error::from)?
        .map_err(|error| anyhow!(error))
}

pub(crate) async fn dispatch_buffer_event(
    store: &mut Store<WasmState>,
    event: LatheBufferEvent,
    buffer: Arc<dyn LatheEditorDelegate>,
) -> Result<()> {
    let bindings = store
        .data_mut()
        .lathe
        .bindings
        .take()
        .ok_or_else(|| anyhow!("extension does not use the Lathe API"))?;
    let file_paths = if event.to_wit_file_event().is_some() {
        let buffer = buffer.clone();
        store
            .data()
            .on_main_thread(async move |cx| buffer.file_paths(cx))
            .await
    } else {
        (None, None)
    };
    store.data_mut().lathe.editor = Some(buffer);
    let result = match (&bindings, event.to_wit()) {
        (LatheBindings::V0_1(bindings), Some(wit_event)) => {
            bindings
                .lathe_extension_event_handler()
                .call_on_buffer_event(&mut *store, wit_event)
                .await
        }
        (LatheBindings::V0_2(bindings), Some(wit_event)) => {
            bindings
                .lathe_extension0_1_0_event_handler()
                .call_on_buffer_event(&mut *store, wit_event)
                .await
        }
        (LatheBindings::V0_2(bindings), None) => {
            let (path, abs_path) = file_paths;
            match event.to_wit_file_event() {
                Some(file_event) => {
                    bindings
                        .lathe_extension0_2_0_file_handler()
                        .call_on_file_event(
                            &mut *store,
                            file_event,
                            &v0_2_0::exports::lathe::extension0_2_0::file_handler::FileRef {
                                path,
                                abs_path,
                            },
                        )
                        .await
                }
                None => Ok(Ok(())),
            }
        }
        // 0.1 has no event for this; 0.1 extensions don't hear it.
        (LatheBindings::V0_1(_), None) => Ok(Ok(())),
    };
    store.data_mut().lathe.editor = None;
    store.data_mut().lathe.bindings = Some(bindings);
    result
        .map_err(anyhow::Error::from)?
        .map_err(|error| anyhow!(error))
}

/// Delivers a click on one of the extension's views. Treated like running a
/// command, since the user did it: prompts are allowed.
pub(crate) async fn dispatch_view_event(
    store: &mut Store<WasmState>,
    view_id: &str,
    element_id: &str,
    event: super::super::lathe_views::ViewEvent,
    window: Option<gpui::AnyWindowHandle>,
) -> Result<()> {
    let bindings = store
        .data_mut()
        .lathe
        .bindings
        .take()
        .ok_or_else(|| anyhow!("extension does not use the Lathe API"))?;
    let LatheBindings::V0_2(v0_2) = &bindings else {
        store.data_mut().lathe.bindings = Some(bindings);
        bail!("views need an extension built with lathe_extension_api 0.2");
    };
    store.data_mut().lathe.running_command = true;
    store.data_mut().lathe.action_window = window;
    let result = v0_2
        .lathe_extension0_2_0_view_handler()
        .call_on_view_event(&mut *store, view_id, element_id, &to_wit_view_event(event))
        .await;
    store.data_mut().lathe.running_command = false;
    store.data_mut().lathe.action_window = None;
    store.data_mut().lathe.bindings = Some(bindings);
    result
        .map_err(anyhow::Error::from)?
        .map_err(|error| anyhow!(error))
}

pub(super) fn to_wit_view_event(
    event: super::super::lathe_views::ViewEvent,
) -> v0_2_0::lathe::extension0_2_0::views::ViewEvent {
    use super::super::lathe_views::ViewEvent;
    use v0_2_0::lathe::extension0_2_0::views::ViewEvent as WitViewEvent;
    match event {
        ViewEvent::Clicked => WitViewEvent::Clicked,
        ViewEvent::Toggled(on) => WitViewEvent::Toggled(on),
        ViewEvent::InputChanged(text) => WitViewEvent::InputChanged(text),
        ViewEvent::Submitted(text) => WitViewEvent::Submitted(text),
        ViewEvent::MenuChosen(id) => WitViewEvent::MenuChosen(id),
        ViewEvent::Selected(value) => WitViewEvent::Selected(value),
    }
}

pub(super) fn to_wit_surface_event(
    event: LatheSurfaceEvent,
) -> v0_2_0::lathe::extension0_2_0::surfaces::SurfaceEvent {
    use v0_2_0::lathe::extension0_2_0::surfaces::{PreviewFile, SurfaceEvent};
    match event {
        LatheSurfaceEvent::ViewShown(view_id) => SurfaceEvent::ViewShown(view_id.to_string()),
        LatheSurfaceEvent::ViewHidden(view_id) => SurfaceEvent::ViewHidden(view_id.to_string()),
        LatheSurfaceEvent::StatusItemClicked => SurfaceEvent::StatusItemClicked,
        LatheSurfaceEvent::PreviewOpened {
            preview_id,
            view_id,
            path,
            abs_path,
        } => SurfaceEvent::PreviewOpened(PreviewFile {
            preview_id: preview_id.to_string(),
            view_id: view_id.to_string(),
            path,
            abs_path,
        }),
        LatheSurfaceEvent::PreviewChanged(view_id) => {
            SurfaceEvent::PreviewChanged(view_id.to_string())
        }
        LatheSurfaceEvent::PreviewClosed(view_id) => {
            SurfaceEvent::PreviewClosed(view_id.to_string())
        }
    }
}

/// Delivers a surface event. A status item click counts as a user action, so
/// the handler may prompt and open files. `buffer` is what `active-buffer`
/// returns while the handler runs: the previewed file for `preview-opened`.
pub(crate) async fn dispatch_surface_event(
    store: &mut Store<WasmState>,
    event: LatheSurfaceEvent,
    buffer: Option<Arc<dyn LatheEditorDelegate>>,
    window: Option<gpui::AnyWindowHandle>,
) -> Result<()> {
    let bindings = store
        .data_mut()
        .lathe
        .bindings
        .take()
        .ok_or_else(|| anyhow!("extension does not use the Lathe API"))?;
    let LatheBindings::V0_2(v0_2) = &bindings else {
        store.data_mut().lathe.bindings = Some(bindings);
        bail!("surface events need an extension built with lathe_extension_api 0.2");
    };
    if let LatheSurfaceEvent::PreviewClosed(view_id) = &event {
        store.data_mut().lathe.view_ids.remove(view_id);
    }
    store.data_mut().lathe.running_command = event.is_user_action();
    store.data_mut().lathe.action_window = window.filter(|_| event.is_user_action());
    store.data_mut().lathe.editor = buffer;
    let result = v0_2
        .lathe_extension0_2_0_view_handler()
        .call_on_surface_event(&mut *store, &to_wit_surface_event(event))
        .await;
    store.data_mut().lathe.editor = None;
    store.data_mut().lathe.running_command = false;
    store.data_mut().lathe.action_window = None;
    store.data_mut().lathe.bindings = Some(bindings);
    result
        .map_err(anyhow::Error::from)?
        .map_err(|error| anyhow!(error))
}

/// Tells the extension which language servers' diagnostics changed. Does
/// nothing for extensions that don't implement `diagnostics-handler`.
pub(crate) async fn dispatch_diagnostics_changed(
    store: &mut Store<WasmState>,
    servers: Vec<String>,
) -> Result<()> {
    let Some(listener) = store.data_mut().lathe.diagnostics_handler.take() else {
        return Ok(());
    };
    let result = listener
        .lathe_extension0_2_0_diagnostics_handler()
        .call_on_diagnostics_changed(&mut *store, &servers)
        .await;
    store.data_mut().lathe.diagnostics_handler = Some(listener);
    result
        .map_err(anyhow::Error::from)?
        .map_err(|error| anyhow!(error))
}

pub(super) fn to_wit_file_diagnostics(
    file: LatheFileDiagnostics,
) -> v0_2_0::lathe::extension0_2_0::diagnostics::FileDiagnostics {
    use v0_2_0::lathe::extension0_2_0::diagnostics as wit_diagnostics;
    wit_diagnostics::FileDiagnostics {
        path: file.path,
        abs_path: file.abs_path,
        project: file.project,
        server: file.server,
        diagnostics: file
            .diagnostics
            .into_iter()
            .map(|diagnostic| wit_diagnostics::Diagnostic {
                line: diagnostic.line,
                column: diagnostic.column,
                end_line: diagnostic.end_line,
                end_column: diagnostic.end_column,
                severity: match diagnostic.severity {
                    LatheDiagnosticSeverity::Error => wit_diagnostics::Severity::Error,
                    LatheDiagnosticSeverity::Warning => wit_diagnostics::Severity::Warning,
                    LatheDiagnosticSeverity::Information => wit_diagnostics::Severity::Information,
                    LatheDiagnosticSeverity::Hint => wit_diagnostics::Severity::Hint,
                },
                message: diagnostic.message,
                source: diagnostic.source,
                code: diagnostic.code,
                code_url: diagnostic.code_url,
            })
            .collect(),
    }
}
