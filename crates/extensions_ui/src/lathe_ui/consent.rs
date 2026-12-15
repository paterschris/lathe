use super::*;

/// Asks the user to allow an extension's Lathe capabilities. Resolves to
/// whether they agreed. `confirm_label` names the action that follows, such as
/// "Install and Allow".
pub fn ask_for_lathe_consent(
    extension_name: &str,
    capabilities: &[LatheCapability],
    confirm_label: &str,
    window: &mut Window,
    cx: &mut App,
) -> Task<bool> {
    let mut detail = String::from("It will be able to:\n");
    for capability in capabilities {
        detail.push_str("• ");
        detail.push_str(capability_description(*capability));
        detail.push('\n');
    }
    detail.push_str("\nYou can revoke this later from its card on the Extensions page.");
    let answer = window.prompt(
        gpui::PromptLevel::Info,
        &format!("Allow {extension_name} to use Lathe features?"),
        Some(&detail),
        &[confirm_label, "Cancel"],
        cx,
    );
    cx.background_spawn(async move { matches!(answer.await, Ok(0)) })
}

pub(super) fn capability_description(capability: LatheCapability) -> &'static str {
    match capability {
        LatheCapability::BufferRead => {
            "read the text of the file you run its commands in, or that its events are about"
        }
        LatheCapability::BufferWrite => "edit that file and move the cursor",
        LatheCapability::EventsOpen => "run when you open a file",
        LatheCapability::EventsSave => "run when you save a file",
        LatheCapability::EventsChange => "run as you type",
        LatheCapability::UiStatus => "show text in the status bar and show notifications",
        LatheCapability::UiPrompt => "ask you for input while its commands run",
        LatheCapability::TasksSpawn => "run commands in a terminal on your machine",
        LatheCapability::UiViews => "show its own views inside Lathe",
        LatheCapability::UiDecorations => "highlight and annotate text in the editor",
        LatheCapability::DiagnosticsRead => {
            "read the errors and warnings language servers report in your projects"
        }
        LatheCapability::AgentThreads => {
            "start agent threads with prompts it writes, after you pick which agent to use"
        }
        LatheCapability::WorkspaceRead => {
            "read, search and watch the files in your open folders, except private files"
        }
        LatheCapability::WorkspaceWrite => {
            "edit the files in your open folders when you run its commands or use its views"
        }
        LatheCapability::WorkspaceManage => {
            "create, copy, move and delete files and folders in your open folders, for good or \
             to the trash, when you run its commands or use its views"
        }
    }
}

/// Asks for consent for an installed extension's ungranted capabilities and
/// grants them if the user agrees.
pub fn request_missing_lathe_capabilities(
    extension_id: Arc<str>,
    window: &mut Window,
    cx: &mut App,
) {
    let store = ExtensionStore::global(cx);
    let (name, missing) = {
        let store = store.read(cx);
        let name = store
            .extension_manifest_for_id(&extension_id)
            .map(|manifest| manifest.name.clone())
            .unwrap_or_else(|| extension_id.to_string());
        (
            name,
            store.lathe_capabilities_needing_consent(&extension_id),
        )
    };
    if missing.is_empty() {
        return;
    }
    let consent = ask_for_lathe_consent(&name, &missing, "Allow", window, cx);
    cx.spawn(async move |cx| {
        if consent.await {
            store
                .update(cx, |store, cx| {
                    store.grant_lathe_capabilities(extension_id, missing, cx)
                })
                .await
                .log_err();
        }
    })
    .detach();
}
