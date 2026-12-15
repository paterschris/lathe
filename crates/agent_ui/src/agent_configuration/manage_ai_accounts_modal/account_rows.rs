use ai_accounts::{
    AccountState, AccountSupport, AiAccount, CLAUDE_CODE_AGENT_ID, CatalogEntry,
    ConversationSummary, builtin_descriptor, claude_profiles_dir, has_conversation_history,
    resume_command,
};
use gpui::{AnyElement, DismissEvent, WeakEntity, prelude::*};
use notifications::status_toast::StatusToast;
use project::AgentId;
use ui::{ListItem, ListItemSpacing, Tooltip, prelude::*};
use workspace::Workspace;

use crate::ai_account_chip::brand_accent_color;
use crate::{AddAiAccount, NewExternalAgentThread};

use super::{ManageAiAccountsModal, section_explanation};

fn render_conversations(
    account: &AiAccount,
    conversations: Option<&[ConversationSummary]>,
    workspace: WeakEntity<Workspace>,
    _cx: &mut Context<ManageAiAccountsModal>,
) -> impl IntoElement {
    let Some(conversations) = conversations else {
        return v_flex()
            .pl_8()
            .pr_3()
            .pb_2()
            .child(
                Label::new("Loading conversations…")
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            )
            .into_any_element();
    };
    let supported_agent = has_conversation_history(&account.agent_id);

    if conversations.is_empty() {
        let message = if supported_agent {
            "No conversations yet for this account."
        } else {
            "Conversation history for this agent is not yet supported."
        };
        return v_flex()
            .pl_8()
            .pr_3()
            .pb_2()
            .child(
                Label::new(SharedString::from(message))
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            )
            .into_any_element();
    }

    let agent_id_for_rows = account.agent_id.clone();
    v_flex()
        .pl_8()
        .pr_3()
        .pb_2()
        .gap_0p5()
        .children(conversations.iter().take(20).map(|conv| {
            let title = SharedString::from(conv.title.clone());
            let project_hint = conv.project_hint.clone().map(SharedString::from);
            let row_id = SharedString::from(format!("conv-{}-{}", agent_id_for_rows, conv.id));
            // Compute the resume command up-front so the click handler is a
            // pure clipboard write — no agent_id dispatch happens at click time.
            let resume_cmd = resume_command(&agent_id_for_rows, &conv.id);

            ListItem::new(row_id)
                .inset(true)
                .spacing(ListItemSpacing::Sparse)
                .when_some(resume_cmd.clone(), |this, _cmd| {
                    this.tooltip(Tooltip::text("Click to copy resume command"))
                })
                .when_some(resume_cmd, |this, cmd| {
                    let workspace = workspace.clone();
                    this.on_click(move |_, _, cx| {
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(cmd.clone()));
                        if let Some(workspace) = workspace.upgrade() {
                            let toast_message = SharedString::from(format!("Copied: {cmd}"));
                            workspace.update(cx, |workspace, cx| {
                                workspace.toggle_status_toast(
                                    StatusToast::new(toast_message, cx, |this, _cx| this),
                                    cx,
                                );
                            });
                        }
                    })
                })
                .child(
                    v_flex()
                        .gap_0p5()
                        .child(Label::new(title).size(LabelSize::Small))
                        .when_some(project_hint, |this, hint| {
                            this.child(Label::new(hint).size(LabelSize::XSmall).color(Color::Muted))
                        }),
                )
        }))
        .into_any_element()
}

pub(super) fn state_label(state: AccountState) -> (&'static str, Color) {
    match state {
        AccountState::Created => ("Not signed in", Color::Muted),
        AccountState::Pending => ("Signing in…", Color::Warning),
        AccountState::Authenticated => ("Connected", Color::Success),
        AccountState::Failed => ("Sign-in failed", Color::Error),
        AccountState::Expired => ("Session expired", Color::Warning),
    }
}

impl ManageAiAccountsModal {
    pub(super) fn render_section(
        &mut self,
        entry: &CatalogEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let agent_id = entry.agent_id.clone();
        let descriptor = entry.descriptor();
        let can_manage = descriptor.is_some();
        let accepts_api_key =
            descriptor.is_some_and(|descriptor| descriptor.profile.api_key.is_some());
        let can_add = can_manage && (entry.installed || builtin_descriptor(&agent_id).is_some());
        let mut accounts: Vec<AiAccount> =
            self.index.for_agent(&agent_id).cloned().collect::<Vec<_>>();
        // Most-used first (last_used_at desc), ties broken by created_at desc,
        // then case-insensitive display_name asc. None values for both
        // timestamps sort to the bottom: newly created/never-used accounts
        // appear after used ones until they're touched.
        accounts.sort_by(|a, b| {
            b.last_used_at
                .cmp(&a.last_used_at)
                .then_with(|| b.created_at.cmp(&a.created_at))
                .then_with(|| {
                    a.display_name
                        .to_lowercase()
                        .cmp(&b.display_name.to_lowercase())
                })
        });
        let default_id = self
            .index
            .default_for_agent(&agent_id)
            .map(|account| account.id.clone());
        let accent = brand_accent_color(
            descriptor.and_then(|descriptor| descriptor.brand_accent.as_ref()),
            window,
        );

        let add_button_id = SharedString::from(format!("add-account-{agent_id}"));
        let is_claude_code = agent_id.as_ref() == CLAUDE_CODE_AGENT_ID;
        let claude_profiles_present = is_claude_code
            && claude_profiles_dir()
                .map(|path| path.exists())
                .unwrap_or(false);
        let header = h_flex()
            .px_2()
            .pt_2()
            .pb_1()
            .gap_2()
            .child(div().w_2().h_2().rounded_full().map(|this| match accent {
                Some(color) => this.bg(color),
                None => this.bg(Color::Muted.color(cx)),
            }))
            .child(Label::new(entry.display_name.clone()).size(LabelSize::Default))
            .when(
                !entry.installed && builtin_descriptor(&agent_id).is_none(),
                |this| {
                    this.child(
                        Label::new("Not installed")
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    )
                },
            )
            .child(div().flex_1())
            .when(claude_profiles_present, |this| {
                this.child(
                    Button::new(
                        SharedString::from("import-claude-profiles"),
                        "Import from claude-account-switcher",
                    )
                    .label_size(LabelSize::XSmall)
                    .tooltip(Tooltip::text(
                        "Register profiles from ~/.claude-profiles/ as Lathe AI Accounts",
                    ))
                    .on_click(cx.listener(|this, _, _window, cx| {
                        this.import_claude_profiles(cx);
                    })),
                )
            })
            .when(can_add, |this| {
                let agent_id = agent_id.clone();
                this.child(
                    Button::new(add_button_id, "Add account")
                        .label_size(LabelSize::XSmall)
                        .on_click(cx.listener(move |_, _, window, cx| {
                            // Close this modal first, then dispatch. toggle_modal
                            // for AddAiAccountModal would otherwise stack on top.
                            cx.emit(DismissEvent);
                            window.dispatch_action(
                                Box::new(AddAiAccount {
                                    agent_id: Some(agent_id.to_string()),
                                }),
                                cx,
                            );
                        })),
                )
            })
            .when(
                entry.installed && matches!(entry.support, AccountSupport::AgentManaged { .. }),
                |this| {
                    let agent_id = agent_id.clone();
                    this.child(
                        Button::new(
                            SharedString::from(format!("open-thread-{agent_id}")),
                            "Open thread",
                        )
                        .label_size(LabelSize::XSmall)
                        .tooltip(Tooltip::text(
                            "Sign in through the agent's own authentication",
                        ))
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
                },
            );

        let explanation = section_explanation(entry, accounts.is_empty());
        let mut body: Vec<AnyElement> = Vec::with_capacity(accounts.len() * 2 + 1);
        if let Some(explanation) = explanation {
            body.push(
                div()
                    .px_2()
                    .pb_2()
                    .child(
                        Label::new(explanation)
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .into_any_element(),
            );
        }
        for account in accounts {
            let is_default = default_id.as_deref() == Some(account.id.as_str());
            let is_expanded = self.expanded_accounts.contains(&account.id);
            body.push(
                self.render_account_row(
                    agent_id.clone(),
                    &account,
                    is_default,
                    is_expanded,
                    can_manage,
                    accepts_api_key,
                    cx,
                )
                .into_any_element(),
            );
            if is_expanded {
                body.push(
                    render_conversations(
                        &account,
                        self.conversations
                            .get(&account.id)
                            .and_then(|conversations| conversations.as_deref()),
                        self.workspace.clone(),
                        cx,
                    )
                    .into_any_element(),
                );
            }
        }

        v_flex().child(header).children(body)
    }

    /// `can_manage` is false for accounts whose agent no longer has a
    /// profile contract. Those can still be inspected and removed, but not
    /// verified or made the default.
    pub(super) fn render_account_row(
        &mut self,
        agent_id: SharedString,
        account: &AiAccount,
        is_default: bool,
        is_expanded: bool,
        can_manage: bool,
        accepts_api_key: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let account_id_for_key = account.id.clone();
        let only_one_account = self.index.for_agent(&agent_id).count() <= 1;
        let (status_text, status_color) = state_label(account.state);
        let row_id = SharedString::from(format!("ai-account-{}", account.id));
        let display_name = SharedString::from(account.display_name.clone());
        let account_id_for_default = account.id.clone();
        let agent_id_for_default = agent_id.to_string();
        let account_id_for_delete = account.id.clone();
        let account_id_for_toggle = account.id.clone();
        let account_id_for_verify = account.id.clone();
        let account_id_for_copy = account.id.clone();
        let is_verifying = matches!(account.state, AccountState::Pending);
        let chevron_icon = if is_expanded {
            IconName::ChevronDown
        } else {
            IconName::ChevronRight
        };

        ListItem::new(row_id)
            .inset(true)
            .spacing(ListItemSpacing::Sparse)
            .start_slot(
                Icon::new(chevron_icon)
                    .size(IconSize::XSmall)
                    .color(Color::Muted),
            )
            .on_click(cx.listener(move |this, _, _window, cx| {
                this.toggle_expand(account_id_for_toggle.clone(), cx);
            }))
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .child(Label::new(display_name))
                    .when(is_default, |this| {
                        this.child(
                            Label::new("default")
                                .size(LabelSize::XSmall)
                                .color(Color::Muted),
                        )
                    })
                    .child(
                        Label::new(SharedString::from(status_text))
                            .size(LabelSize::XSmall)
                            .color(status_color),
                    ),
            )
            .end_slot(
                h_flex()
                    .gap_1()
                    .child(
                        IconButton::new(
                            SharedString::from(format!("copy-id-{}", account.id)),
                            IconName::Copy,
                        )
                        .icon_size(IconSize::Small)
                        .icon_color(Color::Muted)
                        .tooltip(Tooltip::text("Copy account ID"))
                        .on_click(cx.listener(
                            move |this, _, _window, cx| {
                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                    account_id_for_copy.clone(),
                                ));
                                this.toast(format!("Copied account ID: {account_id_for_copy}"), cx);
                            },
                        )),
                    )
                    .when(accepts_api_key, |this| {
                        this.child(
                            IconButton::new(
                                SharedString::from(format!("set-key-{}", account.id)),
                                IconName::Lock,
                            )
                            .icon_size(IconSize::Small)
                            .icon_color(Color::Muted)
                            .tooltip(Tooltip::text("Set API key"))
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    this.set_api_key(account_id_for_key.clone(), window, cx);
                                },
                            )),
                        )
                    })
                    .when(can_manage, |this| {
                        this.child(
                            IconButton::new(
                                SharedString::from(format!("verify-{}", account.id)),
                                IconName::Check,
                            )
                            .icon_size(IconSize::Small)
                            .icon_color(Color::Muted)
                            .disabled(is_verifying)
                            .tooltip(Tooltip::text(if is_verifying {
                                "Verifying…"
                            } else {
                                "Test connection"
                            }))
                            .on_click(cx.listener(
                                move |this, _, _window, cx| {
                                    this.verify(account_id_for_verify.clone(), cx);
                                },
                            )),
                        )
                    })
                    .when(can_manage && !is_default && !only_one_account, |this| {
                        this.child(
                            Button::new(
                                SharedString::from(format!("set-default-{}", account.id)),
                                "Set default",
                            )
                            .label_size(LabelSize::XSmall)
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    this.set_default(
                                        agent_id_for_default.clone(),
                                        account_id_for_default.clone(),
                                        window,
                                        cx,
                                    );
                                },
                            )),
                        )
                    })
                    .child(
                        IconButton::new(
                            SharedString::from(format!("delete-{}", account.id)),
                            IconName::Trash,
                        )
                        .icon_size(IconSize::Small)
                        .icon_color(Color::Error)
                        .tooltip(Tooltip::text("Delete account"))
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.delete(account_id_for_delete.clone(), window, cx);
                            },
                        )),
                    ),
            )
    }
}
