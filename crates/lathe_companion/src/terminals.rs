//! Terminals for paired phones: the terminals in open workspaces (above all
//! CLI agents in the agent panel's terminal threads), their screens, and
//! typing into them.

use crate::{
    CompanionSettings,
    bridge::{open_workspace_paths, workspace_id},
    crypto::{encode_url_safe, fill_random},
    protocol::{
        DesktopMessage, ErrorBody, ErrorCode, TerminalColors, TerminalCursor, TerminalKey,
        TerminalKind, TerminalStyle, TerminalSummary,
    },
};
use agent_ui::AgentPanel;
use collections::HashMap;
use gpui::{
    App, AppContext as _, Context, Entity, EntityId, EventEmitter, Global, Hsla, Keystroke, Rgba,
    SharedString, Subscription, Task, WeakEntity,
};
use settings::Settings as _;
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::time::Duration;
use terminal::{
    Cell, Color, CursorShape, NamedColor, Terminal, is_app_chosen_exact_color,
    is_default_background_color, terminal_settings::TerminalSettings,
};
use terminal_view::{TerminalView, terminal_element::convert_color};
use ui::{ActiveTheme as _, utils::ensure_minimum_contrast};
use util::ResultExt as _;
use workspace::item::Item as _;

mod styling;

pub(crate) use styling::{Styler, screen, scrollback};

/// Screens of a busy terminal go out at most this often.
const SCREEN_INTERVAL: Duration = Duration::from_millis(200);
/// List changes are batched, since opening a workspace adds many at once.
const LIST_INTERVAL: Duration = Duration::from_millis(500);
/// The most scrollback a screen carries, so it stays well inside a frame.
const MAX_SCROLLBACK_LINES: usize = 500;
const MAX_SCROLLBACK_BYTES: usize = 64 * 1024;
/// The most text one `terminal_input` may type.
pub const MAX_INPUT_BYTES: usize = 4096;

pub(crate) fn init(cx: &mut App) {
    let terminals = cx.new(|_| Terminals::default());
    cx.set_global(GlobalTerminals(terminals.clone()));
    cx.observe_new(
        move |_: &mut TerminalView, _, cx: &mut Context<TerminalView>| {
            let view = cx.entity();
            let terminals = terminals.clone();
            // The view is still being built; reading it waits for that to finish.
            App::defer(cx, move |cx| {
                terminals.update(cx, |terminals, cx| terminals.track(view, cx));
            });
        },
    )
    .detach();
}

struct GlobalTerminals(Entity<Terminals>);

impl Global for GlobalTerminals {}

#[derive(Clone, Debug, PartialEq)]
pub enum TerminalsEvent {
    /// Something in the list changed; resend it.
    ListChanged,
    /// A screen for the phones following this terminal.
    Screen {
        terminal_id: String,
        message: DesktopMessage,
    },
    /// The terminal started waiting for input.
    AwaitingInput { terminal_id: String },
}

#[derive(Default)]
pub struct Terminals {
    tracked: HashMap<EntityId, Tracked>,
    /// Terminals at least one phone follows, by id.
    watched: HashMap<String, Watch>,
    list_flush: Option<Task<()>>,
}

struct Tracked {
    /// Random and unguessable, for the life of the view.
    id: String,
    view: WeakEntity<TerminalView>,
    awaiting_input: bool,
    title: String,
    _subscriptions: [Subscription; 3],
}

#[derive(Default)]
struct Watch {
    seq: u64,
    flush: Option<Task<()>>,
    /// Hash of the scrollback last sent. `None` sends it with the next screen.
    scrollback: Option<u64>,
}

impl EventEmitter<TerminalsEvent> for Terminals {}

impl Terminals {
    pub fn global(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<GlobalTerminals>()
            .map(|global| global.0.clone())
    }

    fn track(&mut self, view: Entity<TerminalView>, cx: &mut Context<Self>) {
        let entity_id = view.entity_id();
        if self.tracked.contains_key(&entity_id) {
            return;
        }
        let terminal = view.read(cx).terminal().clone();
        let mut id = [0u8; 12];
        fill_random(&mut id);
        let subscriptions = [
            // The view notifies when its waiting state or title may have moved.
            cx.observe(&view, move |this, view, cx| this.view_changed(&view, cx)),
            cx.subscribe(&terminal, move |this, _, event, cx| {
                if matches!(
                    event,
                    terminal::Event::Wakeup | terminal::Event::TitleChanged
                ) {
                    this.output(entity_id, cx);
                }
            }),
            cx.observe_release(&view, move |this, _, cx| {
                if let Some(tracked) = this.tracked.remove(&entity_id) {
                    this.watched.remove(&tracked.id);
                    this.schedule_list(cx);
                }
            }),
        ];
        let awaiting_input = view.read(cx).is_awaiting_input(cx);
        let title = shown_title(&view, cx);
        self.tracked.insert(
            entity_id,
            Tracked {
                id: encode_url_safe(&id),
                view: view.downgrade(),
                awaiting_input,
                title,
                _subscriptions: subscriptions,
            },
        );
        self.schedule_list(cx);
    }

    fn view_changed(&mut self, view: &Entity<TerminalView>, cx: &mut Context<Self>) {
        let Some(tracked) = self.tracked.get_mut(&view.entity_id()) else {
            return;
        };
        let awaiting_input = view.read(cx).is_awaiting_input(cx);
        let title = shown_title(view, cx);
        if awaiting_input == tracked.awaiting_input && title == tracked.title {
            return;
        }
        let started_waiting = awaiting_input && !tracked.awaiting_input;
        tracked.awaiting_input = awaiting_input;
        tracked.title = title;
        let terminal_id = tracked.id.clone();
        if started_waiting {
            cx.emit(TerminalsEvent::AwaitingInput { terminal_id });
        }
        self.schedule_list(cx);
    }

    fn output(&mut self, entity_id: EntityId, cx: &mut Context<Self>) {
        let Some(id) = self
            .tracked
            .get(&entity_id)
            .map(|tracked| tracked.id.clone())
        else {
            return;
        };
        let Some(watch) = self.watched.get_mut(&id) else {
            return;
        };
        if watch.flush.is_some() {
            return;
        }
        watch.flush = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SCREEN_INTERVAL).await;
            this.update(cx, |this, cx| {
                if let Some(watch) = this.watched.get_mut(&id) {
                    watch.flush = None;
                }
                this.send_screen(&id, cx);
            })
            .log_err();
        }));
    }

    fn schedule_list(&mut self, cx: &mut Context<Self>) {
        if self.list_flush.is_some() {
            return;
        }
        self.list_flush = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(LIST_INTERVAL).await;
            this.update(cx, |this, cx| {
                this.list_flush = None;
                cx.emit(TerminalsEvent::ListChanged);
            })
            .log_err();
        }));
    }

    /// Starts screens for a terminal, beginning with the current one. A phone
    /// that opens a terminal has seen it, so its "needs input" marker goes, in
    /// Lathe and (through the view's notify) in the phone's list, as it does
    /// when the terminal gets focus in Lathe.
    pub fn watch(&mut self, terminal_id: &str, cx: &mut Context<Self>) -> Result<(), ErrorBody> {
        let view = self.view(terminal_id, cx).ok_or_else(not_found)?;
        view.update(cx, |view, cx| view.note_remote_view(cx));
        // The new follower's first screen carries the scrollback.
        self.watched
            .entry(terminal_id.to_string())
            .or_default()
            .scrollback = None;
        self.send_screen(terminal_id, cx);
        Ok(())
    }

    pub fn unwatch(&mut self, terminal_id: &str) {
        self.watched.remove(terminal_id);
    }

    fn send_screen(&mut self, terminal_id: &str, cx: &mut Context<Self>) {
        let Some(view) = self.view(terminal_id, cx) else {
            return;
        };
        let Some(watch) = self.watched.get_mut(terminal_id) else {
            return;
        };
        watch.seq += 1;
        let theme = cx.theme().clone();
        let minimum_contrast = TerminalSettings::get_global(cx).minimum_contrast;
        let terminal = view.read(cx).terminal().read(cx);
        let color = |color: &Color| convert_color(color, &theme);
        let mut styler = Styler::new(&color, minimum_contrast);
        let mut message = screen(terminal_id, watch.seq, terminal, Some(&mut styler));
        let (history, history_spans) = scrollback(terminal, &mut styler);
        // Hashed with the styles the spans point to, since indexes differ per message.
        let mut hasher = DefaultHasher::new();
        history.hash(&mut hasher);
        for spans in &history_spans {
            for span in spans.chunks(3) {
                (span[0], span[1], &styler.styles[span[2] as usize]).hash(&mut hasher);
            }
        }
        let hash = hasher.finish();
        let send_history = watch.scrollback != Some(hash);
        watch.scrollback = Some(hash);
        if let DesktopMessage::TerminalScreen {
            scrollback,
            scrollback_styles,
            styles,
            colors,
            ..
        } = &mut message
        {
            if send_history {
                if history_spans.iter().any(|spans| !spans.is_empty()) {
                    *scrollback_styles = Some(history_spans);
                }
                *scrollback = Some(history);
            }
            *colors = Some(styler.colors());
            *styles = std::mem::take(&mut styler.styles);
        }
        cx.emit(TerminalsEvent::Screen {
            terminal_id: terminal_id.to_string(),
            message,
        });
    }

    fn view(&self, terminal_id: &str, _cx: &App) -> Option<Entity<TerminalView>> {
        self.tracked
            .values()
            .find(|tracked| tracked.id == terminal_id)
            .and_then(|tracked| tracked.view.upgrade())
    }

    /// Renames a terminal as renaming it in Lathe does: an agent panel
    /// terminal thread through the panel, any other through its tab.
    pub fn rename(
        &mut self,
        terminal_id: &str,
        title: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), ErrorBody> {
        let view = self.view(terminal_id, cx).ok_or_else(not_found)?;
        let title = SharedString::from(title.to_string());
        let panels = open_workspace_paths(cx)
            .into_iter()
            .filter_map(|(_, workspace, _)| workspace.upgrade()?.read(cx).panel::<AgentPanel>(cx))
            .collect::<Vec<_>>();
        for panel in panels {
            if panel.update(cx, |panel, cx| {
                panel.rename_terminal_thread(&view, title.clone(), cx)
            }) {
                return Ok(());
            }
        }
        view.update(cx, |view, cx| {
            view.set_custom_title(Some(title.to_string()), cx)
        });
        Ok(())
    }

    /// Types text or presses a key in a terminal, if Lathe allows it.
    pub fn input(
        &mut self,
        terminal_id: &str,
        text: Option<String>,
        key: Option<TerminalKey>,
        cx: &mut Context<Self>,
    ) -> Result<(), ErrorBody> {
        if !CompanionSettings::get_global(cx).terminal_input {
            return Err(ErrorBody::new(
                ErrorCode::TerminalInputDisabled,
                "Typing into terminals from the phone is turned off in Lathe's companion settings.",
            ));
        }
        let view = self.view(terminal_id, cx).ok_or_else(not_found)?;
        let terminal = view.read(cx).terminal().clone();
        let result = match (text, key) {
            (Some(text), None) if !text.is_empty() && text.len() <= MAX_INPUT_BYTES => {
                terminal.update(cx, |terminal, _| terminal.input(text.into_bytes()));
                Ok(())
            }
            (None, Some(key)) => {
                let keystroke = Keystroke::parse(key.keystroke()).map_err(|_| bad_input())?;
                let handled =
                    terminal.update(cx, |terminal, _| terminal.try_keystroke(&keystroke, false));
                if handled { Ok(()) } else { Err(bad_input()) }
            }
            _ => Err(bad_input()),
        };
        // Answered from the phone: the "needs input" marker goes, in Lathe and
        // (through the view's notify) in the phone's list.
        if result.is_ok() {
            view.update(cx, |view, cx| view.note_remote_input(cx));
        }
        result
    }

    /// The tracked terminals that live in open workspaces, with the workspace
    /// each is in and where.
    pub fn list(&self, cx: &App) -> Vec<TerminalSummary> {
        let mut placed: HashMap<EntityId, (String, TerminalKind, Option<String>)> =
            HashMap::default();
        for (paths, workspace, _) in open_workspace_paths(cx) {
            let Some(workspace) = workspace.upgrade() else {
                continue;
            };
            let workspace_id = workspace_id(&paths);
            let workspace = workspace.read(cx);
            if let Some(panel) = workspace.panel::<AgentPanel>(cx) {
                for (view, title) in panel.read(cx).terminal_threads(cx) {
                    placed.insert(
                        view.entity_id(),
                        (
                            workspace_id.clone(),
                            TerminalKind::Agent,
                            Some(title.to_string()),
                        ),
                    );
                }
            }
            let docked = workspace
                .all_docks()
                .into_iter()
                .flat_map(|dock| dock.read(cx).panel_panes(cx));
            let center = workspace.panes().iter().cloned();
            for (pane, kind) in docked
                .map(|pane| (pane, TerminalKind::Panel))
                .chain(center.map(|pane| (pane, TerminalKind::Editor)))
            {
                for item in pane.read(cx).items() {
                    if let Some(view) = item.downcast::<TerminalView>() {
                        placed.entry(view.entity_id()).or_insert((
                            workspace_id.clone(),
                            kind,
                            None,
                        ));
                    }
                }
            }
        }
        let mut list = self
            .tracked
            .iter()
            .filter_map(|(entity_id, tracked)| {
                let (workspace_id, kind, title) = placed.get(entity_id)?.clone();
                let view = tracked.view.upgrade()?;
                Some(TerminalSummary {
                    terminal_id: tracked.id.clone(),
                    workspace_id,
                    title: title
                        .filter(|title| !title.is_empty())
                        .unwrap_or_else(|| tracked.title.clone()),
                    kind,
                    awaiting_input: tracked.awaiting_input,
                    exited: view.read(cx).terminal().read(cx).pid().is_none(),
                })
            })
            .collect::<Vec<_>>();
        list.sort_by(|left, right| {
            (
                left.workspace_id.as_str(),
                left.kind as u8,
                left.title.as_str(),
            )
                .cmp(&(
                    right.workspace_id.as_str(),
                    right.kind as u8,
                    right.title.as_str(),
                ))
        });
        list
    }
}

/// The name Lathe shows on a terminal's tab: the one it was given, or else
/// the terminal's own title.
fn shown_title(view: &Entity<TerminalView>, cx: &App) -> String {
    let view = view.read(cx);
    view.custom_title()
        .map(str::to_string)
        .unwrap_or_else(|| view.terminal().read(cx).title(true))
}

fn not_found() -> ErrorBody {
    ErrorBody::new(ErrorCode::TerminalNotFound, "That terminal closed.")
}

fn bad_input() -> ErrorBody {
    ErrorBody::new(
        ErrorCode::BadMessage,
        format!("Send either some text (at most {MAX_INPUT_BYTES} bytes) or one key."),
    )
}

#[cfg(test)]
mod tests;
