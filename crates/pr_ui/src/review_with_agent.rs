//! Picks an agent for a new agent thread: reviewing a pull request, or any
//! task an extension asks for with `agent::StartThreadWithChosenAgent`.

use std::sync::Arc;

use agent_settings::AgentSettings;
use gpui::{
    App, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, SharedString, Task, WeakEntity,
};
use picker::{Picker, PickerDelegate};
use project::{AgentRegistryStore, Project};
use settings::Settings as _;
use ui::{ListItem, ListItemSpacing, prelude::*};
use workspace::{ModalView, Workspace};
use zed_actions::agent::{ReviewPullRequestWithAgent, StartThreadWithChosenAgent};

/// What the review prompt says about the pull request.
pub struct PullRequestToReview {
    pub number: u32,
    pub title: SharedString,
    pub url: String,
    pub source_branch: SharedString,
    pub target_branch: SharedString,
    /// Known once the detail has loaded; the list doesn't carry it.
    pub head_sha: Option<SharedString>,
    pub repository_name: SharedString,
    pub host_name: SharedString,
}

impl PullRequestToReview {
    /// The first message of the review thread. Kept in step with the Lathe
    /// Companion app's prompt: plain git works on every host without a host
    /// login, and the agent is told to leave the working tree and host alone.
    fn prompt(&self) -> String {
        let head = self
            .head_sha
            .as_ref()
            .map(|sha| {
                let short = sha.get(..12).unwrap_or(sha.as_ref());
                format!("; the head commit is {short}")
            })
            .unwrap_or_default();
        let number = self.number;
        let title = &self.title;
        let url = &self.url;
        let repository = &self.repository_name;
        let source = &self.source_branch;
        let target = &self.target_branch;
        let host = &self.host_name;
        [
            format!("Review pull request #{number} \"{title}\" in the {repository} repository ({url})."),
            format!("It merges {source} into {target}{head}."),
            String::new(),
            format!(
                "Fetch both branches from the remote and review the change with `git diff {target}...{source}` against the fetched remote branches. Don't check out the branch or change my working tree; if you need to build or run tests, use a separate git worktree and remove it when you're done."
            ),
            String::new(),
            format!(
                "Report bugs, risks and suggestions grouped by file, with line numbers, most important first. End with whether you'd approve it. Don't post anything to {host} unless I ask."
            ),
        ]
        .join("\n")
    }
}

/// Runs once the user picks an agent and the thread starts, not when the
/// picker is dismissed.
pub type OnThreadStarted = Box<dyn FnOnce(&mut Window, &mut App)>;

/// What the thread is for, once an agent is picked.
struct ThreadRequest {
    title: SharedString,
    prompt: String,
    placeholder: SharedString,
    /// Who asked, shown with the title above the agents. Not set for pull
    /// request reviews, which the user starts themselves.
    requested_by: Option<SharedString>,
    on_started: Option<OnThreadStarted>,
}

/// Whether a picked agent would have an agent panel to start its thread in.
/// The panel is absent when AI or the agent is turned off, by the user or by
/// the project, so entry points hide themselves rather than offer a picker
/// whose choice goes nowhere.
pub fn is_available(workspace: &Workspace, cx: &App) -> bool {
    AgentSettings::get_global(cx).enabled_for_project(workspace.project().read(cx), cx)
}

/// Opens the agent picker for reviewing `pull_request`. `on_started` runs
/// if the user picks an agent, such as to mark the pull request read.
pub fn open(
    workspace: &mut Workspace,
    pull_request: PullRequestToReview,
    on_started: Option<OnThreadStarted>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let request = ThreadRequest {
        title: format!("Review #{}", pull_request.number).into(),
        placeholder: format!("Review #{} with an agent…", pull_request.number).into(),
        prompt: pull_request.prompt(),
        requested_by: None,
        on_started,
    };
    open_picker(workspace, request, window, cx);
}

pub fn register(workspace: &mut Workspace) {
    workspace.register_action(
        |workspace, action: &StartThreadWithChosenAgent, window, cx| {
            let request = ThreadRequest {
                title: action.title.clone(),
                prompt: action.prompt.clone(),
                placeholder: "Pick an agent…".into(),
                requested_by: Some(action.requested_by.clone()),
                on_started: None,
            };
            open_picker(workspace, request, window, cx);
        },
    );
}

fn open_picker(
    workspace: &mut Workspace,
    request: ThreadRequest,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if !is_available(workspace, cx) {
        return;
    }
    let project = workspace.project().clone();
    workspace.toggle_modal(window, cx, move |window, cx| {
        ReviewWithAgentModal::new(request, &project, window, cx)
    });
}

/// The picker draws its own background at its own width, so it has to be told
/// the modal's width, or it spills past the modal.
const MODAL_WIDTH: Rems = Rems(30.);

pub struct ReviewWithAgentModal {
    picker: Entity<Picker<ReviewWithAgentDelegate>>,
}

impl ReviewWithAgentModal {
    fn new(
        request: ThreadRequest,
        project: &Entity<Project>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let agents = available_agents(project, cx);
        Self::with_agents(request, agents, window, cx)
    }

    fn with_agents(
        request: ThreadRequest,
        agents: Vec<AgentChoice>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let delegate = ReviewWithAgentDelegate {
            modal: cx.entity().downgrade(),
            filtered: (0..agents.len()).collect(),
            agents,
            selected_index: 0,
            request,
        };
        let picker =
            cx.new(|cx| Picker::uniform_list(delegate, window, cx).initial_width(MODAL_WIDTH));
        Self { picker }
    }
}

impl EventEmitter<DismissEvent> for ReviewWithAgentModal {}

impl Focusable for ReviewWithAgentModal {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.picker.focus_handle(cx)
    }
}

impl ModalView for ReviewWithAgentModal {}

impl Render for ReviewWithAgentModal {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .key_context("ReviewWithAgentModal")
            .w(MODAL_WIDTH)
            .child(self.picker.clone())
    }
}

struct AgentChoice {
    /// `None` is Lathe's built-in agent.
    id: Option<String>,
    name: SharedString,
    icon: Option<SharedString>,
}

/// Lathe's built-in agent first, then the project's external (ACP) agents by
/// name, named and iconed as the agent panel's new-thread menu does. A
/// collaborator's project only runs the built-in agent.
fn available_agents(project: &Entity<Project>, cx: &App) -> Vec<AgentChoice> {
    let mut agents = vec![AgentChoice {
        id: None,
        name: "Lathe Agent".into(),
        icon: None,
    }];
    let project = project.read(cx);
    if project.is_via_collab() {
        return agents;
    }
    let store = project.agent_server_store().read(cx);
    let registry = AgentRegistryStore::try_global(cx);
    let registry = registry.as_ref().map(|registry| registry.read(cx));
    let mut external = store
        .external_agents()
        .map(|agent_id| {
            let registered = registry.and_then(|registry| registry.agent(agent_id));
            AgentChoice {
                id: Some(agent_id.0.to_string()),
                name: store
                    .agent_display_name(agent_id)
                    .or_else(|| registered.map(|agent| agent.name().clone()))
                    .unwrap_or_else(|| agent_id.0.clone()),
                icon: store
                    .agent_icon(agent_id)
                    .or_else(|| registered.and_then(|agent| agent.icon_path().cloned())),
            }
        })
        .collect::<Vec<_>>();
    external.sort_by_key(|agent| agent.name.to_lowercase());
    agents.extend(external);
    agents
}

struct ReviewWithAgentDelegate {
    modal: WeakEntity<ReviewWithAgentModal>,
    agents: Vec<AgentChoice>,
    /// Indices into `agents` surviving the current filter.
    filtered: Vec<usize>,
    selected_index: usize,
    request: ThreadRequest,
}

impl PickerDelegate for ReviewWithAgentDelegate {
    type ListItem = ListItem;

    fn name() -> &'static str {
        "review with agent"
    }

    fn match_count(&self) -> usize {
        self.filtered.len()
    }

    fn selected_index(&self) -> usize {
        self.selected_index
    }

    fn set_selected_index(
        &mut self,
        ix: usize,
        _window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) {
        self.selected_index = ix.min(self.filtered.len().saturating_sub(1));
        cx.notify();
    }

    fn placeholder_text(&self, _window: &mut Window, _cx: &mut App) -> Arc<str> {
        self.request.placeholder.to_string().into()
    }

    // The picker hides its header when nothing matches, so the request is
    // repeated there.
    fn no_matches_text(&self, _window: &mut Window, _cx: &mut App) -> Option<SharedString> {
        Some(match &self.request.requested_by {
            Some(requested_by) => format!(
                "No agents match. {requested_by} asked for: {}",
                self.request.title
            )
            .into(),
            None => "No agents match".into(),
        })
    }

    fn render_header(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Picker<Self>>,
    ) -> Option<gpui::AnyElement> {
        let requested_by = self.request.requested_by.as_ref()?;
        Some(
            div()
                .debug_selector(|| "agent-thread-request".into())
                .px_2()
                .py_1()
                .child(
                    Label::new(format!("{requested_by}: {}", self.request.title))
                        .size(LabelSize::Small)
                        .color(Color::Muted)
                        .truncate(),
                )
                .into_any_element(),
        )
    }

    fn update_matches(
        &mut self,
        query: String,
        _window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Task<()> {
        let query = query.trim().to_lowercase();
        self.filtered = self
            .agents
            .iter()
            .enumerate()
            .filter(|(_, agent)| query.is_empty() || agent.name.to_lowercase().contains(&query))
            .map(|(ix, _)| ix)
            .collect();
        self.selected_index = self
            .selected_index
            .min(self.filtered.len().saturating_sub(1));
        cx.notify();
        Task::ready(())
    }

    fn confirm(&mut self, _secondary: bool, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        let Some(agent) = self
            .filtered
            .get(self.selected_index)
            .and_then(|&ix| self.agents.get(ix))
        else {
            return;
        };
        let action = ReviewPullRequestWithAgent {
            agent: agent.id.clone(),
            title: self.request.title.clone(),
            prompt: self.request.prompt.clone(),
        };
        // Dispatched before the modal closes, while focus is still inside the
        // workspace that registers the handler.
        window.dispatch_action(Box::new(action), cx);
        if let Some(on_started) = self.request.on_started.take() {
            on_started(window, cx);
        }
        self.modal.update(cx, |_, cx| cx.emit(DismissEvent)).ok();
    }

    fn dismissed(&mut self, _window: &mut Window, cx: &mut Context<Picker<Self>>) {
        self.modal.update(cx, |_, cx| cx.emit(DismissEvent)).ok();
    }

    fn render_match(
        &self,
        ix: usize,
        selected: bool,
        _window: &mut Window,
        _cx: &mut Context<Picker<Self>>,
    ) -> Option<Self::ListItem> {
        let agent = self.agents.get(*self.filtered.get(ix)?)?;
        let icon = match &agent.icon {
            Some(path) => Icon::from_external_svg(path.clone()),
            None if agent.id.is_none() => Icon::new(IconName::ZedAgent),
            None => Icon::new(IconName::Sparkle),
        };
        Some(
            ListItem::new(ix)
                .inset(true)
                .spacing(ListItemSpacing::Sparse)
                .toggle_state(selected)
                .start_slot(icon.color(Color::Muted).size(IconSize::Small))
                .child(Label::new(agent.name.clone())),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{TestAppContext, UpdateGlobal as _};
    use std::{cell::RefCell, rc::Rc};

    /// Holds the picker and records the threads it asks to start.
    struct TestRoot {
        modal: Entity<ReviewWithAgentModal>,
        started: Rc<RefCell<Vec<Option<String>>>>,
    }

    impl Render for TestRoot {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let started = self.started.clone();
            div()
                .size_full()
                .on_action(move |action: &ReviewPullRequestWithAgent, _, _| {
                    started.borrow_mut().push(action.agent.clone());
                })
                .child(self.modal.clone())
        }
    }

    #[gpui::test]
    async fn picker_starts_the_chosen_agent_and_keeps_the_request_in_view(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings = settings::SettingsStore::test(cx);
            cx.set_global(settings);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
        });
        let started = Rc::new(RefCell::new(Vec::new()));
        let marked_read = Rc::new(RefCell::new(0));
        let (root, cx) = cx.add_window_view({
            let started = started.clone();
            let marked_read = marked_read.clone();
            move |window, cx| {
                let request = ThreadRequest {
                    title: "Fix 3 issues in panel.rs".into(),
                    prompt: "Fix them.".into(),
                    placeholder: "Pick an agent…".into(),
                    requested_by: Some("Codacy for Lathe".into()),
                    on_started: Some(Box::new(move |_, _| *marked_read.borrow_mut() += 1)),
                };
                let agents = vec![
                    AgentChoice {
                        id: None,
                        name: "Lathe Agent".into(),
                        icon: None,
                    },
                    AgentChoice {
                        id: Some("claude-acp".into()),
                        name: "Claude Agent".into(),
                        icon: None,
                    },
                ];
                let modal =
                    cx.new(|cx| ReviewWithAgentModal::with_agents(request, agents, window, cx));
                TestRoot { modal, started }
            }
        });
        let picker = root.read_with(cx, |root, cx| root.modal.read(cx).picker.clone());
        cx.update(|window, cx| picker.focus_handle(cx).focus(window, cx));
        cx.run_until_parked();

        let (picker_width, modal_width) = cx.update(|window, cx| {
            (
                picker.read(cx).results_width(window),
                MODAL_WIDTH.to_pixels(window.rem_size()),
            )
        });
        assert_eq!(
            picker_width, modal_width,
            "the picker fills the modal exactly"
        );

        // The built-in agent is first.
        cx.dispatch_action(menu::Confirm);
        cx.run_until_parked();
        assert_eq!(started.borrow().clone(), vec![None]);
        assert_eq!(*marked_read.borrow(), 1, "picking an agent runs on_started");

        // Filtering for an external agent keeps who asked, and for what, in
        // view.
        cx.update(|window, cx| {
            picker.update(cx, |picker, cx| picker.set_query("claude", window, cx))
        });
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("agent-thread-request").is_some(),
            "the request stays visible while filtering"
        );
        // With no agent left, the picker drops its header, and the empty
        // state says who asked instead.
        cx.update(|window, cx| {
            picker.update(cx, |picker, cx| {
                picker.set_query("no such agent", window, cx)
            })
        });
        cx.run_until_parked();
        let empty = cx.update(|window, cx| {
            picker.update(cx, |picker, cx| picker.delegate.no_matches_text(window, cx))
        });
        assert_eq!(
            empty.as_deref(),
            Some("No agents match. Codacy for Lathe asked for: Fix 3 issues in panel.rs")
        );
        cx.update(|window, cx| {
            picker.update(cx, |picker, cx| picker.set_query("claude", window, cx))
        });
        cx.run_until_parked();
        cx.dispatch_action(menu::Confirm);
        cx.run_until_parked();
        assert_eq!(
            started.borrow().clone(),
            vec![None, Some("claude-acp".to_string())]
        );
        assert_eq!(*marked_read.borrow(), 1, "on_started runs once");

        // Dismissing starts nothing.
        cx.dispatch_action(menu::Cancel);
        cx.run_until_parked();
        assert_eq!(started.borrow().len(), 2);
    }

    #[test]
    fn prompt_names_the_change_and_shortens_the_head() {
        let pull_request = PullRequestToReview {
            number: 42,
            title: "Fix the thing".into(),
            url: "https://github.com/owner/lathe/pull/42".into(),
            source_branch: "feature".into(),
            target_branch: "main".into(),
            head_sha: Some("0123456789abcdef0123".into()),
            repository_name: "lathe".into(),
            host_name: "GitHub".into(),
        };
        let prompt = pull_request.prompt();
        assert!(prompt.starts_with(
            "Review pull request #42 \"Fix the thing\" in the lathe repository (https://github.com/owner/lathe/pull/42).\nIt merges feature into main; the head commit is 0123456789ab.\n"
        ));
        assert!(prompt.contains("`git diff main...feature`"));
        assert!(prompt.ends_with("Don't post anything to GitHub unless I ask."));
    }

    #[gpui::test]
    async fn picker_stays_closed_while_ai_is_turned_off(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings = settings::SettingsStore::test(cx);
            cx.set_global(settings);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
        });
        let fs = project::FakeFs::new(cx.executor());
        fs.insert_tree(util::path!("/root"), serde_json::json!({}))
            .await;
        let project = Project::test(fs, [util::path!("/root").as_ref()], cx).await;
        let (multi_workspace, cx) = cx
            .add_window_view(|window, cx| workspace::MultiWorkspace::test_new(project, window, cx));
        let workspace =
            multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
        let pull_request = || PullRequestToReview {
            number: 42,
            title: "Fix the thing".into(),
            url: "https://github.com/owner/lathe/pull/42".into(),
            source_branch: "feature".into(),
            target_branch: "main".into(),
            head_sha: None,
            repository_name: "lathe".into(),
            host_name: "GitHub".into(),
        };

        workspace.update_in(cx, |workspace, window, cx| {
            assert!(is_available(workspace, cx));
            open(workspace, pull_request(), None, window, cx);
            assert!(workspace.active_modal::<ReviewWithAgentModal>(cx).is_some());
            workspace.hide_modal(window, cx);
        });
        cx.run_until_parked();

        cx.update(|_, cx| {
            settings::SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |settings| {
                    settings.project.disable_ai = Some(settings::SaturatingBool(true));
                });
            });
        });
        workspace.update_in(cx, |workspace, window, cx| {
            assert!(!is_available(workspace, cx));
            open(workspace, pull_request(), None, window, cx);
            assert!(workspace.active_modal::<ReviewWithAgentModal>(cx).is_none());
        });
    }
}
