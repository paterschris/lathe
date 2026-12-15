use ai_accounts::{
    AccountState, AgentDescriptor, AiAccount, api_key_keychain_url, load_index,
    prepare_profile_for_api_key, save_index,
};
use anyhow::Context as _;
use gpui::{DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, WeakEntity, prelude::*};
use notifications::status_toast::StatusToast;
use ui::{Banner, KeyBinding, Modal, ModalFooter, ModalHeader, Section, TintColor, prelude::*};
use ui_input::InputField;
use workspace::{ModalView, Workspace};

use crate::agent_panel::AgentPanel;

/// Gives an existing account a provider API key, or replaces the one it has,
/// for agents that accept one in place of their own sign-in (Gemini).
pub struct SetAiAccountKeyModal {
    api_key_input: Entity<InputField>,
    account: AiAccount,
    descriptor: AgentDescriptor,
    last_error: Option<SharedString>,
    is_saving: bool,
    workspace: WeakEntity<Workspace>,
}

impl SetAiAccountKeyModal {
    pub fn new(
        account: AiAccount,
        descriptor: AgentDescriptor,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let api_key_input = cx.new(|cx| {
            InputField::new(window, cx, "Paste your API key")
                .label("API key")
                .masked(true)
                .tab_index(1)
                .tab_stop(true)
        });
        Self {
            api_key_input,
            account,
            descriptor,
            last_error: None,
            is_saving: false,
            workspace,
        }
    }

    fn cancel(&mut self, _: &menu::Cancel, _window: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn confirm(&mut self, _: &menu::Confirm, _window: &mut Window, cx: &mut Context<Self>) {
        if self.is_saving {
            return;
        }
        let key = self.api_key_input.read(cx).text(cx).trim().to_string();
        if key.is_empty() {
            self.last_error = Some("Paste a key to save.".into());
            cx.notify();
            return;
        }
        self.is_saving = true;
        self.last_error = None;
        cx.notify();

        let credentials_provider = zed_credentials_provider::global(cx);
        let keychain_url = api_key_keychain_url(&self.account.agent_id, &self.account.id);
        let account = self.account.clone();
        let descriptor = self.descriptor.clone();
        let workspace = self.workspace.clone();
        cx.spawn(async move |this, cx| {
            let saved = async {
                // Username must be non-empty: the macOS keychain read requires a
                // `kSecAttrAccount` attribute. See `connect_api_key_account`.
                credentials_provider
                    .write_credentials(&keychain_url, "Bearer", key.as_bytes(), &*cx)
                    .await
                    .context("saving the key to the keychain")?;
                cx.background_spawn({
                    let account = account.clone();
                    async move {
                        prepare_profile_for_api_key(&descriptor, &account.config_dir)?;
                        let mut index = load_index();
                        index.set_state(&account.id, AccountState::Authenticated)?;
                        save_index(&index)
                    }
                })
                .await
            }
            .await;

            this.update(cx, |this, cx| {
                if let Err(error) = saved {
                    log::error!("ai_accounts: setting the API key failed: {error:#}");
                    this.is_saving = false;
                    this.last_error = Some(format!("Couldn't save the key: {error:#}").into());
                    cx.notify();
                    return;
                }
                let Some(workspace) = workspace.upgrade() else {
                    cx.emit(DismissEvent);
                    return;
                };
                if let Some(panel) = workspace.read(cx).panel::<AgentPanel>(cx) {
                    panel.update(cx, |panel, cx| {
                        panel.restart_if_account_in_use(&account.agent_id, &account.id, cx);
                    });
                }
                let message = format!(
                    "Saved an API key for \"{}\". New {} threads use it.",
                    account.display_name, this.descriptor.display_name
                );
                workspace.update(cx, |workspace, cx| {
                    workspace
                        .toggle_status_toast(StatusToast::new(message, cx, |this, _cx| this), cx);
                });
                cx.emit(DismissEvent);
            })
            .ok();
        })
        .detach();
    }
}

impl Focusable for SetAiAccountKeyModal {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.api_key_input.read(cx).focus_handle(cx)
    }
}

impl EventEmitter<DismissEvent> for SetAiAccountKeyModal {}
impl ModalView for SetAiAccountKeyModal {}

impl Render for SetAiAccountKeyModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focus_handle = self.focus_handle(cx);
        let key_url = self
            .descriptor
            .profile
            .api_key
            .as_ref()
            .map(|api_key| api_key.key_url.clone());

        v_flex()
            .id("set-ai-account-key-modal")
            .key_context("SetAiAccountKeyModal")
            .w(rems(30.))
            .elevation_3(cx)
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::confirm))
            .capture_any_mouse_down(cx.listener(|this, _, window, cx| {
                this.focus_handle(cx).focus(window, cx);
            }))
            .child(
                Modal::new("set-ai-account-key", None)
                    .header(
                        ModalHeader::new()
                            .headline(format!("API key for \"{}\"", self.account.display_name))
                            .description(format!(
                                "{} uses this key instead of its own sign-in. It's stored in your \
                                 system keychain and replaces any key the account had.",
                                self.descriptor.display_name
                            )),
                    )
                    .when_some(self.last_error.clone(), |this, error| {
                        this.section(
                            Section::new().child(
                                Banner::new()
                                    .severity(Severity::Warning)
                                    .child(div().text_xs().child(error)),
                            ),
                        )
                    })
                    .child(
                        v_flex()
                            .px_3()
                            .pb_2()
                            .gap_1()
                            .child(self.api_key_input.clone())
                            .when_some(key_url, |this, key_url| {
                                this.child(
                                    h_flex().child(
                                        Button::new("set-key-get-api-key", "Get an API key")
                                            .label_size(LabelSize::Small)
                                            .on_click(move |_, _, cx| cx.open_url(&key_url)),
                                    ),
                                )
                            }),
                    )
                    .footer(
                        ModalFooter::new().end_slot(
                            h_flex()
                                .gap_1()
                                .child(
                                    Button::new("set-key-cancel", "Cancel")
                                        .key_binding(
                                            KeyBinding::for_action_in(
                                                &menu::Cancel,
                                                &focus_handle,
                                                cx,
                                            )
                                            .map(|kb| kb.size(rems_from_px(12.0_f32))),
                                        )
                                        .on_click(cx.listener(|this, _event, window, cx| {
                                            this.cancel(&menu::Cancel, window, cx)
                                        })),
                                )
                                .child(
                                    Button::new("set-key-save", "Save Key")
                                        .style(ButtonStyle::Tinted(TintColor::Accent))
                                        .disabled(self.is_saving)
                                        .key_binding(
                                            KeyBinding::for_action_in(
                                                &menu::Confirm,
                                                &focus_handle,
                                                cx,
                                            )
                                            .map(|kb| kb.size(rems_from_px(12.0_f32))),
                                        )
                                        .on_click(cx.listener(|this, _event, window, cx| {
                                            this.confirm(&menu::Confirm, window, cx)
                                        })),
                                ),
                        ),
                    ),
            )
    }
}
