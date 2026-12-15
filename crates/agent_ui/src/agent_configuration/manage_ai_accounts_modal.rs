use std::collections::{HashMap, HashSet};

use ai_accounts::{
    AccountSupport, AiAccountsIndex, CatalogEntry, ConversationSummary, builtin_descriptor,
    claude_profiles_dir, list_conversations, load_index,
};
use gpui::{
    AnyElement, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, ScrollHandle, Task,
    WeakEntity, prelude::*, px,
};
use notifications::status_toast::StatusToast;
use project::{AgentId, Project};
use ui::{ListSeparator, Tooltip, WithScrollbar, prelude::*};
use workspace::{ModalView, Workspace};

use crate::ai_account_chip::account_catalog;
use crate::{AddAiAccount, ManageAiAccounts, NewExternalAgentThread};

mod account_actions;
mod account_rows;

pub struct ManageAiAccountsModal {
    focus_handle: FocusHandle,
    index: AiAccountsIndex,
    expanded_accounts: HashSet<String>,
    /// Conversation listings per expanded account. Listing walks and parses the
    /// agent's transcript files, so it runs in the background on expand rather
    /// than during render. `None` while loading.
    conversations: HashMap<String, Option<Vec<ConversationSummary>>>,
    _conversation_tasks: Vec<Task<()>>,
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    scroll_handle: ScrollHandle,
}

impl ManageAiAccountsModal {
    pub fn register(
        workspace: &mut Workspace,
        _window: Option<&mut Window>,
        _cx: &mut Context<Workspace>,
    ) {
        workspace.register_action(|workspace, _: &ManageAiAccounts, window, cx| {
            let workspace_handle = cx.weak_entity();
            let project = workspace.project().clone();
            workspace.toggle_modal(window, cx, |_window, cx| {
                Self::new(workspace_handle, project, cx)
            });
        });
    }

    pub fn new(
        workspace: WeakEntity<Workspace>,
        project: Entity<Project>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            index: load_index(),
            expanded_accounts: HashSet::new(),
            conversations: HashMap::new(),
            _conversation_tasks: Vec::new(),
            workspace,
            project,
            scroll_handle: ScrollHandle::new(),
        }
    }

    fn toast(&self, message: impl Into<SharedString>, cx: &mut Context<Self>) {
        let message = message.into();
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        workspace.update(cx, |workspace, cx| {
            workspace.toggle_status_toast(StatusToast::new(message, cx, |this, _cx| this), cx);
        });
    }

    fn toggle_expand(&mut self, account_id: String, cx: &mut Context<Self>) {
        if !self.expanded_accounts.remove(&account_id) {
            self.load_conversations(&account_id, cx);
            self.expanded_accounts.insert(account_id);
        }
        cx.notify();
    }

    fn load_conversations(&mut self, account_id: &str, cx: &mut Context<Self>) {
        let Some(account) = self.index.find(account_id).cloned() else {
            return;
        };
        self.conversations.insert(account.id.clone(), None);
        let task = cx.spawn(async move |this, cx| {
            let account_id = account.id.clone();
            let conversations = cx
                .background_spawn(async move { list_conversations(&account) })
                .await;
            this.update(cx, |this, cx| {
                this.conversations.insert(account_id, Some(conversations));
                cx.notify();
            })
            .ok();
        });
        self._conversation_tasks.push(task);
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.index = load_index();
        self.conversations.clear();
        self._conversation_tasks.clear();
        let expanded: Vec<String> = self.expanded_accounts.iter().cloned().collect();
        for account_id in expanded {
            self.load_conversations(&account_id, cx);
        }
        cx.notify();
    }

    fn cancel(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }
}

impl Focusable for ManageAiAccountsModal {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<DismissEvent> for ManageAiAccountsModal {}
impl ModalView for ManageAiAccountsModal {}

const NO_PROFILE_EXPLANATION: &str = "These agents don't declare a profile directory, so Lathe \
     can't keep separate accounts for them. If one has, describe it under \"ai_account_profiles\" \
     in your settings.";

/// Splits the catalog into agents that get a full section (they can hold
/// separate accounts, or still have accounts from before) and the rest, which
/// are listed together under one explanation.
fn partition_catalog<'a>(
    catalog: &'a [CatalogEntry],
    index: &AiAccountsIndex,
) -> (Vec<&'a CatalogEntry>, Vec<&'a CatalogEntry>) {
    catalog.iter().partition(|entry| {
        entry.descriptor().is_some() || index.for_agent(&entry.agent_id).next().is_some()
    })
}

/// The note under an agent's header, if it needs one: why accounts can't be
/// added, or that the agent is gone but its accounts were kept.
fn section_explanation(entry: &CatalogEntry, no_accounts: bool) -> Option<SharedString> {
    let name = &entry.display_name;
    let text = match &entry.support {
        AccountSupport::IsolatedProfile(_) if !entry.installed && !no_accounts => {
            if builtin_descriptor(&entry.agent_id).is_some() {
                return None;
            }
            format!(
                "{name} is not installed. Its accounts are kept so their bindings and data aren't lost."
            )
        }
        AccountSupport::IsolatedProfile(_) if no_accounts => {
            format!("No accounts yet. Add one to use {name} in this workspace.")
        }
        AccountSupport::IsolatedProfile(_) => return None,
        AccountSupport::AgentManaged { auth_methods } => format!(
            "{name} signs in through its own authentication ({}). It doesn't declare a profile directory, so Lathe can't keep separate accounts for it.",
            auth_methods.join(", ")
        ),
        AccountSupport::Unsupported => format!(
            "{name} doesn't declare a profile directory, so Lathe can't keep separate accounts for it. If it has one, describe it under \"ai_account_profiles\" in your settings."
        ),
    };
    Some(text.into())
}

impl Render for ManageAiAccountsModal {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let header = h_flex()
            .px_3()
            .py_2()
            .child(Label::new(SharedString::from("Manage AI Accounts")).size(LabelSize::Large));

        let any_accounts_anywhere = !self.index.accounts.is_empty();
        let claude_profiles_present = claude_profiles_dir()
            .map(|path| path.exists())
            .unwrap_or(false);

        // Materialize sections imperatively to avoid an FnMut closure trying
        // to escape `cx`-tied references through `.map(|entry| ...)`.
        let catalog = account_catalog(&self.project, &self.index, cx);
        let (with_accounts, without_profiles) = partition_catalog(&catalog, &self.index);
        let mut sections: Vec<AnyElement> = Vec::with_capacity(with_accounts.len() + 1);
        for entry in with_accounts {
            sections.push(self.render_section(entry, window, cx).into_any_element());
        }
        if !without_profiles.is_empty() {
            sections.push(
                self.render_agents_without_profiles(&without_profiles, cx)
                    .into_any_element(),
            );
        }

        let body = if any_accounts_anywhere {
            div().children(sections).into_any_element()
        } else {
            div()
                .child(self.render_empty_hero(claude_profiles_present, cx))
                .children(sections)
                .into_any_element()
        };

        // Cap the modal body at most of the viewport so a long history list
        // (e.g. an imported account with hundreds of conversations) doesn't
        // push the footer tip off the bottom of the screen. 160px subtracts
        // the header + footer + chrome budget; 240px is the floor for very
        // small windows so the body always shows at least a few rows.
        let viewport_height_px = window.viewport_size().height;
        let max_body_height = viewport_height_px.max(px(400.)) - px(160.);

        div()
            .elevation_3(cx)
            .w(rems(34.))
            .key_context("ManageAiAccountsModal")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &menu::Cancel, window, cx| {
                this.cancel(window, cx);
            }))
            .capture_any_mouse_down(cx.listener(|this, _, window, cx| {
                this.focus_handle(cx).focus(window, cx);
            }))
            .on_mouse_down_out(cx.listener(|_this, _, _, cx| cx.emit(DismissEvent)))
            .child(header)
            .child(ListSeparator)
            .child(
                v_flex()
                    .id("manage-ai-accounts-body")
                    .max_h(max_body_height)
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll_handle)
                    .vertical_scrollbar_for(&self.scroll_handle, window, cx)
                    .child(body),
            )
            .child(ListSeparator)
            .child(
                div().px_3().py_2().child(
                    Label::new(SharedString::from(
                        "Tip: each workspace can bind a different account per agent via .zed/settings.json (\"ai_accounts\").",
                    ))
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
                ),
            )
    }
}

impl ManageAiAccountsModal {
    fn render_agents_without_profiles(
        &self,
        entries: &[&CatalogEntry],
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let rows = entries.iter().map(|entry| {
            let agent_id = entry.agent_id.clone();
            let auth_methods = match &entry.support {
                AccountSupport::AgentManaged { auth_methods } => Some(auth_methods.join(", ")),
                AccountSupport::IsolatedProfile(_) | AccountSupport::Unsupported => None,
            };
            h_flex()
                .px_2()
                .py_0p5()
                .gap_2()
                .child(div().w_2().h_2().rounded_full().bg(Color::Muted.color(cx)))
                .child(Label::new(entry.display_name.clone()))
                .child(div().flex_1())
                .when_some(auth_methods, |this, auth_methods| {
                    this.child(
                        Button::new(
                            SharedString::from(format!("open-thread-{agent_id}")),
                            "Open thread",
                        )
                        .label_size(LabelSize::XSmall)
                        .tooltip(Tooltip::text(format!(
                            "Sign in through the agent's own authentication ({auth_methods})"
                        )))
                        .on_click(cx.listener(move |_, _, window, cx| {
                            cx.emit(DismissEvent);
                            window.dispatch_action(
                                Box::new(NewExternalAgentThread {
                                    agent: AgentId::new(agent_id.to_string()),
                                }),
                                cx,
                            );
                        })),
                    )
                })
        });

        v_flex()
            .pb_2()
            .child(ListSeparator)
            .child(
                div().px_2().pt_1().child(
                    Label::new("Agents without separate accounts")
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                ),
            )
            .child(
                div().px_2().pb_1().child(
                    Label::new(NO_PROFILE_EXPLANATION)
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                ),
            )
            .children(rows)
    }

    fn render_empty_hero(
        &self,
        claude_profiles_present: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        v_flex()
            .px_4()
            .py_6()
            .gap_3()
            .items_center()
            .child(
                Label::new(SharedString::from("No AI accounts yet"))
                    .size(LabelSize::Large),
            )
            .child(
                Label::new(SharedString::from(
                    "Add an account to use an agent with its own subscription-authenticated identity. Each workspace can bind to a different account per agent.",
                ))
                .size(LabelSize::Small)
                .color(Color::Muted),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("empty-add-account", "Add your first account")
                            .style(ButtonStyle::Filled)
                            .on_click(cx.listener(|_, _, window, cx| {
                                cx.emit(DismissEvent);
                                window.dispatch_action(
                                    Box::new(AddAiAccount { agent_id: None }),
                                    cx,
                                );
                            })),
                    )
                    .when(claude_profiles_present, |this| {
                        this.child(
                            Button::new(
                                "empty-import-claude-profiles",
                                "Import from claude-account-switcher",
                            )
                            .label_size(LabelSize::Default)
                            .on_click(cx.listener(|this, _, _window, cx| {
                                this.import_claude_profiles(cx);
                            })),
                        )
                    }),
            )
    }
}

#[cfg(test)]
mod tests;
