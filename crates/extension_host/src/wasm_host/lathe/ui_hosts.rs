use super::*;

impl v0_2_0::lathe::extension0_2_0::surfaces::Host for WasmState {
    async fn window_folders(&mut self) -> wasmtime::Result<Result<Vec<String>, String>> {
        if let Err(error) = self.lathe.require(LatheCapability::UiViews) {
            return Ok(Err(error.to_string()));
        }
        let Some(ui) = self.host.lathe_ui() else {
            return Ok(Ok(Vec::new()));
        };
        let folders = self
            .on_main_thread(async move |cx| ui.window_folders(cx))
            .await;
        Ok(Ok(folders))
    }

    async fn register_panel(
        &mut self,
        spec: v0_2_0::lathe::extension0_2_0::surfaces::PanelSpec,
    ) -> wasmtime::Result<Result<(), String>> {
        Ok(register_panel(&mut self.lathe, spec).map_err(|error| error.to_string()))
    }

    async fn register_preview(
        &mut self,
        spec: v0_2_0::lathe::extension0_2_0::surfaces::PreviewSpec,
    ) -> wasmtime::Result<Result<(), String>> {
        Ok(register_preview(&mut self.lathe, spec).map_err(|error| error.to_string()))
    }

    async fn set_status_item(
        &mut self,
        item: Option<v0_2_0::lathe::extension0_2_0::surfaces::StatusItem>,
    ) -> wasmtime::Result<Result<(), String>> {
        if let Err(error) = self.lathe.require(LatheCapability::UiStatus) {
            return Ok(Err(error.to_string()));
        }
        let item = match item.map(to_status_item).transpose() {
            Ok(item) => item,
            Err(error) => return Ok(Err(error.to_string())),
        };
        let Some(ui) = self.host.lathe_ui() else {
            return Ok(Ok(()));
        };
        let extension_id = self.manifest.id.clone();
        self.on_main_thread(async move |cx| ui.set_status_item(extension_id, item, cx))
            .await;
        Ok(Ok(()))
    }
}

pub(super) fn validate_title(what: &str, id: &str, title: &str) -> Result<Arc<str>> {
    let title = title.trim();
    if title.is_empty() {
        bail!("{what} {id:?} needs a title");
    }
    if title.chars().count() > MAX_TITLE_CHARS {
        bail!("{what} {id:?} has a title longer than {MAX_TITLE_CHARS} characters");
    }
    Ok(title.into())
}

pub(super) fn validate_surface_id(state: &LatheState, what: &str, id: &str) -> Result<()> {
    if !state.initializing {
        bail!("{what}s can only be registered while the extension initializes");
    }
    // No capability check here: revoking `ui:views` reloads the extension,
    // and failing registration would break its startup. Surfaces check the
    // grant when they show anything instead.
    if !is_valid_command_id(id) {
        bail!("invalid {what} id {id:?}: use 1 to 64 lowercase letters, digits and `-`");
    }
    Ok(())
}

pub(super) fn register_panel(
    state: &mut LatheState,
    spec: v0_2_0::lathe::extension0_2_0::surfaces::PanelSpec,
) -> Result<()> {
    use v0_2_0::lathe::extension0_2_0::surfaces::DockSide;
    validate_surface_id(state, "panel", &spec.id)?;
    let title = validate_title("panel", &spec.id, &spec.title)?;
    if let Some(icon) = &spec.icon {
        super::super::lathe_views::validate_id("panel icon", icon)?;
    }
    if state.panels.iter().any(|panel| *panel.id == spec.id) {
        bail!("panel {:?} is already registered", spec.id);
    }
    if state.panels.len() >= MAX_PANELS_PER_EXTENSION {
        bail!("an extension can have at most {MAX_PANELS_PER_EXTENSION} panels");
    }
    state.panels.push(LathePanel {
        id: spec.id.into(),
        title,
        icon: spec.icon.map(Into::into),
        dock: match spec.dock {
            DockSide::Left => LatheDockSide::Left,
            DockSide::Right => LatheDockSide::Right,
            DockSide::Bottom => LatheDockSide::Bottom,
        },
    });
    Ok(())
}

pub(super) fn register_preview(
    state: &mut LatheState,
    spec: v0_2_0::lathe::extension0_2_0::surfaces::PreviewSpec,
) -> Result<()> {
    validate_surface_id(state, "preview", &spec.id)?;
    let title = validate_title("preview", &spec.id, &spec.title)?;
    if spec.file_suffixes.is_empty() || spec.file_suffixes.len() > MAX_PREVIEW_SUFFIXES {
        bail!(
            "preview {:?} needs 1 to {MAX_PREVIEW_SUFFIXES} file suffixes",
            spec.id
        );
    }
    for suffix in &spec.file_suffixes {
        if suffix.is_empty()
            || suffix.chars().count() > MAX_SUFFIX_CHARS
            || suffix.contains(['/', '\\'])
        {
            bail!(
                "invalid file suffix {suffix:?} for preview {:?}: use up to \
                 {MAX_SUFFIX_CHARS} characters and no path separators",
                spec.id
            );
        }
    }
    if state.previews.iter().any(|preview| *preview.id == spec.id) {
        bail!("preview {:?} is already registered", spec.id);
    }
    if state.previews.len() >= MAX_PREVIEWS_PER_EXTENSION {
        bail!("an extension can have at most {MAX_PREVIEWS_PER_EXTENSION} previews");
    }
    state.previews.push(LathePreview {
        id: spec.id.into(),
        title,
        file_suffixes: spec.file_suffixes.into_iter().map(Into::into).collect(),
    });
    Ok(())
}

pub(super) fn to_status_item(
    item: v0_2_0::lathe::extension0_2_0::surfaces::StatusItem,
) -> Result<LatheStatusItem> {
    let label = truncate_chars(item.label.trim(), MAX_STATUS_CHARS);
    if label.is_empty() && item.icon.is_none() {
        bail!("a status item needs a label or an icon");
    }
    if let Some(icon) = &item.icon {
        super::super::lathe_views::validate_id("status item icon", icon)?;
    }
    Ok(LatheStatusItem {
        label: label.into(),
        icon: item.icon.map(Into::into),
        tooltip: item
            .tooltip
            .map(|tooltip| truncate_chars(&tooltip, MAX_NOTIFICATION_CHARS).into()),
        tone: to_tone(item.tone),
    })
}

impl v0_2_0::lathe::extension0_2_0::decorations::Host for WasmState {
    async fn set_decorations(
        &mut self,
        version: u64,
        layer: String,
        decorations: Vec<v0_2_0::lathe::extension0_2_0::decorations::Decoration>,
    ) -> wasmtime::Result<Result<(), String>> {
        if let Err(error) = self.lathe.require(LatheCapability::UiDecorations) {
            return Ok(Err(error.to_string()));
        }
        let Some(editor) = self.lathe.editor() else {
            return Ok(Err(
                "decorations need a buffer: call this from a command run in an \
                           editor, or from a buffer event"
                    .into(),
            ));
        };
        let decorations = match to_decorations(&layer, decorations) {
            Ok(decorations) => decorations,
            Err(error) => return Ok(Err(error.to_string())),
        };
        let extension_id = self.manifest.id.clone();
        let layer: Arc<str> = layer.into();
        let result = self
            .on_main_thread(async move |cx| {
                editor.set_decorations(version, extension_id, layer, decorations, cx)
            })
            .await;
        Ok(result.map_err(|error| format!("{error:#}")))
    }
}

pub(super) fn to_decorations(
    layer: &str,
    decorations: Vec<v0_2_0::lathe::extension0_2_0::decorations::Decoration>,
) -> Result<Vec<LatheDecoration>> {
    use v0_2_0::lathe::extension0_2_0::decorations::DecorationStyle;
    if !is_valid_command_id(layer) {
        bail!("invalid decoration layer {layer:?}: use 1 to 64 lowercase letters, digits and `-`");
    }
    if decorations.len() > MAX_DECORATIONS_PER_LAYER {
        bail!("a decoration layer can have at most {MAX_DECORATIONS_PER_LAYER} decorations");
    }
    decorations
        .into_iter()
        .map(|decoration| {
            let range = from_byte_range(decoration.range)?;
            let message = match decoration.message {
                Some(message) if message.chars().count() > MAX_DECORATION_MESSAGE_CHARS => bail!(
                    "decoration messages can be at most {MAX_DECORATION_MESSAGE_CHARS} characters"
                ),
                Some(message) if message.trim().is_empty() => None,
                Some(message) => Some(message.trim().into()),
                None => None,
            };
            Ok(LatheDecoration {
                range,
                style: match decoration.style {
                    DecorationStyle::Background => LatheDecorationStyle::Background,
                    DecorationStyle::Underline => LatheDecorationStyle::Underline,
                    DecorationStyle::WavyUnderline => LatheDecorationStyle::WavyUnderline,
                    DecorationStyle::Gutter => LatheDecorationStyle::Gutter,
                },
                tone: to_tone(decoration.tone),
                message,
            })
        })
        .collect()
}

impl lathe::extension::events::Host for WasmState {}

impl lathe::extension::ui::Host for WasmState {
    async fn set_status_text(
        &mut self,
        text: Option<String>,
        tooltip: Option<String>,
    ) -> wasmtime::Result<Result<(), String>> {
        if let Err(error) = self.lathe.require(LatheCapability::UiStatus) {
            return Ok(Err(error.to_string()));
        }
        let Some(ui) = self.host.lathe_ui() else {
            return Ok(Ok(()));
        };
        let text = text
            .map(|text| truncate_chars(text.trim(), MAX_STATUS_CHARS))
            .filter(|text| !text.is_empty());
        let extension_id = self.manifest.id.clone();
        self.on_main_thread(async move |cx| ui.set_status_text(extension_id, text, tooltip, cx))
            .await;
        Ok(Ok(()))
    }

    async fn show_notification(
        &mut self,
        level: NotificationLevel,
        message: String,
    ) -> wasmtime::Result<Result<(), String>> {
        if let Err(error) = self.lathe.require(LatheCapability::UiStatus) {
            return Ok(Err(error.to_string()));
        }
        let Some(ui) = self.host.lathe_ui() else {
            return Ok(Ok(()));
        };
        let extension_name: Arc<str> = self.manifest.name.as_str().into();
        let message = truncate_chars(&message, MAX_NOTIFICATION_CHARS);
        self.on_main_thread(async move |cx| {
            ui.show_notification(extension_name, level, message, cx)
        })
        .await;
        Ok(Ok(()))
    }

    async fn prompt_input(
        &mut self,
        label: String,
        placeholder: Option<String>,
    ) -> wasmtime::Result<Result<Option<String>, String>> {
        let ui = match self.prompt_ui() {
            Ok(ui) => ui,
            Err(error) => return Ok(Err(error.to_string())),
        };
        let extension_name: Arc<str> = self.manifest.name.as_str().into();
        let receiver = self
            .on_main_thread(async move |cx| ui.prompt_input(extension_name, label, placeholder, cx))
            .await;
        Ok(match receiver {
            Ok(receiver) => Ok(receiver.await.unwrap_or(None)),
            Err(error) => Err(format!("{error:#}")),
        })
    }

    async fn quick_pick(
        &mut self,
        label: String,
        items: Vec<PickItem>,
    ) -> wasmtime::Result<Result<Option<String>, String>> {
        let ui = match self.prompt_ui() {
            Ok(ui) => ui,
            Err(error) => return Ok(Err(error.to_string())),
        };
        if items.is_empty() {
            return Ok(Ok(None));
        }
        let extension_name: Arc<str> = self.manifest.name.as_str().into();
        let receiver = self
            .on_main_thread(async move |cx| ui.quick_pick(extension_name, label, items, cx))
            .await;
        Ok(match receiver {
            Ok(receiver) => Ok(receiver.await.unwrap_or(None)),
            Err(error) => Err(format!("{error:#}")),
        })
    }
}

impl lathe::extension::tasks::Host for WasmState {
    async fn spawn_task(&mut self, task: TaskSpec) -> wasmtime::Result<Result<(), String>> {
        let task = match self.prepare_task(task) {
            Ok(task) => task,
            Err(error) => return Ok(Err(error.to_string())),
        };
        let Some(ui) = self.host.lathe_ui() else {
            return Ok(Err("tasks are not available in this build of Lathe".into()));
        };
        let result = self
            .on_main_thread(async move |cx| ui.spawn_task(task, cx))
            .await;
        Ok(result.map_err(|error| format!("{error:#}")))
    }
}

impl lathe::extension::extension_settings::Host for WasmState {
    /// Reads the extension's section for the file the running command or
    /// event is about, so a trusted project's settings apply to its own files.
    /// Untrusted projects' settings files are never applied by the settings
    /// store, so they cannot reach extensions through here.
    async fn get(&mut self) -> wasmtime::Result<Result<Option<String>, String>> {
        let extension_id = self.manifest.id.clone();
        let editor = self.lathe.editor();
        let value = self
            .on_main_thread(async move |cx| {
                let location = editor.and_then(|editor| editor.settings_location(cx));
                cx.update(|cx| {
                    let location =
                        location
                            .as_ref()
                            .map(|(worktree_id, path)| settings::SettingsLocation {
                                worktree_id: *worktree_id,
                                path: path.as_ref(),
                            });
                    <crate::ExtensionSettings as settings::Settings>::get(location, cx)
                        .extension_settings
                        .get(&extension_id)
                        .cloned()
                })
            })
            .await;
        Ok(value
            .map(|value| serde_json::to_string(&value))
            .transpose()
            .map_err(|error| error.to_string()))
    }
}

impl WasmState {
    fn prepare_task(&self, mut task: TaskSpec) -> Result<TaskSpec> {
        self.lathe.require(LatheCapability::TasksSpawn)?;
        if task.command.trim().is_empty() {
            bail!("a task needs a command");
        }
        if let Some(cwd) = &task.cwd
            && !std::path::Path::new(cwd).is_absolute()
        {
            bail!("a task's cwd must be an absolute path, got {cwd:?}");
        }
        let label = task.label.trim();
        let label = if label.is_empty() {
            task.command.as_str()
        } else {
            label
        };
        task.label = truncate_chars(
            &format!("{}: {label}", self.manifest.name),
            MAX_STATUS_CHARS,
        );
        Ok(task)
    }
}

pub(super) const MAX_STATUS_CHARS: usize = 60;
pub(super) const MAX_NOTIFICATION_CHARS: usize = 500;

pub(super) fn truncate_chars(text: &str, max_chars: usize) -> String {
    match text.char_indices().nth(max_chars) {
        Some((byte_index, _)) => format!("{}…", &text[..byte_index]),
        None => text.to_string(),
    }
}

impl WasmState {
    fn prompt_ui(&self) -> Result<Arc<dyn LatheUiDelegate>> {
        self.lathe.require(LatheCapability::UiPrompt)?;
        if !self.lathe.running_command {
            bail!("prompts can only be shown while a command runs");
        }
        self.host
            .lathe_ui()
            .context("prompts are not available in this build of Lathe")
    }
}
