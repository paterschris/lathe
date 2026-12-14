//! Terminal lists and terminal output for paired phones.

use super::*;

impl Bridge {
    pub(super) fn send_terminals(&self, device_id: &str, cx: &mut Context<Self>) {
        let Some(terminals) = &self.terminals else {
            return;
        };
        let list = terminals.read(cx).list(cx);
        let input_enabled = CompanionSettings::get_global(cx).terminal_input;
        self.send(
            device_id,
            &DesktopMessage::Terminals {
                list,
                input_enabled,
            },
            cx,
        );
    }

    pub(super) fn handle_terminals_event(
        &mut self,
        event: &TerminalsEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            TerminalsEvent::ListChanged => {
                for device_id in self.online_devices(cx) {
                    self.send_terminals(&device_id, cx);
                }
            }
            TerminalsEvent::Screen {
                terminal_id,
                message,
            } => {
                let subscribers = self
                    .terminal_subscribers
                    .get(terminal_id)
                    .map(|devices| devices.iter().cloned().collect::<Vec<_>>())
                    .unwrap_or_default();
                for device_id in subscribers {
                    self.send(&device_id, message, cx);
                }
            }
            TerminalsEvent::AwaitingInput { terminal_id } => {
                // Someone following the terminal on a phone already sees it,
                // and someone working in Lathe sees it there.
                if self.terminal_subscribers.contains_key(terminal_id) || activity::is_active(cx) {
                    return;
                }
                // Its title for the notification, and its workspace, so phones
                // that muted it are left out.
                let terminal = self.terminals.as_ref().and_then(|terminals| {
                    terminals
                        .read(cx)
                        .list(cx)
                        .into_iter()
                        .find(|terminal| &terminal.terminal_id == terminal_id)
                });
                self.companion.read(cx).push_terminal(
                    terminal_id,
                    terminal.as_ref().map(|terminal| terminal.title.as_str()),
                    terminal
                        .as_ref()
                        .map(|terminal| terminal.workspace_id.as_str()),
                );
            }
        }
    }

    pub(super) fn follow_terminal(
        &mut self,
        device_id: &str,
        terminal_id: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), ErrorBody> {
        let terminals = self
            .terminals
            .clone()
            .ok_or_else(|| ErrorBody::new(ErrorCode::TerminalNotFound, "That terminal closed."))?;
        self.terminal_subscribers
            .entry(terminal_id.to_string())
            .or_default()
            .insert(device_id.to_string());
        let result = terminals.update(cx, |terminals, cx| terminals.watch(terminal_id, cx));
        if result.is_err() {
            self.unfollow_terminal(device_id, terminal_id, cx);
        }
        result
    }

    pub(super) fn unfollow_terminal(
        &mut self,
        device_id: &str,
        terminal_id: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(devices) = self.terminal_subscribers.get_mut(terminal_id) else {
            return;
        };
        devices.remove(device_id);
        if devices.is_empty() {
            self.terminal_subscribers.remove(terminal_id);
            if let Some(terminals) = &self.terminals {
                terminals.update(cx, |terminals, _| terminals.unwatch(terminal_id));
            }
        }
    }
}
