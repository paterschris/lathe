use workspace::Workspace;

pub mod connect_modal;
pub mod create_pull_request_modal;
pub mod git_integrations_menu;
pub mod pull_request_loader;
pub mod pull_request_panel;
pub mod pull_request_panel_settings;
pub mod pull_request_picker;
pub mod pull_request_view;
pub mod review_with_agent;
pub mod reviewer_picker;

pub use pull_request_panel::PullRequestPanel;
pub use pull_request_view::PullRequestView;

pub fn init(cx: &mut gpui::App) {
    cx.observe_new(|workspace: &mut Workspace, _, cx| {
        register(workspace);
        connect_modal::load_workspace_accounts(workspace, cx);
        git::git_host_credentials::register_project_workspace(
            workspace.project().entity_id(),
            cx.entity_id(),
            cx,
        );
    })
    .detach();
}

pub fn register(workspace: &mut Workspace) {
    pull_request_panel::register(workspace);
    pull_request_picker::register(workspace);
    connect_modal::register(workspace);
    create_pull_request_modal::register(workspace);
    review_with_agent::register(workspace);
    pull_request_view::register(workspace);
}
