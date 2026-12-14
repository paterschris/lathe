pub mod lathe;
pub mod lathe_views;
pub mod lathe_workspace;
pub mod wit;

use crate::capability_granter::CapabilityGranter;
use crate::{ExtensionManifest, ExtensionSettings};
use anyhow::{Context as _, Result, anyhow, bail};
use async_trait::async_trait;
use dap::{DebugRequest, StartDebuggingRequestArgumentsRequest};
use extension::{
    CodeLabel, Command, Completion, ContextServerConfiguration, DebugAdapterBinary,
    DebugTaskDefinition, ExtensionCapability, ExtensionHostProxy, KeyValueStoreDelegate,
    ProjectDelegate, SlashCommand, SlashCommandArgumentCompletion, SlashCommandOutput, Symbol,
    WorktreeDelegate,
};
use fs::Fs;
use futures::future::LocalBoxFuture;
use futures::{
    Future, FutureExt, StreamExt as _,
    channel::{
        mpsc::{self, UnboundedSender},
        oneshot,
    },
    future::BoxFuture,
};
use gpui::{App, AsyncApp, BackgroundExecutor, Entity, EntityId, Task};
use http_client::HttpClient;
use language::LanguageName;
use lsp::LanguageServerName;
use managed_resources::ManagedResourceStore;
use moka::sync::Cache;
use project::binary_download_consent::{BinaryDownloadConsent, ConsentRequester};
use project::project_settings::ProjectSettings;
use release_channel::ReleaseChannel;
use semver::Version;
use settings::{Settings, SettingsStore};
use std::{
    borrow::Cow,
    path::{Path, PathBuf},
    sync::{
        Arc, LazyLock, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use task::{DebugScenario, SpawnInTerminal, TaskTemplate, ZedDebugConfig};
use util::paths::SanitizedPath;
use wasmtime::{
    CacheStore, Engine, Store,
    component::{Component, ResourceTable},
};
use wasmtime_wasi::{WasiCtx, WasiCtxBuilder, WasiCtxView, WasiView};
use wit::Extension;

pub struct WasmHost {
    engine: Engine,
    release_channel: ReleaseChannel,
    http_client: Arc<dyn HttpClient>,
    managed_resources: Entity<ManagedResourceStore>,
    pub(crate) proxy: Arc<ExtensionHostProxy>,
    fs: Arc<dyn Fs>,
    pub work_dir: PathBuf,
    /// The capabilities granted to extensions running on the host.
    pub(crate) granted_capabilities: Vec<ExtensionCapability>,
    /// Mirrors the `allow_binary_downloads` setting. Held as an atomic rather than read through
    /// `on_main_thread` because `WasmState` is not `Sync`, so the wasm import futures cannot hold a
    /// borrow of it across a main-thread round trip.
    pub(crate) allow_binary_downloads: Arc<AtomicBool>,
    /// Mirrors `prompt_before_binary_downloads`, alongside the handle used to ask.
    pub(crate) prompt_before_binary_downloads: Arc<AtomicBool>,
    /// `ConsentRequester` is `Send + Sync` and answers over a channel, so unlike a context it can
    /// be awaited from inside a wasm import.
    pub(crate) download_consent: Option<ConsentRequester>,
    _main_thread_message_task: Task<()>,
    main_thread_message_tx: mpsc::UnboundedSender<MainThreadCall>,
    /// Shows status text, notifications and prompts for the Lathe API. Set by
    /// the UI layer once it initializes.
    pub(crate) lathe_ui: parking_lot::Mutex<Option<Arc<dyn lathe::LatheUiDelegate>>>,
    pub(crate) lathe_grants: parking_lot::Mutex<lathe::LatheGrants>,
}

impl WasmHost {
    pub fn set_lathe_ui(&self, delegate: Arc<dyn lathe::LatheUiDelegate>) {
        *self.lathe_ui.lock() = Some(delegate);
    }

    pub(crate) fn lathe_ui(&self) -> Option<Arc<dyn lathe::LatheUiDelegate>> {
        self.lathe_ui.lock().clone()
    }

    /// The engine is shared by every test in the process, and its epoch ticker
    /// runs on whichever test's executor created it first, so tests that need
    /// epochs to advance (to interrupt a guest) tick it themselves.
    #[cfg(test)]
    pub(crate) fn increment_epoch_for_test(&self) {
        self.engine.increment_epoch();
    }

    pub fn lathe_grants(&self) -> lathe::LatheGrants {
        self.lathe_grants.lock().clone()
    }

    pub(crate) fn set_lathe_grants(&self, grants: lathe::LatheGrants) {
        *self.lathe_grants.lock() = grants;
    }
}

#[derive(Clone, Debug)]
pub struct WasmExtension {
    tx: UnboundedSender<ExtensionCall>,
    pub manifest: Arc<ExtensionManifest>,
    pub work_dir: Arc<Path>,
    pub zed_api_version: Version,
    /// Set when the extension also implements the Lathe-only API.
    pub lathe_api_version: Option<Version>,
    /// Commands the extension registered with the Lathe API while it initialized.
    pub lathe_commands: Arc<[lathe::LatheCommand]>,
    /// Panels the extension registered while it initialized.
    pub lathe_panels: Arc<[lathe::LathePanel]>,
    /// Previews the extension registered while it initialized.
    pub lathe_previews: Arc<[lathe::LathePreview]>,
    /// Whether the extension implements `diagnostics-handler` and asked for
    /// it to be called.
    pub lathe_listens_for_diagnostics: bool,
    /// Whether the extension implements `window-handler`.
    pub lathe_listens_for_windows: bool,
    /// The files the extension watches, when it implements
    /// `workspace-handler` and called `watch-files`.
    pub lathe_file_watch: Option<Arc<lathe_workspace::WorkspaceGlobs>>,
    /// Lathe capabilities the extension may use: those declared in
    /// `lathe_capabilities` in `extension.toml` that the user has granted.
    pub lathe_capabilities: Arc<collections::BTreeSet<lathe::LatheCapability>>,
    /// Everything declared, granted or not.
    pub lathe_declared_capabilities: Arc<collections::BTreeSet<lathe::LatheCapability>>,
    /// Stops the call that is currently running in this extension.
    pub lathe_interrupt: lathe::InterruptHandle,
    /// `requires` from `extension.toml`, e.g. `["lathe"]`.
    pub lathe_requires: Arc<[Arc<str>]>,
    _channel_closer: Arc<CloseChannelOnDrop>,
    _task: Arc<Task<Result<(), gpui_tokio::JoinError>>>,
}

/// Closes the extension's call channel once the last [`WasmExtension`] clone is
/// dropped. Closing it from `WasmExtension::drop` would let any temporary
/// clone stop the extension while other handles still use it.
#[derive(Debug)]
struct CloseChannelOnDrop(UnboundedSender<ExtensionCall>);

impl Drop for CloseChannelOnDrop {
    fn drop(&mut self) {
        self.0.close_channel();
    }
}

impl WasmExtension {
    /// Runs a command the extension registered with the Lathe API.
    pub async fn run_lathe_command(
        &self,
        command_id: Arc<str>,
        editor: Option<Arc<dyn lathe::LatheEditorDelegate>>,
        window: Option<gpui::AnyWindowHandle>,
    ) -> Result<()> {
        if self.lathe_api_version.is_none() {
            bail!("extension {} does not use the Lathe API", self.manifest.id);
        }
        if !self
            .lathe_commands
            .iter()
            .any(|command| command.id == command_id)
        {
            bail!(
                "extension {} has no command {command_id:?}",
                self.manifest.id
            );
        }
        self.call(move |_extension, store| {
            async move { lathe::run_command(store, &command_id, editor, window).await }.boxed()
        })
        .await?
    }

    /// Tells the extension where its UI appears: views shown and hidden,
    /// status item clicks, previews opened and closed.
    pub async fn dispatch_lathe_surface_event(
        &self,
        event: lathe::LatheSurfaceEvent,
        buffer: Option<Arc<dyn lathe::LatheEditorDelegate>>,
        window: Option<gpui::AnyWindowHandle>,
    ) -> Result<()> {
        let capability = event.capability();
        if !self.lathe_capabilities.contains(&capability) {
            bail!(
                "extension {} has not been allowed the {:?} capability",
                self.manifest.id,
                capability.name()
            );
        }
        self.call(move |_extension, store| {
            async move { lathe::dispatch_surface_event(store, event, buffer, window).await }.boxed()
        })
        .await?
    }

    /// Whether the user allows this extension to show views, panels and
    /// previews.
    pub fn may_show_views(&self) -> bool {
        self.lathe_capabilities
            .contains(&lathe::LatheCapability::UiViews)
    }

    /// Asks the extension for rows of one of its virtual lists.
    pub async fn lathe_provide_rows(
        &self,
        view_id: Arc<str>,
        list_id: Arc<str>,
        start: u32,
        count: u32,
    ) -> Result<Vec<lathe_views::NodeKind>> {
        if !self
            .lathe_capabilities
            .contains(&lathe::LatheCapability::UiViews)
        {
            bail!(
                "extension {} has not been allowed to show views",
                self.manifest.id
            );
        }
        self.call(move |_extension, store| {
            async move { lathe::provide_rows(store, &view_id, &list_id, start, count).await }
                .boxed()
        })
        .await?
    }

    /// Delivers a click on one of the extension's views.
    pub async fn dispatch_lathe_view_event(
        &self,
        view_id: Arc<str>,
        element_id: Arc<str>,
        event: lathe_views::ViewEvent,
        window: Option<gpui::AnyWindowHandle>,
    ) -> Result<()> {
        if !self
            .lathe_capabilities
            .contains(&lathe::LatheCapability::UiViews)
        {
            bail!(
                "extension {} has not been allowed to show views",
                self.manifest.id
            );
        }
        self.call(move |_extension, store| {
            async move {
                lathe::dispatch_view_event(store, &view_id, &element_id, event, window).await
            }
            .boxed()
        })
        .await?
    }

    /// Tells the extension which language servers' diagnostics changed.
    /// The handler gets `timeout` from the moment it starts: calls run one at
    /// a time, and waiting behind another one, such as a command that is
    /// waiting on the user or on a language server, doesn't count. Resolves
    /// to `None` when the handler ran out of time.
    pub async fn dispatch_lathe_diagnostics_changed(
        &self,
        servers: Vec<String>,
        timeout: Duration,
        executor: &BackgroundExecutor,
    ) -> Option<Result<()>> {
        if !self.lathe_listens_for_diagnostics
            || !self
                .lathe_capabilities
                .contains(&lathe::LatheCapability::DiagnosticsRead)
        {
            return Some(Ok(()));
        }
        let (started_tx, started_rx) = oneshot::channel::<()>();
        let delivery = self
            .call(move |_extension, store| {
                started_tx.send(()).ok();
                async move { lathe::dispatch_diagnostics_changed(store, servers).await }.boxed()
            })
            .fuse();
        futures::pin_mut!(delivery);
        let mut started_rx = started_rx.fuse();
        futures::select_biased! {
            result = delivery => return Some(result.and_then(|result| result)),
            _ = started_rx => {}
        }
        let mut timer = executor.timer(timeout).fuse();
        futures::select_biased! {
            result = delivery => Some(result.and_then(|result| result)),
            _ = timer => None,
        }
    }

    /// Tells the extension the user switched Lathe windows. Like
    /// [`Self::dispatch_lathe_diagnostics_changed`], resolves to `None` when
    /// the handler runs longer than `timeout` once started.
    pub async fn dispatch_lathe_window_changed(
        &self,
        timeout: Duration,
        executor: &BackgroundExecutor,
    ) -> Option<Result<()>> {
        if !self.lathe_listens_for_windows
            || self.lathe_panels.is_empty()
            || !self
                .lathe_capabilities
                .contains(&lathe::LatheCapability::UiViews)
        {
            return Some(Ok(()));
        }
        let (started_tx, started_rx) = oneshot::channel::<()>();
        let delivery = self
            .call(move |_extension, store| {
                started_tx.send(()).ok();
                async move { lathe::dispatch_window_changed(store).await }.boxed()
            })
            .fuse();
        futures::pin_mut!(delivery);
        let mut started_rx = started_rx.fuse();
        futures::select_biased! {
            result = delivery => return Some(result.and_then(|result| result)),
            _ = started_rx => {}
        }
        let mut timer = executor.timer(timeout).fuse();
        futures::select_biased! {
            result = delivery => Some(result.and_then(|result| result)),
            _ = timer => None,
        }
    }

    /// Tells the extension which of the files it watches changed. Like
    /// [`Self::dispatch_lathe_diagnostics_changed`], resolves to `None` when
    /// the handler runs longer than `timeout` once started.
    pub async fn dispatch_lathe_files_changed(
        &self,
        changes: Vec<lathe::LatheFileChange>,
        truncated: bool,
        timeout: Duration,
        executor: &BackgroundExecutor,
    ) -> Option<Result<()>> {
        if self.lathe_file_watch.is_none()
            || !self
                .lathe_capabilities
                .contains(&lathe::LatheCapability::WorkspaceRead)
        {
            return Some(Ok(()));
        }
        let (started_tx, started_rx) = oneshot::channel::<()>();
        let delivery = self
            .call(move |_extension, store| {
                started_tx.send(()).ok();
                async move {
                    lathe_workspace::dispatch_files_changed(store, changes, truncated).await
                }
                .boxed()
            })
            .fuse();
        futures::pin_mut!(delivery);
        let mut started_rx = started_rx.fuse();
        futures::select_biased! {
            result = delivery => return Some(result.and_then(|result| result)),
            _ = started_rx => {}
        }
        let mut timer = executor.timer(timeout).fuse();
        futures::select_biased! {
            result = delivery => Some(result.and_then(|result| result)),
            _ = timer => None,
        }
    }

    /// Delivers a buffer event to the extension. While the handler runs,
    /// `active-buffer` reads from `buffer`.
    pub async fn dispatch_lathe_buffer_event(
        &self,
        event: lathe::LatheBufferEvent,
        buffer: Arc<dyn lathe::LatheEditorDelegate>,
    ) -> Result<()> {
        if !self.lathe_capabilities.contains(&event.capability()) {
            return Ok(());
        }
        self.call(move |_extension, store| {
            async move { lathe::dispatch_buffer_event(store, event, buffer).await }.boxed()
        })
        .await?
    }
}

#[async_trait]
impl extension::Extension for WasmExtension {
    fn manifest(&self) -> Arc<ExtensionManifest> {
        self.manifest.clone()
    }

    fn work_dir(&self) -> Arc<Path> {
        self.work_dir.clone()
    }

    async fn language_server_command(
        &self,
        language_server_id: LanguageServerName,
        language_name: LanguageName,
        worktree: Arc<dyn WorktreeDelegate>,
        status_source: EntityId,
    ) -> Result<Command> {
        self.call_with_language_server_status_source(status_source, move |extension, store| {
            async move {
                let resource = store.data_mut().table.push(worktree)?;
                let command = extension
                    .call_language_server_command(
                        store,
                        &language_server_id,
                        &language_name,
                        resource,
                    )
                    .await?
                    .map_err(|err| store.data().extension_error(err))?;

                Ok(command.into())
            }
            .boxed()
        })
        .await?
    }

    async fn language_server_initialization_options(
        &self,
        language_server_id: LanguageServerName,
        language_name: LanguageName,
        worktree: Arc<dyn WorktreeDelegate>,
        status_source: EntityId,
    ) -> Result<Option<String>> {
        self.call_with_language_server_status_source(status_source, move |extension, store| {
            async move {
                let resource = store.data_mut().table.push(worktree)?;
                let options = extension
                    .call_language_server_initialization_options(
                        store,
                        &language_server_id,
                        &language_name,
                        resource,
                    )
                    .await?
                    .map_err(|err| store.data().extension_error(err))?;
                anyhow::Ok(options)
            }
            .boxed()
        })
        .await?
    }

    async fn language_server_workspace_configuration(
        &self,
        language_server_id: LanguageServerName,
        worktree: Arc<dyn WorktreeDelegate>,
        status_source: EntityId,
    ) -> Result<Option<String>> {
        self.call_with_language_server_status_source(status_source, move |extension, store| {
            async move {
                let resource = store.data_mut().table.push(worktree)?;
                let options = extension
                    .call_language_server_workspace_configuration(
                        store,
                        &language_server_id,
                        resource,
                    )
                    .await?
                    .map_err(|err| store.data().extension_error(err))?;
                anyhow::Ok(options)
            }
            .boxed()
        })
        .await?
    }

    async fn language_server_initialization_options_schema(
        &self,
        language_server_id: LanguageServerName,
        worktree: Arc<dyn WorktreeDelegate>,
        status_source: EntityId,
    ) -> Result<Option<String>> {
        self.call_with_language_server_status_source(status_source, move |extension, store| {
            async move {
                let resource = store.data_mut().table.push(worktree)?;
                extension
                    .call_language_server_initialization_options_schema(
                        store,
                        &language_server_id,
                        resource,
                    )
                    .await
            }
            .boxed()
        })
        .await?
        .map_err(anyhow::Error::from)
    }

    async fn language_server_workspace_configuration_schema(
        &self,
        language_server_id: LanguageServerName,
        worktree: Arc<dyn WorktreeDelegate>,
        status_source: EntityId,
    ) -> Result<Option<String>> {
        self.call_with_language_server_status_source(status_source, move |extension, store| {
            async move {
                let resource = store.data_mut().table.push(worktree)?;
                extension
                    .call_language_server_workspace_configuration_schema(
                        store,
                        &language_server_id,
                        resource,
                    )
                    .await
            }
            .boxed()
        })
        .await?
        .map_err(anyhow::Error::from)
    }

    async fn language_server_additional_initialization_options(
        &self,
        language_server_id: LanguageServerName,
        target_language_server_id: LanguageServerName,
        worktree: Arc<dyn WorktreeDelegate>,
        status_source: EntityId,
    ) -> Result<Option<String>> {
        self.call_with_language_server_status_source(status_source, move |extension, store| {
            async move {
                let resource = store.data_mut().table.push(worktree)?;
                let options = extension
                    .call_language_server_additional_initialization_options(
                        store,
                        &language_server_id,
                        &target_language_server_id,
                        resource,
                    )
                    .await?
                    .map_err(|err| store.data().extension_error(err))?;
                anyhow::Ok(options)
            }
            .boxed()
        })
        .await?
    }

    async fn language_server_additional_workspace_configuration(
        &self,
        language_server_id: LanguageServerName,
        target_language_server_id: LanguageServerName,
        worktree: Arc<dyn WorktreeDelegate>,
        status_source: EntityId,
    ) -> Result<Option<String>> {
        self.call_with_language_server_status_source(status_source, move |extension, store| {
            async move {
                let resource = store.data_mut().table.push(worktree)?;
                let options = extension
                    .call_language_server_additional_workspace_configuration(
                        store,
                        &language_server_id,
                        &target_language_server_id,
                        resource,
                    )
                    .await?
                    .map_err(|err| store.data().extension_error(err))?;
                anyhow::Ok(options)
            }
            .boxed()
        })
        .await?
    }

    async fn labels_for_completions(
        &self,
        language_server_id: LanguageServerName,
        completions: Vec<Completion>,
    ) -> Result<Vec<Option<CodeLabel>>> {
        self.call(|extension, store| {
            async move {
                let labels = extension
                    .call_labels_for_completions(
                        store,
                        &language_server_id,
                        completions.into_iter().map(Into::into).collect(),
                    )
                    .await?
                    .map_err(|err| store.data().extension_error(err))?;

                Ok(labels
                    .into_iter()
                    .map(|label| label.map(Into::into))
                    .collect())
            }
            .boxed()
        })
        .await?
    }

    async fn labels_for_symbols(
        &self,
        language_server_id: LanguageServerName,
        symbols: Vec<Symbol>,
    ) -> Result<Vec<Option<CodeLabel>>> {
        self.call(|extension, store| {
            async move {
                let labels = extension
                    .call_labels_for_symbols(
                        store,
                        &language_server_id,
                        symbols.into_iter().map(Into::into).collect(),
                    )
                    .await?
                    .map_err(|err| store.data().extension_error(err))?;

                Ok(labels
                    .into_iter()
                    .map(|label| label.map(Into::into))
                    .collect())
            }
            .boxed()
        })
        .await?
    }

    async fn complete_slash_command_argument(
        &self,
        command: SlashCommand,
        arguments: Vec<String>,
    ) -> Result<Vec<SlashCommandArgumentCompletion>> {
        self.call(|extension, store| {
            async move {
                let completions = extension
                    .call_complete_slash_command_argument(store, &command.into(), &arguments)
                    .await?
                    .map_err(|err| store.data().extension_error(err))?;

                Ok(completions.into_iter().map(Into::into).collect())
            }
            .boxed()
        })
        .await?
    }

    async fn run_slash_command(
        &self,
        command: SlashCommand,
        arguments: Vec<String>,
        delegate: Option<Arc<dyn WorktreeDelegate>>,
    ) -> Result<SlashCommandOutput> {
        self.call(|extension, store| {
            async move {
                let resource = if let Some(delegate) = delegate {
                    Some(store.data_mut().table.push(delegate)?)
                } else {
                    None
                };

                let output = extension
                    .call_run_slash_command(store, &command.into(), &arguments, resource)
                    .await?
                    .map_err(|err| store.data().extension_error(err))?;

                Ok(output.into())
            }
            .boxed()
        })
        .await?
    }

    async fn context_server_command(
        &self,
        context_server_id: Arc<str>,
        project: Arc<dyn ProjectDelegate>,
    ) -> Result<Command> {
        self.call(|extension, store| {
            async move {
                let project_resource = store.data_mut().table.push(project)?;
                let command = extension
                    .call_context_server_command(store, context_server_id.clone(), project_resource)
                    .await?
                    .map_err(|err| store.data().extension_error(err))?;
                anyhow::Ok(command.into())
            }
            .boxed()
        })
        .await?
    }

    async fn context_server_configuration(
        &self,
        context_server_id: Arc<str>,
        project: Arc<dyn ProjectDelegate>,
    ) -> Result<Option<ContextServerConfiguration>> {
        self.call(|extension, store| {
            async move {
                let project_resource = store.data_mut().table.push(project)?;
                let Some(configuration) = extension
                    .call_context_server_configuration(
                        store,
                        context_server_id.clone(),
                        project_resource,
                    )
                    .await?
                    .map_err(|err| store.data().extension_error(err))?
                else {
                    return Ok(None);
                };

                Ok(Some(configuration.try_into()?))
            }
            .boxed()
        })
        .await?
    }

    async fn suggest_docs_packages(&self, provider: Arc<str>) -> Result<Vec<String>> {
        self.call(|extension, store| {
            async move {
                let packages = extension
                    .call_suggest_docs_packages(store, provider.as_ref())
                    .await?
                    .map_err(|err| store.data().extension_error(err))?;

                Ok(packages)
            }
            .boxed()
        })
        .await?
    }

    async fn index_docs(
        &self,
        provider: Arc<str>,
        package_name: Arc<str>,
        kv_store: Arc<dyn KeyValueStoreDelegate>,
    ) -> Result<()> {
        self.call(|extension, store| {
            async move {
                let kv_store_resource = store.data_mut().table.push(kv_store)?;
                extension
                    .call_index_docs(
                        store,
                        provider.as_ref(),
                        package_name.as_ref(),
                        kv_store_resource,
                    )
                    .await?
                    .map_err(|err| store.data().extension_error(err))?;

                anyhow::Ok(())
            }
            .boxed()
        })
        .await?
    }

    async fn get_dap_binary(
        &self,
        dap_name: Arc<str>,
        config: DebugTaskDefinition,
        user_installed_path: Option<PathBuf>,
        worktree: Arc<dyn WorktreeDelegate>,
    ) -> Result<DebugAdapterBinary> {
        self.call(|extension, store| {
            async move {
                let resource = store.data_mut().table.push(worktree)?;
                let dap_binary = extension
                    .call_get_dap_binary(store, dap_name, config, user_installed_path, resource)
                    .await?
                    .map_err(|err| store.data().extension_error(err))?;
                let dap_binary = dap_binary.try_into()?;
                Ok(dap_binary)
            }
            .boxed()
        })
        .await?
    }
    async fn dap_request_kind(
        &self,
        dap_name: Arc<str>,
        config: serde_json::Value,
    ) -> Result<StartDebuggingRequestArgumentsRequest> {
        self.call(|extension, store| {
            async move {
                let kind = extension
                    .call_dap_request_kind(store, dap_name, config)
                    .await?
                    .map_err(|err| store.data().extension_error(err))?;
                Ok(kind.into())
            }
            .boxed()
        })
        .await?
    }

    async fn dap_config_to_scenario(&self, config: ZedDebugConfig) -> Result<DebugScenario> {
        self.call(|extension, store| {
            async move {
                let kind = extension
                    .call_dap_config_to_scenario(store, config)
                    .await?
                    .map_err(|err| store.data().extension_error(err))?;
                Ok(kind)
            }
            .boxed()
        })
        .await?
    }

    async fn dap_locator_create_scenario(
        &self,
        locator_name: String,
        build_config_template: TaskTemplate,
        resolved_label: String,
        debug_adapter_name: String,
    ) -> Result<Option<DebugScenario>> {
        self.call(|extension, store| {
            async move {
                extension
                    .call_dap_locator_create_scenario(
                        store,
                        locator_name,
                        build_config_template,
                        resolved_label,
                        debug_adapter_name,
                    )
                    .await
            }
            .boxed()
        })
        .await?
        .map_err(anyhow::Error::from)
    }
    async fn run_dap_locator(
        &self,
        locator_name: String,
        config: SpawnInTerminal,
    ) -> Result<DebugRequest> {
        self.call(|extension, store| {
            async move {
                extension
                    .call_run_dap_locator(store, locator_name, config)
                    .await?
                    .map_err(|err| store.data().extension_error(err))
            }
            .boxed()
        })
        .await?
    }
}

pub struct WasmState {
    manifest: Arc<ExtensionManifest>,
    pub table: ResourceTable,
    ctx: WasiCtx,
    pub host: Arc<WasmHost>,
    pub(crate) capability_granter: CapabilityGranter,
    pub(crate) language_server_status_source: Option<gpui::EntityId>,
    pub(crate) lathe: lathe::LatheState,
}

type MainThreadCall = Box<dyn Send + for<'a> FnOnce(&'a mut AsyncApp) -> LocalBoxFuture<'a, ()>>;

type ExtensionCall = Box<
    dyn Send + for<'a> FnOnce(&'a mut Extension, &'a mut Store<WasmState>) -> BoxFuture<'a, ()>,
>;

fn wasm_engine(executor: &BackgroundExecutor) -> wasmtime::Engine {
    static WASM_ENGINE: OnceLock<wasmtime::Engine> = OnceLock::new();
    WASM_ENGINE
        .get_or_init(|| {
            let mut config = wasmtime::Config::new();
            config.wasm_component_model(true);
            config
                .enable_incremental_compilation(cache_store())
                .unwrap();
            // Async support introduces the issue that extension execution happens during `Future::poll`,
            // which could block an async thread.
            // https://docs.rs/wasmtime/latest/wasmtime/struct.Config.html#execution-in-poll
            //
            // Epoch interruption is a lightweight mechanism to allow the extensions to yield control
            // back to the executor at regular intervals.
            config.epoch_interruption(true);

            let engine = wasmtime::Engine::new(&config).unwrap();

            // It might be safer to do this on a non-async thread to make sure it makes progress
            // regardless of if extensions are blocking.
            // However, due to our current setup, this isn't a likely occurrence and we'd rather
            // not have a dedicated thread just for this. If it becomes an issue, we can consider
            // creating a separate thread for epoch interruption.
            let engine_ref = engine.weak();
            let executor2 = executor.clone();
            executor
                .spawn(async move {
                    // Somewhat arbitrary interval, as it isn't a guaranteed interval.
                    // But this is a rough upper bound for how long the extension execution can block on
                    // `Future::poll`.
                    const EPOCH_INTERVAL: Duration = Duration::from_millis(100);
                    loop {
                        executor2.timer(EPOCH_INTERVAL).await;
                        // Exit the loop and thread once the engine is dropped.
                        let Some(engine) = engine_ref.upgrade() else {
                            break;
                        };
                        engine.increment_epoch();
                    }
                })
                .detach();

            engine
        })
        .clone()
}

fn cache_store() -> Arc<IncrementalCompilationCache> {
    static CACHE_STORE: LazyLock<Arc<IncrementalCompilationCache>> =
        LazyLock::new(|| Arc::new(IncrementalCompilationCache::new()));
    CACHE_STORE.clone()
}

impl WasmHost {
    pub fn new(
        fs: Arc<dyn Fs>,
        http_client: Arc<dyn HttpClient>,
        managed_resources: Entity<ManagedResourceStore>,
        proxy: Arc<ExtensionHostProxy>,
        work_dir: PathBuf,
        cx: &mut App,
    ) -> Arc<Self> {
        let (tx, mut rx) = mpsc::unbounded::<MainThreadCall>();
        let task = cx.spawn(async move |cx| {
            while let Some(message) = rx.next().await {
                message(cx).await;
            }
        });

        let allow_binary_downloads = Arc::new(AtomicBool::new(
            ProjectSettings::get_global(cx).allow_binary_downloads,
        ));
        let prompt_before_binary_downloads = Arc::new(AtomicBool::new(
            ProjectSettings::get_global(cx).prompt_before_binary_downloads,
        ));
        cx.observe_global::<SettingsStore>({
            let allow_binary_downloads = allow_binary_downloads.clone();
            let prompt_before_binary_downloads = prompt_before_binary_downloads.clone();
            move |cx| {
                let settings = ProjectSettings::get_global(cx);
                allow_binary_downloads.store(settings.allow_binary_downloads, Ordering::Relaxed);
                prompt_before_binary_downloads
                    .store(settings.prompt_before_binary_downloads, Ordering::Relaxed);
            }
        })
        .detach();
        let download_consent = BinaryDownloadConsent::requester(cx);

        let extension_settings = ExtensionSettings::get_global(cx);

        Arc::new(Self {
            engine: wasm_engine(cx.background_executor()),
            fs,
            work_dir,
            http_client,
            managed_resources,
            proxy,
            release_channel: ReleaseChannel::global(cx),
            granted_capabilities: extension_settings.granted_capabilities.clone(),
            allow_binary_downloads,
            prompt_before_binary_downloads,
            download_consent,
            _main_thread_message_task: task,
            main_thread_message_tx: tx,
            lathe_ui: parking_lot::Mutex::new(None),
            lathe_grants: parking_lot::Mutex::new(Default::default()),
        })
    }

    pub fn load_extension(
        self: &Arc<Self>,
        wasm_bytes: Vec<u8>,
        manifest: &Arc<ExtensionManifest>,
        cx: &AsyncApp,
    ) -> Task<Result<WasmExtension>> {
        self.load_extension_with_lathe_capabilities(
            wasm_bytes,
            manifest,
            Default::default(),
            Default::default(),
            cx,
        )
    }

    pub fn load_extension_with_lathe_capabilities(
        self: &Arc<Self>,
        wasm_bytes: Vec<u8>,
        manifest: &Arc<ExtensionManifest>,
        lathe_declared_capabilities: collections::BTreeSet<lathe::LatheCapability>,
        lathe_capabilities: collections::BTreeSet<lathe::LatheCapability>,
        cx: &AsyncApp,
    ) -> Task<Result<WasmExtension>> {
        let this = self.clone();
        let manifest = manifest.clone();
        let executor = cx.background_executor().clone();

        // Parse version and compile component on gpui's background executor.
        // These are cpu-bound operations that don't require a tokio runtime.
        let compile_task = {
            let manifest_id = manifest.id.clone();
            let engine = this.engine.clone();

            executor.spawn(async move {
                let zed_api_version = parse_wasm_extension_version(&manifest_id, &wasm_bytes)?;
                let lathe_api_version = parse_lathe_api_version(&manifest_id, &wasm_bytes)?;
                let component = Component::from_binary(&engine, &wasm_bytes)
                    .map_err(anyhow::Error::from)
                    .context("failed to compile wasm component")?;

                anyhow::Ok((zed_api_version, lathe_api_version, component))
            })
        };

        let lathe_capabilities_for_handle = Arc::new(lathe_capabilities.clone());
        let lathe_declared_capabilities = Arc::new(lathe_declared_capabilities);
        let lathe_interrupt = lathe::InterruptHandle::default();
        let lathe_interrupt_for_store = lathe_interrupt.clone();
        let load_extension =
            |zed_api_version: Version, lathe_api_version: Option<Version>, component| async move {
                let wasi_ctx = this.build_wasi_ctx(&manifest).await?;
                let mut store = wasmtime::Store::new(
                    &this.engine,
                    WasmState {
                        ctx: wasi_ctx,
                        manifest: manifest.clone(),
                        table: ResourceTable::new(),
                        host: this.clone(),
                        capability_granter: CapabilityGranter::new(
                            this.granted_capabilities.clone(),
                            manifest.clone(),
                        ),
                        language_server_status_source: None,
                        lathe: lathe::LatheState {
                            capabilities: lathe_capabilities.clone(),
                            ..Default::default()
                        },
                    },
                );
                // Store will yield after 1 tick, and get a new deadline of 1 tick after each
                // yield, unless the host asked to interrupt the running call.
                store.set_epoch_deadline(1);
                let interrupt = lathe_interrupt_for_store.clone();
                store.epoch_deadline_callback(move |_| {
                    Ok(if interrupt.take() {
                        wasmtime::UpdateDeadline::Interrupt
                    } else {
                        wasmtime::UpdateDeadline::Yield(1)
                    })
                });

                let mut extension = match &lathe_api_version {
                    Some(lathe_api_version) => {
                        lathe::instantiate(
                            &executor,
                            &mut store,
                            this.release_channel,
                            &zed_api_version,
                            lathe_api_version,
                            &component,
                        )
                        .await?
                    }
                    None => {
                        Extension::instantiate_async(
                            &executor,
                            &mut store,
                            this.release_channel,
                            zed_api_version.clone(),
                            &component,
                        )
                        .await?
                    }
                };

                store.data_mut().lathe.initializing = true;
                let init_result = extension
                    .call_init_extension(&mut store)
                    .await
                    .map_err(anyhow::Error::from)
                    .context("failed to initialize wasm extension");
                store.data_mut().lathe.initializing = false;
                init_result?;
                let lathe_commands: Arc<[lathe::LatheCommand]> =
                    std::mem::take(&mut store.data_mut().lathe.commands).into();
                let lathe_surfaces = (
                    Arc::<[lathe::LathePanel]>::from(std::mem::take(
                        &mut store.data_mut().lathe.panels,
                    )),
                    Arc::<[lathe::LathePreview]>::from(std::mem::take(
                        &mut store.data_mut().lathe.previews,
                    )),
                    store.data().lathe.diagnostics_handler.is_some()
                        && store.data().lathe.listens_for_diagnostics,
                    store.data().lathe.window_handler.is_some(),
                    store
                        .data_mut()
                        .lathe
                        .file_watch_globs
                        .take()
                        .filter(|_| store.data().lathe.workspace_handler.is_some())
                        .and_then(|globs| {
                            // `watch-files` already checked the globs.
                            lathe_workspace::WorkspaceGlobs::new(&globs).ok()
                        })
                        .map(Arc::new),
                );

                let (tx, mut rx) = mpsc::unbounded::<ExtensionCall>();
                let extension_task = async move {
                    while let Some(call) = rx.next().await {
                        (call)(&mut extension, &mut store).await;
                    }
                };

                anyhow::Ok((
                    extension_task,
                    manifest.clone(),
                    this.work_dir.join(manifest.id.as_ref()).into(),
                    tx,
                    zed_api_version,
                    lathe_api_version,
                    lathe_commands,
                    lathe_surfaces,
                ))
            };

        cx.spawn(async move |cx| {
            let (zed_api_version, lathe_api_version, component) = compile_task.await?;

            // Run wasi-dependent operations on tokio.
            // wasmtime_wasi internally uses tokio for I/O operations.
            let (
                extension_task,
                manifest,
                work_dir,
                tx,
                zed_api_version,
                lathe_api_version,
                lathe_commands,
                (
                    lathe_panels,
                    lathe_previews,
                    lathe_listens_for_diagnostics,
                    lathe_listens_for_windows,
                    lathe_file_watch,
                ),
            ) = gpui_tokio::Tokio::spawn(
                cx,
                load_extension(zed_api_version, lathe_api_version, component),
            )
            .await??;

            // Run the extension message loop on tokio since extension
            // calls may invoke wasi functions that require a tokio runtime.
            let task = Arc::new(gpui_tokio::Tokio::spawn(cx, extension_task));

            Ok(WasmExtension {
                manifest,
                work_dir,
                _channel_closer: Arc::new(CloseChannelOnDrop(tx.clone())),
                tx,
                zed_api_version,
                lathe_api_version,
                lathe_commands,
                lathe_panels,
                lathe_previews,
                lathe_listens_for_diagnostics,
                lathe_listens_for_windows,
                lathe_file_watch,
                lathe_capabilities: lathe_capabilities_for_handle,
                lathe_declared_capabilities,
                lathe_interrupt,
                lathe_requires: Arc::from([]),
                _task: task,
            })
        })
    }

    async fn build_wasi_ctx(&self, manifest: &Arc<ExtensionManifest>) -> Result<WasiCtx> {
        let extension_work_dir = self.work_dir.join(manifest.id.as_ref());
        self.fs
            .create_dir(&extension_work_dir)
            .await
            .context("failed to create extension work dir")?;

        let permissions = wasmtime_wasi::FsPerms::ReadWrite;
        let path = SanitizedPath::new(&extension_work_dir).to_string();
        #[cfg(target_os = "windows")]
        let path = path.replace('\\', "/");

        let mut ctx = WasiCtxBuilder::new();
        ctx.inherit_stdio()
            .env("PWD", &path)
            .env("RUST_BACKTRACE", "full");

        ctx.preopened_dir(&path, ".", permissions)?;
        ctx.preopened_dir(&path, &path, permissions)?;

        Ok(ctx.build())
    }

    pub async fn writeable_path_from_extension(
        &self,
        id: &Arc<str>,
        path: &Path,
    ) -> Result<PathBuf> {
        let canonical_work_dir = self
            .fs
            .canonicalize(&self.work_dir)
            .await
            .with_context(|| format!("canonicalizing work dir {:?}", self.work_dir))?;
        let extension_work_dir = canonical_work_dir.join(id.as_ref());

        let absolute = if path.is_relative() {
            extension_work_dir.join(path)
        } else {
            path.to_path_buf()
        };

        let normalized = util::paths::normalize_lexically(&absolute)
            .map_err(|_| anyhow!("path {path:?} escapes its parent"))?;

        // Canonicalize the nearest existing ancestor to resolve any symlinks
        // in the on-disk portion of the path. Components beyond that ancestor
        // are re-appended, which lets this work for destinations that don't
        // exist yet (e.g. nested directories created by tar extraction).
        let mut existing = normalized.as_path();
        let mut tail_components = Vec::new();
        let canonical_prefix = loop {
            match self.fs.canonicalize(existing).await {
                Ok(canonical) => break canonical,
                Err(_) => {
                    if let Some(file_name) = existing.file_name() {
                        tail_components.push(file_name.to_owned());
                    }
                    existing = existing
                        .parent()
                        .context(format!("cannot resolve path {path:?}"))?;
                }
            }
        };

        let mut resolved = canonical_prefix;
        for component in tail_components.into_iter().rev() {
            resolved.push(component);
        }

        anyhow::ensure!(
            resolved.starts_with(&extension_work_dir),
            "cannot write to path {resolved:?}",
        );
        Ok(resolved)
    }
}

pub fn parse_wasm_extension_version(extension_id: &str, wasm_bytes: &[u8]) -> Result<Version> {
    let mut version = None;

    for part in wasmparser::Parser::new(0).parse_all(wasm_bytes) {
        if let wasmparser::Payload::CustomSection(s) =
            part.context("error parsing wasm extension")?
            && s.name() == "zed:api-version"
        {
            version = parse_wasm_extension_version_custom_section(s.data());
            if version.is_none() {
                bail!(
                    "extension {} has invalid zed:api-version section: {:?}",
                    extension_id,
                    s.data()
                );
            }
        }
    }

    // The reason we wait until we're done parsing all of the Wasm bytes to return the version
    // is to work around a panic that can happen inside of Wasmtime when the bytes are invalid.
    //
    // By parsing the entirety of the Wasm bytes before we return, we're able to detect this problem
    // earlier as an `Err` rather than as a panic.
    version.with_context(|| format!("extension {extension_id} has no zed:api-version section"))
}

/// Returns the Lathe API version embedded by `lathe_extension_api`, or `None`
/// for extensions that only use the Zed API.
pub fn parse_lathe_api_version(extension_id: &str, wasm_bytes: &[u8]) -> Result<Option<Version>> {
    let mut version = None;
    for part in wasmparser::Parser::new(0).parse_all(wasm_bytes) {
        if let wasmparser::Payload::CustomSection(section) =
            part.context("error parsing wasm extension")?
            && section.name() == lathe::API_VERSION_SECTION
        {
            version = Some(
                parse_wasm_extension_version_custom_section(section.data()).with_context(|| {
                    format!(
                        "extension {extension_id} has invalid {} section: {:?}",
                        lathe::API_VERSION_SECTION,
                        section.data()
                    )
                })?,
            );
        }
    }
    Ok(version)
}

fn parse_wasm_extension_version_custom_section(data: &[u8]) -> Option<Version> {
    if data.len() == 6 {
        Some(Version::new(
            u16::from_be_bytes([data[0], data[1]]) as _,
            u16::from_be_bytes([data[2], data[3]]) as _,
            u16::from_be_bytes([data[4], data[5]]) as _,
        ))
    } else {
        None
    }
}

impl WasmExtension {
    pub async fn load(
        extension_dir: &Path,
        manifest: &Arc<ExtensionManifest>,
        wasm_host: Arc<WasmHost>,
        cx: &AsyncApp,
    ) -> Result<Self> {
        let path = extension_dir.join("extension.wasm");

        let mut wasm_file = wasm_host
            .fs
            .open_sync(&path)
            .await
            .context(format!("opening wasm file, path: {path:?}"))?;

        let mut wasm_bytes = Vec::new();
        wasm_file
            .read_to_end(&mut wasm_bytes)
            .context(format!("reading wasm file, path: {path:?}"))?;

        let lathe_fields =
            crate::registry::LatheManifestFields::load(wasm_host.fs.as_ref(), extension_dir)
                .await?;
        let declared = lathe::LatheCapability::parse_all(&lathe_fields.lathe_capabilities)
            .with_context(|| format!("invalid lathe_capabilities for {}", manifest.id))?;
        let granted = wasm_host.lathe_grants().granted(&manifest.id);
        let effective = declared.intersection(&granted).copied().collect();

        let mut extension = wasm_host
            .load_extension_with_lathe_capabilities(wasm_bytes, manifest, declared, effective, cx)
            .await
            .with_context(|| format!("loading wasm extension: {}", manifest.id))?;
        extension.lathe_requires = lathe_fields.requires.into();
        Ok(extension)
    }

    async fn call_with_language_server_status_source<T, Fn>(
        &self,
        source: EntityId,
        f: Fn,
    ) -> Result<T>
    where
        T: 'static + Send,
        Fn: 'static
            + Send
            + for<'a> FnOnce(&'a mut Extension, &'a mut Store<WasmState>) -> BoxFuture<'a, T>,
    {
        self.call(move |extension, store| {
            async move {
                debug_assert!(store.data().language_server_status_source.is_none());

                // The installation-status WIT methods do not receive a worktree, so expose the
                // source through WasmState for the duration of this serialized extension call.
                // Clear it before returning so failed calls cannot affect the next invocation.
                store.data_mut().language_server_status_source = Some(source);
                let result = f(extension, store).await;
                store.data_mut().language_server_status_source = None;
                result
            }
            .boxed()
        })
        .await
    }

    pub async fn call<T, Fn>(&self, f: Fn) -> Result<T>
    where
        T: 'static + Send,
        Fn: 'static
            + Send
            + for<'a> FnOnce(&'a mut Extension, &'a mut Store<WasmState>) -> BoxFuture<'a, T>,
    {
        let (return_tx, return_rx) = oneshot::channel();
        self.tx
            .unbounded_send(Box::new(move |extension, store| {
                async {
                    let result = f(extension, store).await;
                    return_tx.send(result).ok();
                }
                .boxed()
            }))
            .map_err(|_| {
                anyhow!(
                    "wasm extension channel should not be closed yet, extension {} (id {})",
                    self.manifest.name,
                    self.manifest.id,
                )
            })?;
        return_rx.await.with_context(|| {
            format!(
                "wasm extension channel, extension {} (id {})",
                self.manifest.name, self.manifest.id,
            )
        })
    }
}

impl WasmState {
    fn on_main_thread<T, AsyncFn>(&self, f: AsyncFn) -> impl 'static + Future<Output = T>
    where
        T: 'static + Send,
        AsyncFn: 'static + Send + AsyncFnOnce(&mut AsyncApp) -> T,
    {
        let (return_tx, return_rx) = oneshot::channel();
        self.host
            .main_thread_message_tx
            .clone()
            .unbounded_send(Box::new(move |cx| {
                async {
                    let result = f(cx).await;
                    return_tx.send(result).ok();
                }
                .boxed_local()
            }))
            .unwrap_or_else(|_| {
                panic!(
                    "main thread message channel should not be closed yet, extension {} (id {})",
                    self.manifest.name, self.manifest.id,
                )
            });
        let name = self.manifest.name.clone();
        let id = self.manifest.id.clone();
        async move {
            return_rx.await.unwrap_or_else(|_| {
                panic!("main thread message channel, extension {name} (id {id})")
            })
        }
    }

    fn work_dir(&self) -> PathBuf {
        self.host.work_dir.join(self.manifest.id.as_ref())
    }

    fn extension_error(&self, message: String) -> anyhow::Error {
        anyhow!(
            "from extension \"{}\" version {}: {}",
            self.manifest.name,
            self.manifest.version,
            message
        )
    }
}

impl wasmtime::component::HasData for WasmState {
    type Data<'a> = &'a mut WasmState;
}

impl WasiView for WasmState {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.ctx,
            table: &mut self.table,
        }
    }
}

/// Wrapper around a mini-moka bounded cache for storing incremental compilation artifacts.
/// Since wasm modules have many similar elements, this can save us a lot of work at the
/// cost of a small memory footprint. However, we don't want this to be unbounded, so we use
/// a LFU/LRU cache to evict less used cache entries.
#[derive(Debug)]
struct IncrementalCompilationCache {
    cache: Cache<Vec<u8>, Vec<u8>>,
}

impl IncrementalCompilationCache {
    fn new() -> Self {
        let cache = Cache::builder()
            // Cap this at 32 MB for now. Our extensions turn into roughly 512kb in the cache,
            // which means we could store 64 completely novel extensions in the cache, but in
            // practice we will more than that, which is more than enough for our use case.
            .max_capacity(32 * 1024 * 1024)
            .weigher(|k: &Vec<u8>, v: &Vec<u8>| (k.len() + v.len()).try_into().unwrap_or(u32::MAX))
            .build();
        Self { cache }
    }
}

impl CacheStore for IncrementalCompilationCache {
    fn get(&self, key: &[u8]) -> Option<Cow<'_, [u8]>> {
        self.cache.get(key).map(|v| v.into())
    }

    fn insert(&self, key: &[u8], value: Vec<u8>) -> bool {
        self.cache.insert(key.to_vec(), value);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use extension::ExtensionHostProxy;
    use fs::FakeFs;
    use gpui::{AppContext as _, TestAppContext};
    use http_client::FakeHttpClient;
    use serde_json::json;
    use settings::SettingsStore;

    fn init_test(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let store = SettingsStore::test(cx);
            cx.set_global(store);
            release_channel::init(semver::Version::new(0, 0, 0), cx);
            extension::init(cx);
            gpui_tokio::init(cx);
        });
    }

    #[gpui::test]
    async fn test_writeable_path_rejects_escape_attempts(cx: &mut TestAppContext) {
        init_test(cx);

        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            "/work",
            json!({
                "test-extension": {
                    "legit.txt": "legitimate content"
                }
            }),
        )
        .await;
        fs.insert_tree("/outside", json!({ "secret.txt": "sensitive data" }))
            .await;
        fs.insert_symlink("/work/test-extension/escape", PathBuf::from("/outside"))
            .await;

        let host = cx.update(|cx| {
            WasmHost::new(
                fs.clone(),
                FakeHttpClient::with_200_response(),
                cx.new(|_| {
                    ManagedResourceStore::new(Default::default(), |_, _| {
                        Task::ready(managed_resources::ResourcePermission::Allowed)
                    })
                }),
                Arc::new(ExtensionHostProxy::default()),
                PathBuf::from("/work"),
                cx,
            )
        });

        let extension_id: Arc<str> = "test-extension".into();

        // A path traversing through a symlink that points outside the work dir
        // must be rejected. Canonicalization resolves the symlink before the
        // prefix check, so this is caught.
        let result = host
            .writeable_path_from_extension(
                &extension_id,
                Path::new("/work/test-extension/escape/secret.txt"),
            )
            .await;
        assert!(
            result.is_err(),
            "symlink escape should be rejected, but got: {result:?}",
        );

        // A path using `..` to escape the extension work dir must be rejected.
        let result = host
            .writeable_path_from_extension(
                &extension_id,
                Path::new("/work/test-extension/../../outside/secret.txt"),
            )
            .await;
        assert!(
            result.is_err(),
            "parent traversal escape should be rejected, but got: {result:?}",
        );

        // A legitimate path within the extension work dir should succeed.
        let result = host
            .writeable_path_from_extension(
                &extension_id,
                Path::new("/work/test-extension/legit.txt"),
            )
            .await;
        assert!(
            result.is_ok(),
            "legitimate path should be accepted, but got: {result:?}",
        );

        // A relative path with non-existent intermediate directories should
        // succeed, mirroring the integration test pattern where an extension
        // downloads a tar to e.g. "gleam-v1.2.3" (creating the directory)
        // and then references "gleam-v1.2.3/gleam" inside it.
        let result = host
            .writeable_path_from_extension(&extension_id, Path::new("new-dir/nested/binary"))
            .await;
        assert!(
            result.is_ok(),
            "relative path with non-existent parents should be accepted, but got: {result:?}",
        );

        // A symlink deeper than the immediate parent must still be caught.
        // Here "escape" is a symlink to /outside, so "escape/deep/file.txt"
        // has multiple non-existent components beyond the symlink.
        let result = host
            .writeable_path_from_extension(&extension_id, Path::new("escape/deep/nested/file.txt"))
            .await;
        assert!(
            result.is_err(),
            "symlink escape through deep non-existent path should be rejected, but got: {result:?}",
        );
    }
}
