use super::*;

/// Stable id for a set of project folders, so a workspace keeps its id across
/// Lathe restarts.
pub(crate) fn workspace_id(paths: &PathList) -> String {
    let mut hasher = Sha256::new();
    for path in paths.ordered_paths() {
        hasher.update(path.to_string_lossy().as_bytes());
        hasher.update([0]);
    }
    encode_url_safe(&hasher.finalize()[..12])
}

pub(super) fn workspace_name(paths: &PathList) -> String {
    let names = paths
        .ordered_paths()
        .filter_map(|path| {
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .collect::<Vec<_>>();
    if names.is_empty() {
        "No project".into()
    } else {
        names.join(", ")
    }
}

pub(crate) fn open_workspace_paths(
    cx: &App,
) -> Vec<(
    PathList,
    WeakEntity<workspace::Workspace>,
    gpui::WindowHandle<MultiWorkspace>,
)> {
    cx.windows()
        .into_iter()
        .filter_map(|window| window.downcast::<MultiWorkspace>())
        .flat_map(|window| {
            window
                .read(cx)
                .map(|multi_workspace| {
                    multi_workspace
                        .workspaces()
                        .map(|workspace| {
                            let paths = workspace
                                .read(cx)
                                .project()
                                .read(cx)
                                .worktree_paths(cx)
                                .folder_path_list()
                                .clone();
                            (paths, workspace.downgrade(), window)
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        })
        .collect()
}

/// Where AI is turned off: everywhere by the user, or in the open projects
/// that opted out. Threads there stay off the phone, the way the desktop hides
/// its threads sidebar.
#[derive(Default, PartialEq)]
pub(super) struct AiOff {
    everywhere: bool,
    folders: Vec<PathList>,
}

impl AiOff {
    pub(super) fn current(cx: &App) -> Self {
        if DisableAiSettings::get_global(cx).disable_ai {
            return Self {
                everywhere: true,
                folders: Vec::new(),
            };
        }
        let folders = open_workspace_paths(cx)
            .into_iter()
            .filter(|(_, workspace, _)| {
                workspace
                    .upgrade()
                    .is_some_and(|workspace| workspace.read(cx).is_ai_disabled(cx))
            })
            .map(|(paths, _, _)| paths)
            .collect();
        Self {
            everywhere: false,
            folders,
        }
    }

    pub(super) fn hides(&self, folders: &PathList) -> bool {
        self.everywhere || self.folders.contains(folders)
    }
}

/// The open workspace with this id, if any window shows it.
pub(crate) fn open_workspace(workspace_id: &str, cx: &App) -> Option<Entity<workspace::Workspace>> {
    open_workspace_paths(cx)
        .into_iter()
        .find(|(paths, _, _)| self::workspace_id(paths) == workspace_id)
        .and_then(|(_, workspace, _)| workspace.upgrade())
}

/// The external agents a new thread from the phone can use in this
/// workspace's project. Lathe's built-in agent isn't offered there.
pub(super) fn available_agents(
    workspace: &Entity<workspace::Workspace>,
    cx: &App,
) -> Vec<(Agent, String)> {
    let mut agents = Vec::new();
    let store = workspace
        .read(cx)
        .project()
        .read(cx)
        .agent_server_store()
        .read(cx);
    for agent_id in store.external_agents() {
        let name = store
            .agent_display_name(agent_id)
            .unwrap_or_else(|| agent_id.0.clone());
        agents.push((Agent::from(agent_id.clone()), name.to_string()));
    }
    agents
}

fn workspace_agents(
    workspace: &WeakEntity<workspace::Workspace>,
    image_support: &ImageSupport,
    cx: &App,
) -> Option<(Vec<AgentSummary>, String)> {
    let workspace = workspace.upgrade()?;
    let panel = workspace.read(cx).panel::<AgentPanel>(cx)?;
    let agents = available_agents(&workspace, cx)
        .into_iter()
        .map(|(agent, name)| {
            let agent_id = agent.id().0.to_string();
            AgentSummary {
                accepts_images: image_support.get(&agent_id).copied(),
                agent_id,
                name,
            }
        })
        .collect::<Vec<AgentSummary>>();
    // No agents means the phone hides "New thread" for this workspace.
    if agents.is_empty() {
        return None;
    }
    let selected = panel.read(cx).selected_agent(cx).id().0.to_string();
    // The panel may have the built-in agent selected, which the phone can't
    // offer; the first listed agent stands in for it.
    let default = if agents.iter().any(|agent| agent.agent_id == selected) {
        selected
    } else {
        agents[0].agent_id.clone()
    };
    Some((agents, default))
}

pub(super) fn workspace_list(
    threads: &[(ThreadSummary, PathList)],
    image_support: &ImageSupport,
    cx: &App,
) -> Vec<WorkspaceSummary> {
    let open = open_workspace_paths(cx);
    let mut seen = HashSet::default();
    let mut list = Vec::new();
    let candidates = open
        .iter()
        .map(|(paths, _, _)| paths.clone())
        .chain(threads.iter().map(|(_, paths)| paths.clone()));
    for paths in candidates {
        let id = workspace_id(&paths);
        if !seen.insert(id.clone()) {
            continue;
        }
        let open_workspace = open.iter().find(|(open_paths, _, _)| *open_paths == paths);
        let agents = open_workspace
            .and_then(|(_, workspace, _)| workspace_agents(workspace, image_support, cx));
        list.push(WorkspaceSummary {
            workspace_id: id,
            name: workspace_name(&paths),
            paths: paths
                .ordered_paths()
                .map(|path| path.to_string_lossy().into_owned())
                .collect(),
            is_open: open_workspace.is_some(),
            default_agent_id: agents.as_ref().map(|(_, default)| default.clone()),
            agents: agents.map(|(agents, _)| agents),
        });
    }
    list
}

/// Opens the thread in the agent panel of a window showing its project, without
/// focusing that window.
pub(super) fn load_in_background(metadata: &ThreadMetadata, cx: &mut App) -> bool {
    let Some((_, workspace, window)) = open_workspace_paths(cx)
        .into_iter()
        .find(|(paths, _, _)| paths == metadata.folder_paths())
    else {
        return false;
    };
    let metadata = metadata.clone();
    window
        .update(cx, |_, window, cx| {
            let panel = workspace
                .upgrade()
                .and_then(|workspace| workspace.read(cx).panel::<AgentPanel>(cx));
            let Some(panel) = panel else {
                return false;
            };
            panel.update(cx, |panel, cx| {
                panel.load_agent_thread(
                    Agent::from(metadata.agent_id.clone()),
                    metadata.thread_id,
                    Some(metadata.folder_paths().clone()),
                    metadata.title.clone(),
                    false,
                    AgentThreadSource::AgentPanel,
                    window,
                    cx,
                )
            });
            true
        })
        .unwrap_or(false)
}
