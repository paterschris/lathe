use std::future::Future;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context as _, Result};
use collections::{HashMap, HashSet};
use command_palette_hooks::CommandPaletteFilter;
use futures::FutureExt;
use futures::future::Shared;
use gpui::{
    App, Context, Entity, EntityId, Global, SharedString, Subscription, Task, TaskExt, prelude::*,
};
use jupyter_websocket_client::RemoteServer;
use language::{Language, LanguageName};
use project::{Fs, Project, ProjectPath, WorktreeId};
use remote::RemoteConnectionOptions;
use settings::{Settings, SettingsStore};
use util::{ResultExt as _, rel_path::RelPath};

use crate::kernels::{
    Kernel, PythonEnvKernelSpecification, list_remote_kernelspecs, local_kernel_specifications,
    python_env_kernel_specifications, wsl_kernel_specifications,
};
use crate::{JupyterSettings, KernelSpecification, Session};

struct GlobalReplStore(Entity<ReplStore>);

impl Global for GlobalReplStore {}

pub struct ReplStore {
    fs: Arc<dyn Fs>,
    enabled: bool,
    /// Each editor's sessions with the language they run, least recently used first.
    sessions: HashMap<EntityId, Vec<(LanguageName, Entity<Session>)>>,
    kernel_specifications: Vec<KernelSpecification>,
    kernelspecs_initialized: bool,
    kernelspecs_loaded: bool,
    /// Suppresses kernel discovery. Discovery shells out to probe interpreters, which
    /// makes any test that renders a kernel selector non-deterministic.
    discovery_disabled: bool,
    #[cfg(test)]
    kernelspecs_for_next_rescan: Option<Vec<KernelSpecification>>,
    /// Each worktree's chosen kernels with the language they were chosen for, oldest first.
    selected_kernels_for_worktree: HashMap<WorktreeId, Vec<(LanguageName, KernelSpecification)>>,
    /// Kernels chosen while a particular file was open. Only these override a kernel the
    /// file declares: a choice made in another file says nothing about this one.
    selected_kernels_for_file: HashMap<(ProjectPath, LanguageName), KernelSpecification>,
    kernel_specifications_for_worktree: HashMap<WorktreeId, Vec<KernelSpecification>>,
    active_python_toolchain_for_worktree: HashMap<WorktreeId, SharedString>,
    remote_worktrees: HashSet<WorktreeId>,
    fetching_python_kernelspecs: HashMap<WorktreeId, Shared<Task<()>>>,
    worktree_roots: HashMap<WorktreeId, Arc<Path>>,
    _subscriptions: Vec<Subscription>,
}

impl ReplStore {
    const NAMESPACE: &'static str = "repl";

    pub(crate) fn init(fs: Arc<dyn Fs>, cx: &mut App) {
        let store = cx.new(move |cx| Self::new(fs, cx));
        cx.set_global(GlobalReplStore(store))
    }

    pub fn global(cx: &App) -> Entity<Self> {
        cx.global::<GlobalReplStore>().0.clone()
    }

    pub fn new(fs: Arc<dyn Fs>, cx: &mut Context<Self>) -> Self {
        let subscriptions = vec![
            cx.observe_global::<SettingsStore>(move |this, cx| {
                this.set_enabled(JupyterSettings::enabled(cx), cx);
            }),
            cx.on_app_quit(Self::shutdown_all_sessions),
        ];

        let this = Self {
            fs,
            enabled: JupyterSettings::enabled(cx),
            sessions: HashMap::default(),
            kernel_specifications: Vec::new(),
            kernelspecs_initialized: false,
            kernelspecs_loaded: false,
            discovery_disabled: false,
            #[cfg(test)]
            kernelspecs_for_next_rescan: None,
            _subscriptions: subscriptions,
            kernel_specifications_for_worktree: HashMap::default(),
            selected_kernels_for_worktree: HashMap::default(),
            selected_kernels_for_file: HashMap::default(),
            active_python_toolchain_for_worktree: HashMap::default(),
            remote_worktrees: HashSet::default(),
            fetching_python_kernelspecs: HashMap::default(),
            worktree_roots: HashMap::default(),
        };
        this.on_enabled_changed(cx);
        this
    }

    pub fn fs(&self) -> &Arc<dyn Fs> {
        &self.fs
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn has_python_kernelspecs(&self, worktree_id: WorktreeId) -> bool {
        self.kernel_specifications_for_worktree
            .contains_key(&worktree_id)
    }

    pub fn kernel_specifications_for_worktree(
        &self,
        worktree_id: WorktreeId,
    ) -> impl Iterator<Item = &KernelSpecification> {
        let global_specs = if self.remote_worktrees.contains(&worktree_id) {
            None
        } else {
            Some(self.kernel_specifications.iter())
        };

        self.kernel_specifications_for_worktree
            .get(&worktree_id)
            .into_iter()
            .flat_map(|specs| specs.iter())
            .chain(global_specs.into_iter().flatten())
    }

    pub fn pure_jupyter_kernel_specifications(&self) -> impl Iterator<Item = &KernelSpecification> {
        self.kernel_specifications.iter()
    }

    pub fn sessions(&self) -> impl Iterator<Item = &Entity<Session>> {
        self.sessions.values().flatten().map(|(_, session)| session)
    }

    fn set_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.enabled == enabled {
            return;
        }

        self.enabled = enabled;
        self.on_enabled_changed(cx);
    }

    fn on_enabled_changed(&self, cx: &mut Context<Self>) {
        if !self.enabled {
            CommandPaletteFilter::update_global(cx, |filter, _cx| {
                filter.hide_namespace(Self::NAMESPACE);
            });

            return;
        }

        CommandPaletteFilter::update_global(cx, |filter, _cx| {
            filter.show_namespace(Self::NAMESPACE);
        });

        cx.notify();
    }

    pub fn mark_ipykernel_installed(
        &mut self,
        cx: &mut Context<Self>,
        spec: &PythonEnvKernelSpecification,
    ) {
        for specs in self.kernel_specifications_for_worktree.values_mut() {
            for kernel_spec in specs.iter_mut() {
                if let KernelSpecification::PythonEnv(env_spec) = kernel_spec {
                    if env_spec == spec {
                        env_spec.has_ipykernel = true;
                    }
                }
            }
        }
        cx.notify();
    }

    pub fn refresh_python_kernelspecs(
        &mut self,
        worktree_id: WorktreeId,
        project: &Entity<Project>,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        if self.discovery_disabled {
            return Task::ready(Ok(()));
        }

        // An in-flight fetch used to report itself as immediately finished. Callers that
        // wait for discovery before choosing a kernel then raced it, saw only the global
        // kernelspecs, and settled for a bare `python3` over the project's environment.
        if let Some(in_flight) = self.fetching_python_kernelspecs.get(&worktree_id).cloned() {
            return cx.background_spawn(async move {
                in_flight.await;
                Ok(())
            });
        }

        let is_remote = project.read(cx).is_remote();
        // WSL does require access to global kernel specs, so we only exclude remote worktrees that aren't WSL.
        // TODO: a better way to handle WSL vs SSH/remote projects,
        let is_wsl_remote = project
            .read(cx)
            .remote_connection_options(cx)
            .map_or(false, |opts| {
                matches!(opts, RemoteConnectionOptions::Wsl(_))
            });
        let worktree_root = project
            .read(cx)
            .worktree_for_id(worktree_id, cx)
            .map(|worktree| worktree.read(cx).abs_path());
        let kernel_specifications_task = python_env_kernel_specifications(project, worktree_id, cx);
        let active_toolchain = project.read(cx).active_toolchain(
            ProjectPath {
                worktree_id,
                path: RelPath::empty_arc(),
            },
            LanguageName::new_static("Python"),
            cx,
        );

        let task = cx.spawn(async move |this, cx| {
            let kernel_specifications_res = kernel_specifications_task.await;

            let kernel_specifications =
                match kernel_specifications_res.context("getting python kernelspecs") {
                    Ok(kernel_specifications) => kernel_specifications,
                    Err(error) => {
                        log::error!("{error:#}");
                        this.update(cx, |this, _cx| {
                            this.fetching_python_kernelspecs.remove(&worktree_id);
                        })
                        .ok();
                        return;
                    }
                };

            let active_toolchain_path = active_toolchain.await.map(|toolchain| toolchain.path);

            this.update(cx, |this, cx| {
                this.kernel_specifications_for_worktree
                    .insert(worktree_id, kernel_specifications);
                if let Some(worktree_root) = worktree_root {
                    this.worktree_roots.insert(worktree_id, worktree_root);
                }
                if let Some(path) = active_toolchain_path {
                    this.active_python_toolchain_for_worktree
                        .insert(worktree_id, path);
                }
                if is_remote && !is_wsl_remote {
                    this.remote_worktrees.insert(worktree_id);
                } else {
                    this.remote_worktrees.remove(&worktree_id);
                }
                // Cleared only once the specs are in place, so a caller arriving late
                // never sees "not fetching" alongside an empty result.
                this.fetching_python_kernelspecs.remove(&worktree_id);
                cx.notify();
            })
            .ok();
        });

        let task = task.shared();
        self.fetching_python_kernelspecs
            .insert(worktree_id, task.clone());

        cx.background_spawn(async move {
            task.await;
            Ok(())
        })
    }

    fn get_remote_kernel_specifications(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<Task<Result<Vec<KernelSpecification>>>> {
        match (
            std::env::var("JUPYTER_SERVER"),
            std::env::var("JUPYTER_TOKEN"),
        ) {
            (Ok(server), Ok(token)) => {
                let remote_server = RemoteServer {
                    base_url: server,
                    token,
                };
                let http_client = cx.http_client();
                Some(cx.spawn(async move |_, _| {
                    list_remote_kernelspecs(remote_server, http_client)
                        .await
                        .map(|specs| {
                            specs
                                .into_iter()
                                .map(KernelSpecification::JupyterServer)
                                .collect()
                        })
                }))
            }
            _ => None,
        }
    }

    /// Turns off kernel discovery for this store.
    ///
    /// Discovery runs `python -c "import ipykernel"` per environment it finds, so a test
    /// that renders a kernel selector otherwise does real subprocess IO and trips the
    /// scheduler's non-determinism check.
    #[cfg(any(test, feature = "test-support"))]
    pub fn disable_discovery(&mut self) {
        self.discovery_disabled = true;
    }

    pub fn ensure_kernelspecs(&mut self, cx: &mut Context<Self>) {
        if self.kernelspecs_initialized || self.discovery_disabled {
            return;
        }
        self.kernelspecs_initialized = true;
        self.refresh_kernelspecs(cx).detach_and_log_err(cx);
    }

    /// Looks for kernels again, including Python environments in `python_project`.
    ///
    /// Nothing watches for kernels being installed, so this is how one that was added
    /// while the app is open gets noticed. Returns `None` when discovery is off.
    pub(crate) fn rescan_kernels(
        &mut self,
        worktree_id: WorktreeId,
        python_project: Option<Entity<Project>>,
        cx: &mut Context<Self>,
    ) -> Option<Task<()>> {
        #[cfg(test)]
        if let Some(kernelspecs) = self.kernelspecs_for_next_rescan.take() {
            return Some(cx.spawn(async move |this, cx| {
                this.update(cx, |this, cx| {
                    this.set_kernel_specs_for_testing(kernelspecs, cx);
                })
                .ok();
            }));
        }
        if self.discovery_disabled {
            return None;
        }

        self.kernelspecs_initialized = true;
        let kernels = self.refresh_kernelspecs(cx);
        let python_environments = python_project
            .map(|project| self.refresh_python_kernelspecs(worktree_id, &project, cx));
        Some(cx.background_spawn(async move {
            kernels.await.log_err();
            if let Some(python_environments) = python_environments {
                python_environments.await.log_err();
            }
        }))
    }

    pub fn refresh_kernelspecs(&mut self, cx: &mut Context<Self>) -> Task<Result<()>> {
        let local_kernel_specifications = local_kernel_specifications(self.fs.clone());
        let wsl_kernel_specifications = wsl_kernel_specifications(cx.background_executor().clone());
        let remote_kernel_specifications = self.get_remote_kernel_specifications(cx);

        let all_specs = cx.background_spawn(async move {
            let mut all_specs = local_kernel_specifications
                .await?
                .into_iter()
                .map(KernelSpecification::Jupyter)
                .collect::<Vec<_>>();

            if let Ok(wsl_specs) = wsl_kernel_specifications.await {
                all_specs.extend(wsl_specs);
            }

            if let Some(remote_task) = remote_kernel_specifications
                && let Ok(remote_specs) = remote_task.await
            {
                all_specs.extend(remote_specs);
            }

            anyhow::Ok(all_specs)
        });

        cx.spawn(async move |this, cx| {
            let all_specs = all_specs.await;

            if let Ok(specs) = all_specs {
                this.update(cx, |this, cx| {
                    this.kernel_specifications = specs;
                    this.kernelspecs_loaded = true;
                    cx.notify();
                })
                .ok();
            }

            anyhow::Ok(())
        })
    }

    pub fn set_active_kernelspec(
        &mut self,
        worktree_id: WorktreeId,
        language: LanguageName,
        kernelspec: KernelSpecification,
        cx: &mut Context<Self>,
    ) {
        // The in-memory map is the whole of the selection, so a choice made here used to
        // die with the process and the next launch fell back to auto-detection. Persist
        // by path rather than name: several environments share the name
        // "Python 3.12.13 (venv)", and only the path tells them apart.
        let kernel_language = kernelspec.language().to_lowercase();
        let path = kernelspec.path().to_string();
        settings::update_settings_file(self.fs.clone(), cx, move |settings, _| {
            settings
                .editor
                .jupyter
                .get_or_insert_default()
                .kernel_selections
                .get_or_insert_default()
                .insert(kernel_language, path);
        });

        let selected_kernels = self
            .selected_kernels_for_worktree
            .entry(worktree_id)
            .or_default();
        selected_kernels.retain(|(selected_for, _)| *selected_for != language);
        selected_kernels.push((language, kernelspec));
    }

    pub fn active_python_toolchain_path(&self, worktree_id: WorktreeId) -> Option<&SharedString> {
        self.active_python_toolchain_for_worktree.get(&worktree_id)
    }

    /// The kernel chosen for `language`, or the latest choice when there is no language.
    pub fn selected_kernel(
        &self,
        worktree_id: WorktreeId,
        language: Option<&Language>,
    ) -> Option<&KernelSpecification> {
        let selected_kernels = self.selected_kernels_for_worktree.get(&worktree_id)?;
        let Some(language) = language else {
            return selected_kernels.last().map(|(_, kernelspec)| kernelspec);
        };
        selected_kernels
            .iter()
            .find(|(selected_for, _)| *selected_for == language.name())
            .or_else(|| {
                selected_kernels.iter().rev().find(|(_, kernelspec)| {
                    language.matches_kernel_language(kernelspec.language().as_ref())
                })
            })
            .map(|(_, kernelspec)| kernelspec)
    }

    pub(crate) fn select_kernel_for_file(
        &mut self,
        path: ProjectPath,
        language: LanguageName,
        kernelspec: KernelSpecification,
    ) {
        self.selected_kernels_for_file
            .insert((path, language), kernelspec);
    }

    pub(crate) fn selected_kernel_for_file(
        &self,
        path: ProjectPath,
        language: LanguageName,
    ) -> Option<&KernelSpecification> {
        self.selected_kernels_for_file.get(&(path, language))
    }

    /// Finds a kernel by the name Jupyter knows it by, as written in document metadata.
    pub(crate) fn kernelspec_named(
        &self,
        worktree_id: WorktreeId,
        name: &str,
    ) -> Option<&KernelSpecification> {
        self.kernel_specifications_for_worktree(worktree_id)
            .find(|kernelspec| {
                let kernel_name = match kernelspec {
                    KernelSpecification::Jupyter(spec) => &spec.name,
                    KernelSpecification::JupyterServer(spec) => &spec.name,
                    KernelSpecification::SshRemote(spec) => &spec.name,
                    KernelSpecification::WslRemote(spec) => &spec.name,
                    KernelSpecification::PythonEnv(_) => return false,
                };
                kernel_name.eq_ignore_ascii_case(name)
            })
    }

    pub(crate) fn is_discovering_kernels(&self, worktree_id: WorktreeId) -> bool {
        !self.kernelspecs_loaded || self.fetching_python_kernelspecs.contains_key(&worktree_id)
    }

    pub(crate) fn kernelspecs_loaded(&self) -> bool {
        self.kernelspecs_loaded
    }

    fn is_inside_worktree(&self, worktree_id: WorktreeId, spec: &KernelSpecification) -> bool {
        self.worktree_roots
            .get(&worktree_id)
            .is_some_and(|root| Path::new(spec.path().as_ref()).starts_with(root))
    }

    /// The single environment to present as the project's kernel.
    ///
    /// An environment living inside the worktree wins. Zed's active Python toolchain can
    /// resolve to an interpreter from an unrelated directory, and recommending that sends
    /// the user's ipykernel install somewhere this project never uses.
    pub fn recommended_kernel(&self, worktree_id: WorktreeId) -> Option<&KernelSpecification> {
        let local_with_ipykernel = self
            .kernel_specifications_for_worktree(worktree_id)
            .find(|spec| spec.has_ipykernel() && self.is_inside_worktree(worktree_id, spec));
        if local_with_ipykernel.is_some() {
            return local_with_ipykernel;
        }

        let local = self
            .kernel_specifications_for_worktree(worktree_id)
            .find(|spec| self.is_inside_worktree(worktree_id, spec));
        if local.is_some() {
            return local;
        }

        let active_path = self.active_python_toolchain_path(worktree_id)?;
        self.kernel_specifications_for_worktree(worktree_id)
            .find(|spec| spec.path().as_ref() == active_path.as_ref())
    }

    pub fn is_recommended_kernel(
        &self,
        worktree_id: WorktreeId,
        spec: &KernelSpecification,
    ) -> bool {
        self.recommended_kernel(worktree_id)
            .is_some_and(|recommended| recommended.path() == spec.path())
    }

    pub fn active_kernelspec(
        &self,
        worktree_id: WorktreeId,
        language_at_cursor: Option<Arc<Language>>,
        cx: &App,
    ) -> Option<KernelSpecification> {
        if let Some(selected) = self.selected_kernel(worktree_id, language_at_cursor.as_deref()) {
            return Some(selected.clone());
        }

        let language_at_cursor = language_at_cursor?;

        // Launch what the picker badges as recommended, so the two cannot disagree.
        let recommended = self
            .recommended_kernel(worktree_id)
            .filter(|spec| {
                spec.has_ipykernel()
                    && language_at_cursor.matches_kernel_language(spec.language().as_ref())
            })
            .cloned();
        if recommended.is_some() {
            return recommended;
        }

        // Then try the first PythonEnv with ipykernel matching the language
        let python_env = self
            .kernel_specifications_for_worktree(worktree_id)
            .find(|spec| {
                matches!(spec, KernelSpecification::PythonEnv(_))
                    && spec.has_ipykernel()
                    && language_at_cursor.matches_kernel_language(spec.language().as_ref())
            })
            .cloned();
        if python_env.is_some() {
            return python_env;
        }

        // Fall back to legacy name-based and language-based matching
        self.kernelspec_legacy_by_lang_only(worktree_id, language_at_cursor, cx)
    }

    fn kernelspec_legacy_by_lang_only(
        &self,
        worktree_id: WorktreeId,
        language_at_cursor: Arc<Language>,
        cx: &App,
    ) -> Option<KernelSpecification> {
        let settings = JupyterSettings::get_global(cx);
        let selected_kernel = settings
            .kernel_selections
            .get(language_at_cursor.code_fence_block_name().as_ref());

        let found_by_name = self
            .kernel_specifications_for_worktree(worktree_id)
            .find(|runtime_specification| {
                if let (Some(selected), KernelSpecification::Jupyter(runtime_specification)) =
                    (selected_kernel, runtime_specification)
                {
                    return runtime_specification.name.to_lowercase() == selected.to_lowercase();
                }
                false
            })
            .cloned();

        if let Some(found_by_name) = found_by_name {
            return Some(found_by_name);
        }

        // `set_active_kernelspec` records the selection as a path. Matched after the
        // name lookup so settings written by hand, which name a kernel, still win.
        if let Some(selected_kernel) = selected_kernel {
            let found_by_path = self
                .kernel_specifications_for_worktree(worktree_id)
                .find(|spec| spec.path().as_ref() == selected_kernel.as_str())
                .cloned();
            if found_by_path.is_some() {
                return found_by_path;
            }
        }

        self.kernel_specifications_for_worktree(worktree_id)
            .find(|spec| {
                spec.has_ipykernel()
                    && language_at_cursor.matches_kernel_language(spec.language().as_ref())
            })
            .cloned()
    }

    /// The session that runs `language` in an editor.
    ///
    /// Languages that share a kernel share a session, so TypeScript and JavaScript blocks
    /// see each other's variables under Deno.
    pub fn session_for_language(
        &self,
        editor_id: EntityId,
        language: &Language,
        cx: &App,
    ) -> Option<&Entity<Session>> {
        let sessions = self.sessions.get(&editor_id)?;
        sessions
            .iter()
            .find(|(session_language, _)| *session_language == language.name())
            .or_else(|| {
                sessions.iter().rev().find(|(_, session)| {
                    let kernel_language = session.read(cx).kernel_specification.language();
                    language.matches_kernel_language(kernel_language.as_ref())
                })
            })
            .map(|(_, session)| session)
    }

    pub fn latest_session(&self, editor_id: EntityId) -> Option<&Entity<Session>> {
        let (_, session) = self.sessions.get(&editor_id)?.last()?;
        Some(session)
    }

    pub fn editor_sessions(&self, editor_id: EntityId) -> impl Iterator<Item = &Entity<Session>> {
        self.sessions
            .get(&editor_id)
            .into_iter()
            .flatten()
            .map(|(_, session)| session)
    }

    pub fn insert_session(
        &mut self,
        editor_id: EntityId,
        language: LanguageName,
        session: Entity<Session>,
    ) {
        let sessions = self.sessions.entry(editor_id).or_default();
        sessions.retain(|(session_language, _)| *session_language != language);
        sessions.push((language, session));
    }

    pub fn mark_session_used(&mut self, editor_id: EntityId, session_id: EntityId) {
        if let Some(sessions) = self.sessions.get_mut(&editor_id)
            && let Some(index) = sessions
                .iter()
                .position(|(_, session)| session.entity_id() == session_id)
        {
            let session = sessions.remove(index);
            sessions.push(session);
        }
    }

    pub fn remove_session(&mut self, session_id: EntityId) {
        self.sessions.retain(|_, sessions| {
            sessions.retain(|(_, session)| session.entity_id() != session_id);
            !sessions.is_empty()
        });
    }

    fn shutdown_all_sessions(
        &mut self,
        cx: &mut Context<Self>,
    ) -> impl Future<Output = ()> + use<> {
        for (_, session) in self.sessions.values().flatten() {
            session.update(cx, |session, _cx| {
                if let Kernel::RunningKernel(mut kernel) =
                    std::mem::replace(&mut session.kernel, Kernel::Shutdown)
                {
                    kernel.kill();
                }
            });
        }
        self.sessions.clear();
        futures::future::ready(())
    }
    #[cfg(test)]
    pub fn set_kernelspecs_for_next_rescan(&mut self, specs: Vec<KernelSpecification>) {
        self.kernelspecs_for_next_rescan = Some(specs);
    }

    #[cfg(test)]
    pub fn set_kernel_specs_for_testing(
        &mut self,
        specs: Vec<KernelSpecification>,
        cx: &mut Context<Self>,
    ) {
        self.kernel_specifications = specs;
        self.kernelspecs_loaded = true;
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use project::FakeFs;
    use std::path::PathBuf;

    fn python_env(name: &str, path: &str, has_ipykernel: bool) -> KernelSpecification {
        KernelSpecification::PythonEnv(PythonEnvKernelSpecification {
            venv_path: None,
            name: name.to_string(),
            path: PathBuf::from(path),
            kernelspec: jupyter_protocol::JupyterKernelspec {
                argv: Vec::new(),
                display_name: name.to_string(),
                language: "python".to_string(),
                metadata: None,
                interrupt_mode: None,
                env: None,
            },
            has_ipykernel,
            environment_kind: Some("venv".to_string()),
        })
    }

    #[gpui::test]
    fn test_recommends_the_environment_inside_the_project(cx: &mut gpui::TestAppContext) {
        let fs = FakeFs::new(cx.executor());
        cx.update(|cx| {
            let settings_store = settings::SettingsStore::test(cx);
            cx.set_global(settings_store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
            ReplStore::init(fs, cx);
        });

        let worktree_id = WorktreeId::from_usize(1);
        let outside = python_env("Python (venv)", "/elsewhere/venv/bin/python", true);
        let inside = python_env("Python (venv)", "/project/.venv/bin/python", true);

        cx.update(|cx| {
            ReplStore::global(cx).update(cx, |store, _| {
                store
                    .worktree_roots
                    .insert(worktree_id, Arc::from(Path::new("/project")));
                store
                    .kernel_specifications_for_worktree
                    .insert(worktree_id, vec![outside.clone(), inside.clone()]);
                // Zed's toolchain resolving outside the project is what made the picker
                // recommend an unrelated environment.
                store
                    .active_python_toolchain_for_worktree
                    .insert(worktree_id, outside.path());

                assert!(store.is_recommended_kernel(worktree_id, &inside));
                assert!(!store.is_recommended_kernel(worktree_id, &outside));
            });
        });
    }

    #[gpui::test]
    fn test_falls_back_to_the_toolchain_when_nothing_is_in_the_project(
        cx: &mut gpui::TestAppContext,
    ) {
        let fs = FakeFs::new(cx.executor());
        cx.update(|cx| {
            let settings_store = settings::SettingsStore::test(cx);
            cx.set_global(settings_store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
            ReplStore::init(fs, cx);
        });

        let worktree_id = WorktreeId::from_usize(1);
        let outside = python_env("Python (venv)", "/elsewhere/venv/bin/python", true);

        cx.update(|cx| {
            ReplStore::global(cx).update(cx, |store, _| {
                store
                    .worktree_roots
                    .insert(worktree_id, Arc::from(Path::new("/project")));
                store
                    .kernel_specifications_for_worktree
                    .insert(worktree_id, vec![outside.clone()]);
                store
                    .active_python_toolchain_for_worktree
                    .insert(worktree_id, outside.path());

                assert!(store.is_recommended_kernel(worktree_id, &outside));
            });
        });
    }
}
