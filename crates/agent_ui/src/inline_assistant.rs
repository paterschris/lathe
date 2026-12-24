mod assist;
mod creation;
mod decorations;
mod editor_events;
mod lifecycle;

use decorations::build_assist_editor_renderer;
use language_models::provider::anthropic::telemetry::{
    AnthropicCompletionType, AnthropicEventData, AnthropicEventType, report_anthropic_event,
};
use std::mem;
use std::ops::Range;
use std::sync::Arc;
use uuid::Uuid;

use crate::context::load_context;
use crate::mention_set::MentionSet;
use crate::{
    AgentPanel,
    buffer_codegen::{BufferCodegen, CodegenEvent},
    inline_prompt_editor::{
        CodegenStatus, InlineAssistId, PromptEditor, PromptEditorEvent, PromptEditorOptions,
    },
    terminal_inline_assistant::TerminalInlineAssistant,
};
use agent::ThreadStore;
use agent_settings::AgentSettings;
use anyhow::{Context as _, Result};
use collections::{HashMap, HashSet, VecDeque, hash_map};
use editor::EditorSnapshot;
use editor::MultiBufferOffset;
use editor::RowExt;
use editor::SelectionEffects;
use editor::scroll::ScrollOffset;
use editor::{
    Anchor, AnchorRangeExt, Editor, EditorEvent, HighlightKey, MultiBuffer, MultiBufferSnapshot,
    ToOffset as _, ToPoint,
    actions::SelectAll,
    display_map::{
        BlockContext, BlockPlacement, BlockProperties, BlockStyle, CustomBlockId, EditorMargins,
        RenderBlock, ToDisplayPoint,
    },
};
use fs::Fs;
use futures::{FutureExt, channel::mpsc};
use gpui::{
    App, Context, Entity, Focusable, Global, HighlightStyle, Subscription, Task, TaskExt,
    UpdateGlobal, WeakEntity, Window, point,
};
use language::{Buffer, Point, Selection, TransactionId};
use language_model::{ConfigurationError, LanguageModelRegistry};
use multi_buffer::MultiBufferRow;
use parking_lot::Mutex;
use project::{DisableAiSettings, Project};
use prompt_store::PromptBuilder;
use settings::{Settings, SettingsStore};

use terminal_view::{TerminalView, terminal_panel::TerminalPanel};
use ui::prelude::*;
use util::{RangeExt, ResultExt, maybe};
use workspace::{Toast, Workspace, dock::Panel, notifications::NotificationId};
use zed_actions::agent::OpenSettings;

pub fn init(fs: Arc<dyn Fs>, prompt_builder: Arc<PromptBuilder>, cx: &mut App) {
    cx.set_global(InlineAssistant::new(fs, prompt_builder));

    cx.observe_global::<SettingsStore>(|cx| {
        if DisableAiSettings::get_global(cx).disable_ai {
            // Hide any active inline assist UI when AI is disabled
            InlineAssistant::update_global(cx, |assistant, cx| {
                assistant.cancel_all_active_completions(cx);
            });
        }
    })
    .detach();

    cx.observe_new(|_workspace: &mut Workspace, window, cx| {
        let Some(window) = window else {
            return;
        };
        let workspace = cx.entity();
        InlineAssistant::update_global(cx, |inline_assistant, cx| {
            inline_assistant.register_workspace(&workspace, window, cx)
        });
    })
    .detach();
}

const PROMPT_HISTORY_MAX_LEN: usize = 20;

enum InlineAssistTarget {
    Editor(Entity<Editor>),
    Terminal(Entity<TerminalView>),
}

pub struct InlineAssistant {
    next_assist_id: InlineAssistId,
    next_assist_group_id: InlineAssistGroupId,
    assists: HashMap<InlineAssistId, InlineAssist>,
    assists_by_editor: HashMap<WeakEntity<Editor>, EditorInlineAssists>,
    assist_groups: HashMap<InlineAssistGroupId, InlineAssistGroup>,
    prompt_history: VecDeque<String>,
    prompt_builder: Arc<PromptBuilder>,
    fs: Arc<dyn Fs>,
    _inline_assistant_completions: Option<mpsc::UnboundedSender<anyhow::Result<InlineAssistId>>>,
}

impl Global for InlineAssistant {}

impl InlineAssistant {
    pub fn new(fs: Arc<dyn Fs>, prompt_builder: Arc<PromptBuilder>) -> Self {
        Self {
            next_assist_id: InlineAssistId::default(),
            next_assist_group_id: InlineAssistGroupId::default(),
            assists: HashMap::default(),
            assists_by_editor: HashMap::default(),
            assist_groups: HashMap::default(),
            prompt_history: VecDeque::default(),
            prompt_builder,
            fs,
            _inline_assistant_completions: None,
        }
    }

    pub fn register_workspace(
        &mut self,
        workspace: &Entity<Workspace>,
        window: &mut Window,
        cx: &mut App,
    ) {
        window
            .subscribe(workspace, cx, |workspace, event, window, cx| {
                Self::update_global(cx, |this, cx| {
                    this.handle_workspace_event(workspace, event, window, cx)
                });
            })
            .detach();

        let workspace_weak = workspace.downgrade();
        cx.observe_global::<SettingsStore>(move |cx| {
            let Some(workspace) = workspace_weak.upgrade() else {
                return;
            };
            let Some(terminal_panel) = workspace.read(cx).panel::<TerminalPanel>(cx) else {
                return;
            };
            // Lathe: a project that turned AI off also loses the terminal's inline assist.
            let enabled = AgentSettings::get_global(cx)
                .enabled_for_project(workspace.read(cx).project().read(cx), cx);
            terminal_panel.update(cx, |terminal_panel, cx| {
                terminal_panel.set_assistant_enabled(enabled, cx)
            });
        })
        .detach();

        cx.observe(workspace, |workspace, cx| {
            let Some(terminal_panel) = workspace.read(cx).panel::<TerminalPanel>(cx) else {
                return;
            };
            // Lathe: a project that turned AI off also loses the terminal's inline assist.
            let enabled = AgentSettings::get_global(cx)
                .enabled_for_project(workspace.read(cx).project().read(cx), cx);
            if terminal_panel.read(cx).assistant_enabled() != enabled {
                terminal_panel.update(cx, |terminal_panel, cx| {
                    terminal_panel.set_assistant_enabled(enabled, cx)
                });
            }
        })
        .detach();
    }

    /// Hides all active inline assists when AI is disabled
    pub fn cancel_all_active_completions(&mut self, cx: &mut App) {
        // Cancel all active completions in editors
        for (editor_handle, _) in self.assists_by_editor.iter() {
            if let Some(editor) = editor_handle.upgrade() {
                let windows = cx.windows();
                if !windows.is_empty() {
                    let window = windows[0];
                    let _ = window.update(cx, |_, window, cx| {
                        editor.update(cx, |editor, cx| {
                            if editor.has_active_edit_prediction() {
                                editor.cancel(&Default::default(), window, cx);
                            }
                        });
                    });
                }
            }
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn set_completion_receiver(
        &mut self,
        sender: mpsc::UnboundedSender<anyhow::Result<InlineAssistId>>,
    ) {
        self._inline_assistant_completions = Some(sender);
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn get_codegen(
        &mut self,
        assist_id: InlineAssistId,
        cx: &mut App,
    ) -> Option<Entity<crate::buffer_codegen::CodegenAlternative>> {
        self.assists.get(&assist_id).map(|inline_assist| {
            inline_assist
                .codegen
                .update(cx, |codegen, _cx| codegen.active_alternative().clone())
        })
    }
}

struct EditorInlineAssists {
    assist_ids: Vec<InlineAssistId>,
    scroll_lock: Option<InlineAssistScrollLock>,
    highlight_updates: watch::Sender<()>,
    _update_highlights: Task<Result<()>>,
    _subscriptions: Vec<gpui::Subscription>,
}

struct InlineAssistScrollLock {
    assist_id: InlineAssistId,
    distance_from_top: ScrollOffset,
}

struct InlineAssistGroup {
    assist_ids: Vec<InlineAssistId>,
    linked: bool,
    active_assist_id: Option<InlineAssistId>,
}

#[derive(Copy, Clone, Default, Debug, PartialEq, Eq, Hash)]
struct InlineAssistGroupId(usize);

pub struct InlineAssist {
    group_id: InlineAssistGroupId,
    range: Range<Anchor>,
    editor: WeakEntity<Editor>,
    decorations: Option<InlineAssistDecorations>,
    codegen: Entity<BufferCodegen>,
    _subscriptions: Vec<Subscription>,
    workspace: WeakEntity<Workspace>,
}

struct BatchAssist<'a> {
    editor: &'a Entity<Editor>,
    workspace: WeakEntity<Workspace>,
    project: WeakEntity<Project>,
    thread_store: Entity<ThreadStore>,
    initial_prompt: Option<String>,
    codegen_ranges: &'a [Range<Anchor>],
    newest_selection: Option<Selection<Point>>,
    initial_transaction_id: Option<TransactionId>,
}

/// An assist whose prompt editor and blocks are already in the editor, in the
/// order `insert_assist_blocks` returns them: prompt, tool description, end.
struct PlacedAssist {
    assist_id: InlineAssistId,
    range: Range<Anchor>,
    prompt_editor: Entity<PromptEditor<BufferCodegen>>,
    block_ids: [CustomBlockId; 3],
}

struct InlineAssistDecorations {
    prompt_block_id: CustomBlockId,
    prompt_editor: Entity<PromptEditor<BufferCodegen>>,
    removed_line_block_ids: HashSet<CustomBlockId>,
    removed_lines: Option<(gpui::EntityId, Vec<(Anchor, std::ops::RangeInclusive<u32>)>)>,
    model_explanation: Option<CustomBlockId>,
    end_block_id: CustomBlockId,
}

#[cfg(all(test, feature = "unit-eval"))]
pub mod evals;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::init_test;
    use fs::FakeFs;
    use gpui::TestAppContext;
    use serde_json::json;
    use std::path::PathBuf;
    use util::path;
    use workspace::{MultiWorkspace, OpenOptions, SERIALIZATION_THROTTLE_TIME, SaveIntent};

    #[gpui::test]
    async fn test_accepted_assist_releases_buffer(cx: &mut TestAppContext) {
        init_test(cx);
        cx.update(|cx| {
            LanguageModelRegistry::test(cx);
        });
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(path!("/root"), json!({ "a.rs": "fn main() {}\n" }))
            .await;
        let project = Project::test(fs.clone(), [path!("/root").as_ref()], cx).await;
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        let workspace =
            multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
        cx.update(|_, cx| {
            let prompt_builder = Arc::new(PromptBuilder::new(None).unwrap());
            cx.set_global(InlineAssistant::new(fs.clone(), prompt_builder));
        });

        let editor = workspace
            .update_in(cx, |workspace, window, cx| {
                workspace.open_abs_path(
                    PathBuf::from(path!("/root/a.rs")),
                    OpenOptions::default(),
                    window,
                    cx,
                )
            })
            .await
            .unwrap()
            .downcast::<Editor>()
            .unwrap();
        let buffer = editor.read_with(cx, |editor, cx| {
            editor.buffer().read(cx).as_singleton().unwrap().downgrade()
        });
        let thread_store = cx.update(|_, cx| cx.new(|cx| ThreadStore::new(cx)));
        let assist_id = cx.update(|window, cx| {
            InlineAssistant::update_global(cx, |assistant, cx| {
                let assist_id = assistant
                    .assist(
                        &editor,
                        workspace.downgrade(),
                        project.downgrade(),
                        thread_store,
                        Some("delete".into()),
                        window,
                        cx,
                    )
                    .unwrap();
                assistant.start_assist(assist_id, window, cx);
                assist_id
            })
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            InlineAssistant::update_global(cx, |assistant, cx| {
                let decorations = assistant.assists[&assist_id].decorations.as_ref().unwrap();
                let block_ids = decorations.removed_line_block_ids.clone();
                assert_eq!(block_ids.len(), 1);
                assistant.update_editor_blocks(&editor, assist_id, window, cx);
                let decorations = assistant.assists[&assist_id].decorations.as_ref().unwrap();
                assert_eq!(decorations.removed_line_block_ids, block_ids);
                assistant.finish_assist(assist_id, false, window, cx);
            })
        });
        drop(editor);
        workspace
            .update_in(cx, |workspace, window, cx| {
                workspace.active_pane().update(cx, |pane, cx| {
                    pane.close_items(window, cx, SaveIntent::Skip, &|_| true)
                })
            })
            .await
            .unwrap();
        cx.executor().advance_clock(SERIALIZATION_THROTTLE_TIME);
        cx.run_until_parked();
        cx.update(|_, _| {});

        assert!(buffer.upgrade().is_none());
    }
}
