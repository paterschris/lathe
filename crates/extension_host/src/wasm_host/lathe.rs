//! Host side of the Lathe-only extension API (`lathe:extension`).
//!
//! A Lathe extension is one wasm component that implements both a
//! `zed:extension` world and the `lathe:extension` world. It is linked against
//! the matching Zed bindings plus the Lathe imports below, and instantiated
//! once; both sets of typed bindings are then loaded from that one instance.

mod dispatch;
mod legacy_views;
mod types;
mod ui_hosts;
mod workspace_hosts;

pub(crate) use dispatch::*;
pub use types::*;

pub(crate) use workspace_hosts::*;

use super::wit::{since_v0_6_0, since_v0_8_0};
use super::{WasmState, wit::new_linker};
use anyhow::{Context as _, Result, anyhow, bail};
use collections::BTreeSet;
use gpui::AsyncApp;
use gpui::BackgroundExecutor;
use release_channel::ReleaseChannel;
use semver::Version;
use std::ops::Range;
use std::sync::{Arc, OnceLock};
use util::ResultExt as _;

pub use super::lathe_workspace::{
    LatheFileChange, LatheFileChangeKind, LatheFileContent, LatheFileEdit, LatheFileLocation,
    LatheFileOperation, LatheSearchMatch, LatheSearchOptions, LatheSearchResults,
};
use wasmtime::Store;
use wasmtime::component::{Component, Linker};

/// Lathe API versions this host implements. Extensions embed the version of
/// `lathe_extension_api` they were built with; any patch release of a
/// supported minor is accepted, because patch releases of the crate may only
/// change guest-side code, never the WIT.
pub const API_VERSION_V0_1: Version = Version::new(0, 1, 0);
/// Adds views (`lathe:extension/views@0.2.0`) on top of everything in 0.1.
pub const API_VERSION_V0_2: Version = Version::new(0, 2, 0);

/// The custom section the `lathe_extension_api` crate embeds in an extension.
pub const API_VERSION_SECTION: &str = "lathe:api-version";

wasmtime::component::bindgen!({
    imports: {
        default: async | trappable,
    },
    exports: {
        default: async,
    },
    path: "../lathe_extension_api/wit/since_v0.1.0",
    world: "lathe:extension/extension@0.1.0",
});

/// Bindings for the 0.2 world. It includes the 0.1 world unchanged, so every
/// 0.1 interface maps to the 0.1 bindings above and keeps its single host
/// implementation; only interfaces new in 0.2 need host code here.
pub mod v0_2_0 {
    wasmtime::component::bindgen!({
        imports: {
            default: async | trappable,
        },
        exports: {
            default: async,
        },
        path: "../lathe_extension_api/wit/since_v0.2.0",
        world: "lathe:extension/extension@0.2.0",
        with: {
            "lathe:extension/commands@0.1.0": super::lathe::extension::commands,
            "lathe:extension/buffers@0.1.0": super::lathe::extension::buffers,
            "lathe:extension/ui@0.1.0": super::lathe::extension::ui,
            "lathe:extension/events@0.1.0": super::lathe::extension::events,
            "lathe:extension/tasks@0.1.0": super::lathe::extension::tasks,
            "lathe:extension/extension-settings@0.1.0": super::lathe::extension::extension_settings,
        },
    });

    /// Exports that are looked up separately, so a 0.2 extension built before
    /// one of them existed still loads.
    pub mod optional {
        wasmtime::component::bindgen!({
            exports: {
                default: async,
            },
            path: "../lathe_extension_api/wit/since_v0.2.0",
            world: "lathe:extension/optional-exports@0.2.0",
        });
    }

    /// `workspace-handler`, looked up on its own for the same reason. Its
    /// types are the ones `workspace` imports use.
    pub mod workspace_exports {
        wasmtime::component::bindgen!({
            exports: {
                default: async,
            },
            path: "../lathe_extension_api/wit/since_v0.2.0",
            world: "lathe:extension/workspace-exports@0.2.0",
            with: {
                "lathe:extension/buffers@0.1.0": super::super::lathe::extension::buffers,
                "lathe:extension/workspace@0.2.0": super::lathe::extension0_2_0::workspace,
            },
        });
    }

    /// `window-handler`, looked up on its own for the same reason.
    pub mod window_exports {
        wasmtime::component::bindgen!({
            exports: {
                default: async,
            },
            path: "../lathe_extension_api/wit/since_v0.2.0",
            world: "lathe:extension/window-exports@0.2.0",
        });
    }
}

/// The Lathe exports of a loaded extension, by the API version it was built with.
pub(super) enum LatheBindings {
    V0_1(Extension),
    V0_2(v0_2_0::Extension),
}

pub use self::lathe::extension::buffers::{
    BufferEdit, BufferSnapshot as WitBufferSnapshot, ByteRange,
};
pub use self::lathe::extension::commands::CommandSpec;
pub use self::lathe::extension::events::BufferEvent as WitBufferEvent;
pub use self::lathe::extension::tasks::{TaskReveal, TaskSpec};
pub use self::lathe::extension::ui::{NotificationLevel, PickItem};

/// Whether this build accepts extensions that use the given Lathe API version.
///
/// Every channel accepts every version, including 0.2 while it's still an
/// alpha on crates.io. The channel stays a parameter so a future version can
/// be staged on Beta first.
pub fn is_supported_api_version(release_channel: ReleaseChannel, version: &Version) -> bool {
    let _ = release_channel;
    [API_VERSION_V0_1, API_VERSION_V0_2]
        .iter()
        .any(|supported| version.major == supported.major && version.minor == supported.minor)
}

/// Instantiates a component that implements the Lathe world on top of the Zed
/// world identified by `zed_api_version`, storing the Lathe bindings in the
/// store and returning the Zed bindings.
pub(super) async fn instantiate(
    executor: &BackgroundExecutor,
    store: &mut Store<WasmState>,
    release_channel: ReleaseChannel,
    zed_api_version: &Version,
    lathe_api_version: &Version,
    component: &Component,
) -> Result<super::wit::Extension> {
    if !is_supported_api_version(release_channel, lathe_api_version) {
        bail!(
            "this build of Lathe does not support version {lathe_api_version} of the Lathe extension API"
        );
    }

    let extension = if *zed_api_version >= since_v0_8_0::MIN_VERSION {
        super::wit::authorize_access_to_unreleased_wasm_api_version(release_channel)?;
        let instance =
            instantiate_component(store, component, |views| linker_v0_8_0(executor, views)).await?;
        let extension =
            since_v0_8_0::Extension::new(&mut *store, &instance).map_err(anyhow::Error::from)?;
        store.data_mut().lathe.bindings = Some(load_bindings(store, &instance, lathe_api_version)?);
        store.data_mut().lathe.diagnostics_handler =
            load_optional_exports(store, &instance, lathe_api_version);
        store.data_mut().lathe.window_handler =
            load_window_exports(store, &instance, lathe_api_version);
        store.data_mut().lathe.workspace_handler =
            load_workspace_exports(store, &instance, lathe_api_version);
        super::wit::Extension::V0_8_0(extension)
    } else if *zed_api_version >= since_v0_6_0::MIN_VERSION {
        let instance =
            instantiate_component(store, component, |views| linker_v0_6_0(executor, views)).await?;
        let extension =
            since_v0_6_0::Extension::new(&mut *store, &instance).map_err(anyhow::Error::from)?;
        store.data_mut().lathe.bindings = Some(load_bindings(store, &instance, lathe_api_version)?);
        store.data_mut().lathe.diagnostics_handler =
            load_optional_exports(store, &instance, lathe_api_version);
        store.data_mut().lathe.window_handler =
            load_window_exports(store, &instance, lathe_api_version);
        store.data_mut().lathe.workspace_handler =
            load_workspace_exports(store, &instance, lathe_api_version);
        super::wit::Extension::V0_6_0(extension)
    } else {
        bail!(
            "Lathe extensions must be built with zed_extension_api 0.6.0 or newer, \
             this one uses {zed_api_version}"
        );
    };

    Ok(extension)
}

fn load_bindings(
    store: &mut Store<WasmState>,
    instance: &wasmtime::component::Instance,
    lathe_api_version: &Version,
) -> Result<LatheBindings> {
    let bindings = if lathe_api_version.minor >= API_VERSION_V0_2.minor {
        v0_2_0::Extension::new(&mut *store, instance).map(LatheBindings::V0_2)
    } else {
        Extension::new(&mut *store, instance).map(LatheBindings::V0_1)
    };
    bindings.map_err(anyhow::Error::from).with_context(|| {
        format!("extension declares Lathe API {lathe_api_version} but does not implement it")
    })
}

/// Loads the exports a 0.2 extension may leave out. Extensions built with
/// `lathe_extension_api` 0.2.0-alpha.1 don't have them.
fn load_optional_exports(
    store: &mut Store<WasmState>,
    instance: &wasmtime::component::Instance,
    lathe_api_version: &Version,
) -> Option<v0_2_0::optional::OptionalExports> {
    if lathe_api_version.minor < API_VERSION_V0_2.minor {
        return None;
    }
    instance.get_export_index(&mut *store, None, DIAGNOSTICS_HANDLER_EXPORT)?;
    // The export is there, so failing to bind it means it has the wrong shape,
    // such as from an alpha with a different signature.
    v0_2_0::optional::OptionalExports::new(&mut *store, instance)
        .map_err(anyhow::Error::from)
        .context("binding diagnostics-handler")
        .log_err()
}

const DIAGNOSTICS_HANDLER_EXPORT: &str = "lathe:extension/diagnostics-handler@0.2.0";

/// Loads `window-handler`, which extensions built before 0.2.0-alpha.3
/// don't have.
fn load_window_exports(
    store: &mut Store<WasmState>,
    instance: &wasmtime::component::Instance,
    lathe_api_version: &Version,
) -> Option<v0_2_0::window_exports::WindowExports> {
    if lathe_api_version.minor < API_VERSION_V0_2.minor {
        return None;
    }
    instance.get_export_index(&mut *store, None, WINDOW_HANDLER_EXPORT)?;
    v0_2_0::window_exports::WindowExports::new(&mut *store, instance)
        .map_err(anyhow::Error::from)
        .context("binding window-handler")
        .log_err()
}

const WINDOW_HANDLER_EXPORT: &str = "lathe:extension/window-handler@0.2.0";

/// Loads `workspace-handler`, which extensions built before 0.2.0-alpha.4
/// don't have.
fn load_workspace_exports(
    store: &mut Store<WasmState>,
    instance: &wasmtime::component::Instance,
    lathe_api_version: &Version,
) -> Option<v0_2_0::workspace_exports::WorkspaceExports> {
    if lathe_api_version.minor < API_VERSION_V0_2.minor {
        return None;
    }
    instance.get_export_index(&mut *store, None, WORKSPACE_HANDLER_EXPORT)?;
    v0_2_0::workspace_exports::WorkspaceExports::new(&mut *store, instance)
        .map_err(anyhow::Error::from)
        .context("binding workspace-handler")
        .log_err()
}

const WORKSPACE_HANDLER_EXPORT: &str = "lathe:extension/workspace-handler@0.2.0";

/// Tells the extension the user switched Lathe windows. Does nothing for
/// extensions that don't implement `window-handler`.
pub(super) async fn dispatch_window_changed(store: &mut Store<WasmState>) -> Result<()> {
    let Some(handler) = store.data_mut().lathe.window_handler.take() else {
        return Ok(());
    };
    let result = handler
        .lathe_extension0_2_0_window_handler()
        .call_on_window_changed(&mut *store)
        .await;
    store.data_mut().lathe.window_handler = Some(handler);
    result
        .map_err(anyhow::Error::from)?
        .map_err(|error| anyhow!(error))
}

/// Which `view` type a linker's `update-view` takes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ViewsBinding {
    Current,
    /// From before `node-kind` had `image` (0.2.0-alpha.5 and earlier).
    Legacy,
}

/// Links against the current imports, falling back to the legacy
/// `update-view` for extensions built before images. wasmtime only links a
/// variant whose cases match exactly, and the API version an extension
/// embeds has no pre-release part, so trying both is the only way to tell
/// them apart. Type checking happens before anything runs, so a failed
/// first try leaves the store untouched.
async fn instantiate_component(
    store: &mut Store<WasmState>,
    component: &Component,
    linker: impl Fn(ViewsBinding) -> &'static Linker<WasmState>,
) -> Result<wasmtime::component::Instance> {
    let instance_pre = match linker(ViewsBinding::Current).instantiate_pre(component) {
        Ok(instance_pre) => instance_pre,
        Err(error) => linker(ViewsBinding::Legacy)
            .instantiate_pre(component)
            .map_err(|_| anyhow::Error::from(error))
            .context("failed to instantiate Lathe extension")?,
    };
    instance_pre
        .instantiate_async(&mut *store)
        .await
        .map_err(anyhow::Error::from)
        .context("failed to instantiate Lathe extension")
}

/// The 0.2 world includes every 0.1 import, so one linker serves extensions
/// built against either version; a 0.1 extension simply doesn't import the
/// 0.2 interfaces.
fn add_lathe_imports(linker: &mut Linker<WasmState>, views: ViewsBinding) -> wasmtime::Result<()> {
    v0_2_0::Extension::add_to_linker::<_, WasmState>(linker, |state| state)?;
    if views == ViewsBinding::Legacy {
        legacy_views::shadow_update_view(linker)?;
    }
    Ok(())
}

/// One linker per Zed API version and views binding, built on first use.
type LinkerCells = [OnceLock<Linker<WasmState>>; 2];

fn cached_linker(
    cells: &'static LinkerCells,
    executor: &BackgroundExecutor,
    views: ViewsBinding,
    add_zed_imports: fn(&mut Linker<WasmState>) -> wasmtime::Result<()>,
) -> &'static Linker<WasmState> {
    let cell = match views {
        ViewsBinding::Current => &cells[0],
        ViewsBinding::Legacy => &cells[1],
    };
    cell.get_or_init(|| {
        new_linker(executor, |linker| {
            add_zed_imports(linker)?;
            add_lathe_imports(linker, views)
        })
    })
}

fn linker_v0_8_0(executor: &BackgroundExecutor, views: ViewsBinding) -> &'static Linker<WasmState> {
    static LINKERS: LinkerCells = [const { OnceLock::new() }; 2];
    cached_linker(&LINKERS, executor, views, |linker| {
        since_v0_8_0::Extension::add_to_linker::<_, WasmState>(linker, |state| state)
    })
}

fn linker_v0_6_0(executor: &BackgroundExecutor, views: ViewsBinding) -> &'static Linker<WasmState> {
    static LINKERS: LinkerCells = [const { OnceLock::new() }; 2];
    cached_linker(&LINKERS, executor, views, |linker| {
        since_v0_6_0::Extension::add_to_linker::<_, WasmState>(linker, |state| state)
    })
}

/// Per-extension Lathe state kept in the wasm store.
#[derive(Default)]
pub struct LatheState {
    pub(super) bindings: Option<LatheBindings>,
    /// Set when a 0.2 extension implements `diagnostics-handler`.
    pub(super) diagnostics_handler: Option<v0_2_0::optional::OptionalExports>,
    /// Set when a 0.2 extension implements `window-handler`.
    pub(super) window_handler: Option<v0_2_0::window_exports::WindowExports>,
    /// Set when a 0.2 extension implements `workspace-handler`.
    pub(super) workspace_handler: Option<v0_2_0::workspace_exports::WorkspaceExports>,
    /// The globs the extension passed to `watch-files` while it initialized.
    pub(super) file_watch_globs: Option<Vec<String>>,
    /// Whether the extension called `listen-for-changes` while it initialized.
    /// Every extension built with `lathe_extension_api` exports the handler,
    /// so the export alone doesn't say it wants the calls.
    pub(super) listens_for_diagnostics: bool,
    /// Ids of the views this extension has created, to cap how many it keeps.
    pub(super) view_ids: collections::HashSet<Arc<str>>,
    /// Commands may only be registered while the extension initializes.
    pub(super) initializing: bool,
    pub(super) commands: Vec<LatheCommand>,
    pub(super) panels: Vec<LathePanel>,
    pub(super) previews: Vec<LathePreview>,
    pub(super) capabilities: BTreeSet<LatheCapability>,
    /// The editor the currently running command was invoked from, or the
    /// buffer the currently running event handler is about.
    pub(super) editor: Option<Arc<dyn LatheEditorDelegate>>,
    /// Prompts are only allowed while a command runs, so an event can never
    /// open a dialog on its own.
    pub(super) running_command: bool,
    /// The window the user action being handled came from. Extensions may
    /// take a while to act, and the user may switch windows meanwhile.
    pub(super) action_window: Option<gpui::AnyWindowHandle>,
}

impl LatheState {
    pub(super) fn require(&self, capability: LatheCapability) -> Result<()> {
        if !self.capabilities.contains(&capability) {
            bail!(
                "this extension did not declare the {:?} capability; add it to \
                 lathe_capabilities in extension.toml",
                capability.name()
            );
        }
        Ok(())
    }

    fn editor(&self) -> Option<Arc<dyn LatheEditorDelegate>> {
        self.editor.clone()
    }
}

pub(super) fn is_valid_command_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id.chars().all(|character| {
            character.is_ascii_lowercase() || character.is_ascii_digit() || character == '-'
        })
}

impl lathe::extension::commands::Host for WasmState {
    async fn register_command(
        &mut self,
        spec: CommandSpec,
    ) -> wasmtime::Result<Result<(), String>> {
        Ok(register_command(&mut self.lathe, spec).map_err(|error| error.to_string()))
    }
}

impl lathe::extension::buffers::Host for WasmState {
    async fn active_buffer(
        &mut self,
    ) -> wasmtime::Result<Result<Option<WitBufferSnapshot>, String>> {
        if let Err(error) = self.lathe.require(LatheCapability::BufferRead) {
            return Ok(Err(error.to_string()));
        }
        let Some(editor) = self.lathe.editor() else {
            return Ok(Ok(None));
        };
        let snapshot = self
            .on_main_thread(async move |cx| editor.snapshot(cx))
            .await;
        Ok(snapshot
            .map(|snapshot| {
                snapshot.map(|snapshot| WitBufferSnapshot {
                    version: snapshot.version,
                    path: snapshot.path,
                    abs_path: snapshot.abs_path,
                    worktree_root: snapshot.worktree_root,
                    language: snapshot.language,
                    text: snapshot.text,
                    selections: snapshot.selections.into_iter().map(to_byte_range).collect(),
                })
            })
            .map_err(|error| format!("{error:#}")))
    }

    async fn edit_active_buffer(
        &mut self,
        version: u64,
        edits: Vec<BufferEdit>,
    ) -> wasmtime::Result<Result<(), String>> {
        if let Err(error) = self.lathe.require(LatheCapability::BufferWrite) {
            return Ok(Err(error.to_string()));
        }
        let Some(editor) = self.lathe.editor() else {
            return Ok(Err("this command was not run from an editor".into()));
        };
        let edits = match edits
            .into_iter()
            .map(|edit| Ok((from_byte_range(edit.range)?, edit.text)))
            .collect::<Result<Vec<_>>>()
        {
            Ok(edits) => edits,
            Err(error) => return Ok(Err(error.to_string())),
        };
        let result = self
            .on_main_thread(async move |cx| editor.edit(version, edits, cx))
            .await;
        Ok(result.map_err(|error| format!("{error:#}")))
    }

    async fn select_in_active_buffer(
        &mut self,
        version: u64,
        ranges: Vec<ByteRange>,
    ) -> wasmtime::Result<Result<(), String>> {
        if let Err(error) = self.lathe.require(LatheCapability::BufferWrite) {
            return Ok(Err(error.to_string()));
        }
        let Some(editor) = self.lathe.editor() else {
            return Ok(Err("this command was not run from an editor".into()));
        };
        let ranges = match ranges
            .into_iter()
            .map(from_byte_range)
            .collect::<Result<Vec<_>>>()
        {
            Ok(ranges) => ranges,
            Err(error) => return Ok(Err(error.to_string())),
        };
        let result = self
            .on_main_thread(async move |cx| editor.select(version, ranges, cx))
            .await;
        Ok(result.map_err(|error| format!("{error:#}")))
    }
}

fn to_byte_range(range: Range<usize>) -> ByteRange {
    ByteRange {
        start: range.start as u64,
        end: range.end as u64,
    }
}

fn from_byte_range(range: ByteRange) -> Result<Range<usize>> {
    let start = usize::try_from(range.start).context("range start out of bounds")?;
    let end = usize::try_from(range.end).context("range end out of bounds")?;
    Ok(start..end)
}

fn register_command(state: &mut LatheState, spec: CommandSpec) -> Result<()> {
    if !state.initializing {
        bail!("commands can only be registered while the extension initializes");
    }
    if !is_valid_command_id(&spec.id) {
        bail!(
            "invalid command id {:?}: use 1 to 64 lowercase letters, digits and `-`",
            spec.id
        );
    }
    let title = spec.title.trim();
    if title.is_empty() {
        bail!("command {:?} needs a title", spec.id);
    }
    if state.commands.iter().any(|command| *command.id == spec.id) {
        bail!("command {:?} is already registered", spec.id);
    }
    state.commands.push(LatheCommand {
        id: spec.id.into(),
        title: title.into(),
    });
    Ok(())
}

#[cfg(test)]
mod tests;
