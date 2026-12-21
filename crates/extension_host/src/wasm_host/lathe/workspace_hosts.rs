use super::*;

/// Longest agent thread title, in characters.
pub const MAX_AGENT_THREAD_TITLE_CHARS: usize = 100;
/// Longest first message for an agent thread, in characters.
pub const MAX_AGENT_THREAD_PROMPT_CHARS: usize = 100_000;

pub(crate) fn validate_agent_thread(title: &str, prompt: &str) -> Result<()> {
    if title.trim().is_empty() {
        bail!("an agent thread needs a title");
    }
    if prompt.trim().is_empty() {
        bail!("an agent thread needs a prompt");
    }
    if title.chars().count() > MAX_AGENT_THREAD_TITLE_CHARS {
        bail!("agent thread titles are at most {MAX_AGENT_THREAD_TITLE_CHARS} characters");
    }
    if prompt.chars().count() > MAX_AGENT_THREAD_PROMPT_CHARS {
        bail!("agent thread prompts are at most {MAX_AGENT_THREAD_PROMPT_CHARS} characters");
    }
    Ok(())
}

impl v0_2_0::lathe::extension0_2_0::agents::Host for WasmState {
    async fn start_thread(
        &mut self,
        title: String,
        prompt: String,
    ) -> wasmtime::Result<Result<(), String>> {
        if let Err(error) = self.lathe.require(LatheCapability::AgentThreads) {
            return Ok(Err(error.to_string()));
        }
        // Like opening files: an extension can only ask while handling a
        // click or command, so a thread never starts on its own.
        if !self.lathe.running_command {
            return Ok(Err(
                "agent threads can only be started while handling something the user did: \
                 a command, a view event or a status item click"
                    .into(),
            ));
        }
        if let Err(error) = validate_agent_thread(&title, &prompt) {
            return Ok(Err(error.to_string()));
        }
        let Some(ui) = self.host.lathe_ui() else {
            return Ok(Err("agent threads are not available here".to_string()));
        };
        let extension_name: Arc<str> = self.manifest.name.as_str().into();
        let window = self.lathe.action_window;
        let result = self
            .on_main_thread(async move |cx| {
                ui.start_agent_thread(extension_name, title, prompt, window, cx)
            })
            .await;
        Ok(result.map_err(|error| format!("{error:#}")))
    }
}

impl v0_2_0::lathe::extension0_2_0::pull_requests::Host for WasmState {
    async fn open(
        &mut self,
        location: v0_2_0::lathe::extension0_2_0::pull_requests::PullRequestLocation,
    ) -> wasmtime::Result<Result<(), String>> {
        // Like opening files: only while handling something the user did, so
        // a tab never opens on its own.
        if !self.lathe.running_command {
            return Ok(Err(
                "pull requests can only be opened while handling something the user did: \
                 a command, a view event or a status item click"
                    .into(),
            ));
        }
        if !std::path::Path::new(&location.folder).is_absolute() {
            return Ok(Err(format!("{:?} isn't an absolute path", location.folder)));
        }
        if location.line == Some(0) {
            return Ok(Err("lines start at 1".into()));
        }
        let Some(ui) = self.host.lathe_ui() else {
            return Ok(Err("pull requests can't be opened here".to_string()));
        };
        let location = LathePullRequestLocation {
            folder: location.folder,
            number: location.number,
            path: location.path.filter(|path| !path.is_empty()),
            line: location.line,
        };
        let window = self.lathe.action_window;
        let result = self
            .on_main_thread(async move |cx| ui.open_pull_request(location, window, cx))
            .await;
        Ok(result.map_err(|error| format!("{error:#}")))
    }
}

/// Parses the JSON array `execute-command` takes as its arguments.
pub(crate) fn parse_command_arguments(arguments: &str) -> Result<Vec<serde_json::Value>> {
    if arguments.trim().is_empty() {
        return Ok(Vec::new());
    }
    match serde_json::from_str(arguments).context("command arguments must be valid JSON")? {
        serde_json::Value::Array(arguments) => Ok(arguments),
        _ => bail!("command arguments must be a JSON array"),
    }
}

impl v0_2_0::lathe::extension0_2_0::language_servers::Host for WasmState {
    async fn execute_command(
        &mut self,
        server: String,
        command: String,
        arguments: String,
    ) -> wasmtime::Result<Result<u32, String>> {
        let declared = self
            .manifest
            .language_servers
            .keys()
            .any(|name| name.0.as_ref() == server);
        if !declared {
            return Ok(Err(format!(
                "{server:?} is not one of this extension's language servers"
            )));
        }
        let arguments = match parse_command_arguments(&arguments) {
            Ok(arguments) => arguments,
            Err(error) => return Ok(Err(format!("{error:#}"))),
        };
        let Some(ui) = self.host.lathe_ui() else {
            return Ok(Err("language servers are not available here".to_string()));
        };
        let extension_id = self.manifest.id.clone();
        let accepted = self
            .on_main_thread(async move |cx| {
                ui.execute_language_server_command(extension_id, server, command, arguments, cx)
                    .await
            })
            .await;
        Ok(accepted.map_err(|error| format!("{error:#}")))
    }
}

impl v0_2_0::lathe::extension0_2_0::diagnostics::Host for WasmState {
    async fn list_diagnostics(
        &mut self,
        servers: Vec<String>,
    ) -> wasmtime::Result<
        Result<Vec<v0_2_0::lathe::extension0_2_0::diagnostics::FileDiagnostics>, String>,
    > {
        if let Err(error) = self.lathe.require(LatheCapability::DiagnosticsRead) {
            return Ok(Err(error.to_string()));
        }
        let Some(ui) = self.host.lathe_ui() else {
            return Ok(Err("diagnostics are not available here".to_string()));
        };
        let files = self
            .on_main_thread(async move |cx| ui.list_diagnostics(servers, cx))
            .await;
        Ok(files
            .map(|files| files.into_iter().map(to_wit_file_diagnostics).collect())
            .map_err(|error| error.to_string()))
    }

    async fn listen_for_changes(&mut self) -> wasmtime::Result<Result<(), String>> {
        Ok(listen_for_diagnostics(&mut self.lathe).map_err(|error| error.to_string()))
    }
}

pub(super) fn listen_for_diagnostics(state: &mut LatheState) -> Result<()> {
    if !state.initializing {
        bail!("on_diagnostics_changed can only be called while the extension initializes");
    }
    // No capability check: revoking `diagnostics:read` reloads the extension,
    // and failing here would break its startup. Dispatch checks the grant.
    state.listens_for_diagnostics = true;
    Ok(())
}

pub(super) fn to_tone(
    tone: v0_2_0::lathe::extension0_2_0::views::Tone,
) -> super::super::lathe_views::Tone {
    use super::super::lathe_views::Tone;
    use v0_2_0::lathe::extension0_2_0::views::Tone as WitTone;
    match tone {
        WitTone::Neutral => Tone::Neutral,
        WitTone::Accent => Tone::Accent,
        WitTone::Success => Tone::Success,
        WitTone::Warning => Tone::Warning,
        WitTone::Error => Tone::Error,
    }
}

pub(super) fn to_list_item(
    item: v0_2_0::lathe::extension0_2_0::views::ListItemNode,
) -> super::super::lathe_views::NodeKind {
    use super::super::lathe_views::{Disclosure, MenuEntry, NodeKind};
    use v0_2_0::lathe::extension0_2_0::views as wit_views;
    NodeKind::ListItem {
        id: item.id.into(),
        label: item.label.into(),
        detail: item.detail.map(Into::into),
        icon: item.icon.map(Into::into),
        tooltip: item.tooltip.map(Into::into),
        selected: item.selected,
        disabled: item.disabled,
        indent: item.indent,
        disclosure: match item.disclosure {
            wit_views::Disclosure::None => Disclosure::None,
            wit_views::Disclosure::Collapsed => Disclosure::Collapsed,
            wit_views::Disclosure::Expanded => Disclosure::Expanded,
        },
        menu: item
            .menu
            .into_iter()
            .map(|entry| MenuEntry {
                id: entry.id.into(),
                label: entry.label.into(),
            })
            .collect(),
    }
}

/// Asks the extension for rows of a virtual list and checks them.
pub(crate) async fn provide_rows(
    store: &mut Store<WasmState>,
    view_id: &str,
    list_id: &str,
    start: u32,
    count: u32,
) -> Result<Vec<super::super::lathe_views::NodeKind>> {
    let count = count.min(super::super::lathe_views::ROWS_PER_REQUEST);
    let bindings = store
        .data_mut()
        .lathe
        .bindings
        .take()
        .ok_or_else(|| anyhow!("extension does not use the Lathe API"))?;
    let LatheBindings::V0_2(v0_2) = &bindings else {
        store.data_mut().lathe.bindings = Some(bindings);
        bail!("virtual lists need an extension built with lathe_extension_api 0.2");
    };
    let result = v0_2
        .lathe_extension0_2_0_view_handler()
        .call_provide_rows(&mut *store, view_id, list_id, start, count)
        .await;
    store.data_mut().lathe.bindings = Some(bindings);
    let rows = result
        .map_err(anyhow::Error::from)?
        .map_err(|error| anyhow!(error))?
        .into_iter()
        .map(to_list_item)
        .collect::<Vec<_>>();
    super::super::lathe_views::validate_rows(&rows, count)?;
    Ok(rows)
}

pub(super) fn to_lathe_view(
    view: v0_2_0::lathe::extension0_2_0::views::View,
) -> Result<super::super::lathe_views::LatheView> {
    use super::super::lathe_views::{Node, NodeKind, SelectOption, TextStyle, ViewImage, validate};
    use v0_2_0::lathe::extension0_2_0::views as wit_views;
    let nodes = view
        .nodes
        .into_iter()
        .map(|node| Node {
            kind: match node.kind {
                wit_views::NodeKind::Column => NodeKind::Column,
                wit_views::NodeKind::Row => NodeKind::Row,
                wit_views::NodeKind::Scroll => NodeKind::Scroll,
                wit_views::NodeKind::Text(text) => NodeKind::Text {
                    text: text.text.into(),
                    style: match text.style {
                        wit_views::TextStyle::Body => TextStyle::Body,
                        wit_views::TextStyle::Muted => TextStyle::Muted,
                        wit_views::TextStyle::Heading => TextStyle::Heading,
                        wit_views::TextStyle::Code => TextStyle::Code,
                    },
                    tone: to_tone(text.tone),
                },
                wit_views::NodeKind::Button(button) => NodeKind::Button {
                    id: button.id.into(),
                    label: button.label.into(),
                    icon: button.icon.map(Into::into),
                    tooltip: button.tooltip.map(Into::into),
                    disabled: button.disabled,
                },
                wit_views::NodeKind::ListItem(item) => to_list_item(item),
                wit_views::NodeKind::VirtualList(list) => NodeKind::VirtualList {
                    id: list.id.into(),
                    row_count: list.row_count,
                    revision: list.revision,
                },
                wit_views::NodeKind::TextInput(input) => NodeKind::TextInput {
                    id: input.id.into(),
                    value: input.value.into(),
                    placeholder: input.placeholder.map(Into::into),
                    disabled: input.disabled,
                },
                wit_views::NodeKind::Checkbox(checkbox) => NodeKind::Checkbox {
                    id: checkbox.id.into(),
                    label: checkbox.label.into(),
                    checked: checkbox.checked,
                    disabled: checkbox.disabled,
                },
                wit_views::NodeKind::Badge(badge) => NodeKind::Badge {
                    text: badge.text.into(),
                    tone: to_tone(badge.tone),
                },
                wit_views::NodeKind::Select(select) => NodeKind::Select {
                    id: select.id.into(),
                    options: select
                        .options
                        .into_iter()
                        .map(|option| SelectOption {
                            value: option.value.into(),
                            label: option.label.into(),
                        })
                        .collect(),
                    selected: select.selected.map(Into::into),
                    placeholder: select.placeholder.map(Into::into),
                    disabled: select.disabled,
                },
                wit_views::NodeKind::Progress(progress) => NodeKind::Progress {
                    fraction: progress.fraction,
                    label: progress.label.map(Into::into),
                },
                wit_views::NodeKind::Markdown(markdown) => NodeKind::Markdown(markdown.into()),
                wit_views::NodeKind::Icon(name) => NodeKind::Icon(name.into()),
                wit_views::NodeKind::Divider => NodeKind::Divider,
                wit_views::NodeKind::Spacer => NodeKind::Spacer,
                wit_views::NodeKind::Image(image) => NodeKind::Image {
                    image: ViewImage::new(
                        match image.format {
                            wit_views::ImageFormat::Svg => gpui::ImageFormat::Svg,
                            wit_views::ImageFormat::Png => gpui::ImageFormat::Png,
                            wit_views::ImageFormat::Jpeg => gpui::ImageFormat::Jpeg,
                            wit_views::ImageFormat::Webp => gpui::ImageFormat::Webp,
                        },
                        image.data,
                    ),
                    alt: image.alt.map(Into::into),
                },
            },
            children: node.children,
        })
        .collect();
    validate(nodes)
}

impl v0_2_0::lathe::extension0_2_0::views::Host for WasmState {
    async fn update_view(
        &mut self,
        view_id: String,
        view: v0_2_0::lathe::extension0_2_0::views::View,
    ) -> wasmtime::Result<Result<(), String>> {
        let prepared = (|| {
            self.lathe.require(LatheCapability::UiViews)?;
            super::super::lathe_views::validate_id("view", &view_id)?;
            let view_id: Arc<str> = view_id.as_str().into();
            if !self.lathe.view_ids.contains(&view_id)
                && self.lathe.view_ids.len() >= super::super::lathe_views::MAX_VIEWS_PER_EXTENSION
            {
                bail!(
                    "an extension can have at most {} views",
                    super::super::lathe_views::MAX_VIEWS_PER_EXTENSION
                );
            }
            let view = to_lathe_view(view)?;
            self.lathe.view_ids.insert(view_id.clone());
            anyhow::Ok((view_id, view))
        })();
        let (view_id, view) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => return Ok(Err(format!("{error:#}"))),
        };
        let Some(ui) = self.host.lathe_ui() else {
            return Ok(Ok(()));
        };
        let extension_id = self.manifest.id.clone();
        self.on_main_thread(async move |cx| ui.update_view(extension_id, view_id, view, cx))
            .await;
        Ok(Ok(()))
    }

    async fn open_location(
        &mut self,
        location: v0_2_0::lathe::extension0_2_0::views::Location,
    ) -> wasmtime::Result<Result<(), String>> {
        if !self.lathe.running_command {
            return Ok(Err(
                "files can only be opened while handling something the user \
                           did: a command, a view event or a status item click"
                    .into(),
            ));
        }
        if location.path.trim().is_empty() {
            return Ok(Err("open-location needs a path".into()));
        }
        if location.line == Some(0) || location.column == Some(0) {
            return Ok(Err("line and column are 1-based".into()));
        }
        let Some(ui) = self.host.lathe_ui() else {
            return Ok(Err(
                "opening files is not available in this build of Lathe".into()
            ));
        };
        let location = LatheLocation {
            path: location.path,
            row: location.line.map(|line| line - 1),
            column: location.column.map(|column| column - 1),
        };
        let result = self
            .on_main_thread(async move |cx| ui.open_location(location, cx))
            .await;
        Ok(result.map_err(|error| format!("{error:#}")))
    }

    async fn remove_view(&mut self, view_id: String) -> wasmtime::Result<Result<(), String>> {
        if let Err(error) = self.lathe.require(LatheCapability::UiViews) {
            return Ok(Err(error.to_string()));
        }
        let view_id: Arc<str> = view_id.as_str().into();
        if !self.lathe.view_ids.remove(&view_id) {
            return Ok(Ok(()));
        }
        let Some(ui) = self.host.lathe_ui() else {
            return Ok(Ok(()));
        };
        let extension_id = self.manifest.id.clone();
        self.on_main_thread(async move |cx| ui.remove_view(extension_id, view_id, cx))
            .await;
        Ok(Ok(()))
    }
}
