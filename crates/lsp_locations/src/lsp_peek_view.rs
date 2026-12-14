//! An inline peek view for LSP location results.
//!
//! Instead of navigating away to a multibuffer tab, the results are shown in a
//! block below the cursor's line: a preview of the selected location on the
//! left and the grouped list of locations on the right.

use std::any::Any;
use std::sync::Arc;

use collections::HashSet;
use editor::display_map::{
    BlockContext, BlockPlacement, BlockProperties, BlockStyle, CustomBlockId, HighlightKey,
};
use editor::scroll::Autoscroll;
use editor::{Editor, EditorSettings, RowHighlightOptions};
use gpui::{
    AnyElement, App, AppContext as _, Bounds, ClickEvent, Context, DragMoveEvent, Element, Entity,
    FocusHandle, Focusable, Global, GlobalElementId, InspectorElementId, LayoutId, ListAlignment,
    ListState, MouseButton, MouseUpEvent, Pixels, Subscription, WeakEntity, Window, canvas, div,
    list, prelude::*, px,
};
use language::Capability;
use multi_buffer::MultiBuffer;
use project::{Location, Project};
use settings::Settings as _;
use text::Point;
use ui::{Divider, ListItem, ListItemSpacing, Tooltip, prelude::*};
use util::ResultExt as _;

use crate::{
    Entry, LocationMatch, LspPickerKind, SingleResult, group_entries, render_file_header,
    render_location_row, resolve_matches,
};

mod rendering;

use rendering::PaintAboveMinimap;

/// Rows of editor space the peek block occupies.
const PEEK_ROWS: u32 = 16;

/// Lines of surrounding context loaded into the preview around the selected
/// location. Generous enough that scrolling the preview a little still shows
/// real code rather than the end of the excerpt.
const PREVIEW_CONTEXT_ROWS: u32 = 64;

/// Share of the peek given to the list, leaving the rest to the code preview.
/// The peek spans everything from the gutter to the right edge of the tab, so
/// this is a share of the whole available area.
///
/// Slightly over half: a peek is for scanning the occurrences, and one line of
/// the preview is readable in far less room than the list needs to show a path
/// and a line of code per hit. Dragging the divider overrides this, and the
/// dragged width is what later peeks open at.
const DEFAULT_LIST_WIDTH_FRACTION: f32 = 0.55;

/// Bounds on the divider, so neither pane can be dragged away to nothing.
const MIN_LIST_WIDTH_FRACTION: f32 = 0.15;
const MAX_LIST_WIDTH_FRACTION: f32 = 0.75;

const DIVIDER_WIDTH: Pixels = px(4.);

/// Where the dragged divider position is persisted, so the peek reopens at the
/// width it was last left at.
const LIST_WIDTH_KEY: &str = "lsp_peek_list_width_fraction";

/// The divider position, shared by every peek in the session. Loaded from the
/// key-value store the first time it is needed and written back on each drag, so
/// the width also survives a restart.
struct ListWidthFraction(f32);

impl Global for ListWidthFraction {}

fn list_width_fraction(cx: &mut App) -> f32 {
    if let Some(fraction) = cx.try_global::<ListWidthFraction>() {
        return fraction.0;
    }
    let fraction = db::kvp::GlobalKeyValueStore::global()
        .read_kvp(LIST_WIDTH_KEY)
        .log_err()
        .flatten()
        .and_then(|value| value.parse::<f32>().ok())
        .filter(|fraction| fraction.is_finite())
        .map_or(DEFAULT_LIST_WIDTH_FRACTION, |fraction| {
            fraction.clamp(MIN_LIST_WIDTH_FRACTION, MAX_LIST_WIDTH_FRACTION)
        });
    cx.set_global(ListWidthFraction(fraction));
    fraction
}

fn set_list_width_fraction(fraction: f32, cx: &mut App) {
    cx.set_global(ListWidthFraction(fraction));
}

fn persist_list_width_fraction(fraction: f32, cx: &mut App) {
    cx.background_spawn(async move {
        db::kvp::GlobalKeyValueStore::global()
            .write_kvp(LIST_WIDTH_KEY.into(), fraction.to_string())
            .await
            .log_err();
    })
    .detach();
}

/// Row highlight marking the selected location's line in the preview.
struct PeekMatchLineHighlight;

/// Per-editor handle on the open peek, so re-invoking the action replaces the
/// previous peek and closing removes the block from the editor that owns it.
struct PeekAddon {
    open: Option<OpenPeek>,
}

struct OpenPeek {
    view: Entity<PeekView>,
    block_id: CustomBlockId,
}

impl editor::Addon for PeekAddon {
    fn to_any(&self) -> &dyn Any {
        self
    }

    fn to_any_mut(&mut self) -> Option<&mut dyn Any> {
        Some(self)
    }
}

/// Runs the LSP query for `kind` and opens the peek below the cursor. A lone
/// result is peeked like any other: jumping to it would defeat the point of
/// staying put. Empty responses are handled by [`resolve_matches`], which
/// reports them, so no peek opens for those.
pub(crate) fn open_for_editor(
    kind: LspPickerKind,
    editor: WeakEntity<Editor>,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(workspace) = editor
        .upgrade()
        .and_then(|editor| editor.read(cx).workspace())
    else {
        return;
    };
    let project = workspace.read(cx).project().clone();
    let workspace = workspace.downgrade();
    window
        .spawn(cx, async move |cx| {
            let Some((kind, matches)) =
                resolve_matches(kind, &editor, &workspace, &project, SingleResult::Show, cx).await
            else {
                return;
            };
            editor
                .update_in(cx, |editor, window, cx| {
                    show_peek(kind, matches, project, editor, window, cx);
                })
                .log_err();
        })
        .detach();
}

fn show_peek(
    kind: LspPickerKind,
    matches: Vec<LocationMatch>,
    project: Entity<Project>,
    editor: &mut Editor,
    window: &mut Window,
    cx: &mut Context<Editor>,
) {
    telemetry::lathe_feature_used(telemetry::LatheFeature::PeekDefinition);
    close_peek(editor, window, cx);
    if editor.addon::<PeekAddon>().is_none() {
        editor.register_addon(PeekAddon { open: None });
    }

    let anchor = editor.selections.newest_anchor().head();
    let owner = cx.entity().downgrade();
    let view = cx.new(|cx| PeekView::new(kind, matches, project, owner, window, cx));

    let block_view = view.clone();
    let block_id = editor
        .insert_blocks(
            [BlockProperties {
                placement: BlockPlacement::Below(anchor),
                height: Some(PEEK_ROWS),
                style: BlockStyle::Flex,
                render: Arc::new(move |block_cx: &mut BlockContext| {
                    // A full-width block already spans to the right edge of the
                    // tab, underneath the minimap and scrollbar - that is why an
                    // undeferred peek gets painted over rather than clipped. So
                    // it needs no extra width, only a later paint; widening it
                    // here would push it out of the tab and over whatever panel
                    // is docked to the right.
                    PaintAboveMinimap::new(
                        div()
                            .h(block_cx.line_height * PEEK_ROWS as f32)
                            .w_full()
                            .pl(block_cx.margins.gutter.full_width())
                            .child(block_view.clone()),
                    )
                    .into_any_element()
                }),
                priority: 0,
            }],
            Some(Autoscroll::fit()),
            cx,
        )
        .into_iter()
        .next();
    let Some(block_id) = block_id else {
        return;
    };

    if let Some(addon) = editor.addon_mut::<PeekAddon>() {
        addon.open = Some(OpenPeek {
            view: view.clone(),
            block_id,
        });
    }
    view.read(cx).focus_handle.clone().focus(window, cx);
    cx.notify();
}

/// Removes the peek block from `editor`. A no-op when no peek is open.
fn close_peek(editor: &mut Editor, window: &mut Window, cx: &mut Context<Editor>) {
    let open = editor
        .addon_mut::<PeekAddon>()
        .and_then(|addon| addon.open.take());
    let Some(open) = open else {
        return;
    };
    // Only take focus back when the peek is the thing losing it. The user may
    // have clicked into the editor and re-run the action, in which case focus
    // already belongs where it is.
    let peek_focused = open.view.read(cx).focus_handle.contains_focused(window, cx);
    editor.remove_blocks(HashSet::from_iter([open.block_id]), None, cx);
    if peek_focused {
        editor.focus_handle(cx).focus(window, cx);
    }
    cx.notify();
}

struct PeekView {
    kind: LspPickerKind,
    project: Entity<Project>,
    /// The editor the peek block was inserted into, used to close the peek and
    /// to navigate when a location is confirmed.
    owner: WeakEntity<Editor>,
    matches: Vec<LocationMatch>,
    entries: Vec<Entry>,
    selected_index: usize,
    max_line_number: u32,
    preview_editor: Entity<Editor>,
    focus_handle: FocusHandle,
    /// Virtualized: a symbol with thousands of references would otherwise lay
    /// out every row on every frame.
    list_state: ListState,
    /// Share of the peek's width given to the list. Adjusted by dragging the
    /// divider, and shared with later peeks through [`ListWidthFraction`].
    list_width_fraction: f32,
    /// Bounds of the row holding the preview and the list, captured during
    /// layout so a drag can be turned into a fraction of that row.
    body_bounds: Bounds<Pixels>,
    _dismiss_on_focus_out: Subscription,
}

impl PeekView {
    fn new(
        kind: LspPickerKind,
        matches: Vec<LocationMatch>,
        project: Entity<Project>,
        owner: WeakEntity<Editor>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let match_indices = (0..matches.len()).collect::<Vec<_>>();
        let (entries, max_line_number) = group_entries(&matches, &match_indices);
        let entry_count = entries.len();

        let preview_editor = cx.new(|cx| {
            // Narrowed per buffer as excerpts are set; the peek never writes.
            let multi_buffer = cx.new(|_| MultiBuffer::without_headers(Capability::ReadWrite));
            let mut editor = Editor::for_multibuffer(multi_buffer, None, window, cx);
            let gutter_line_numbers = EditorSettings::get_global(cx).gutter.line_numbers;
            editor.set_read_only(true);
            editor.set_input_enabled(false);
            editor.disable_scrollbars_and_minimap(window, cx);
            editor.disable_inline_diagnostics();
            editor.disable_diagnostics(cx);
            editor.disable_expand_excerpt_buttons(cx);
            editor.disable_mouse_wheel_zoom();
            editor.set_show_gutter(gutter_line_numbers, cx);
            editor.set_show_line_numbers(gutter_line_numbers, cx);
            editor.set_show_breakpoints(false, cx);
            editor.set_show_bookmarks(false, cx);
            editor.set_show_code_actions(false, cx);
            editor.set_show_runnables(false, cx);
            editor.set_show_git_diff_gutter(false, cx);
            editor.set_show_wrap_guides(false, cx);
            editor.set_show_indent_guides(false, cx);
            editor.set_show_cursor_when_unfocused(false, cx);
            editor.set_soft_wrap_mode(language::language_settings::SoftWrap::None, cx);
            editor
        });

        // Clicking back into the code (or anywhere else) dismisses the peek, so
        // it cannot be left behind occupying rows with no obvious way to close
        // it. Focus moving *into* the preview editor keeps the peek's handle on
        // the focus path, so this only fires when focus really leaves.
        let focus_handle = cx.focus_handle();
        let dismiss_on_focus_out =
            cx.on_focus_out(&focus_handle, window, |this: &mut Self, _, window, cx| {
                this.close(window, cx);
            });

        let mut this = Self {
            kind,
            project,
            owner,
            matches,
            entries,
            selected_index: 0,
            max_line_number,
            preview_editor,
            focus_handle,
            list_state: ListState::new(entry_count, ListAlignment::Top, px(400.)),
            list_width_fraction: list_width_fraction(cx),
            body_bounds: Bounds::default(),
            _dismiss_on_focus_out: dismiss_on_focus_out,
        };
        this.selected_index = this.first_selectable_index().unwrap_or(0);
        this.update_preview(cx);
        this
    }

    fn first_selectable_index(&self) -> Option<usize> {
        self.entries
            .iter()
            .position(|entry| matches!(entry, Entry::Match(_)))
    }

    fn last_selectable_index(&self) -> Option<usize> {
        self.entries
            .iter()
            .rposition(|entry| matches!(entry, Entry::Match(_)))
    }

    fn selected_location_match(&self) -> Option<&LocationMatch> {
        match self.entries.get(self.selected_index)? {
            Entry::Match(match_index) => self.matches.get(*match_index),
            Entry::Header(_) | Entry::Separator => None,
        }
    }

    /// Number of files the results span, for the header summary.
    fn file_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|entry| matches!(entry, Entry::Header(_)))
            .count()
    }

    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.selected_index == index {
            return;
        }
        self.selected_index = index;
        self.update_preview(cx);
        cx.notify();
    }

    /// Selects `index` and scrolls it into view. Only for keyboard navigation:
    /// scrolling on a *click* would move the row out from under the pointer
    /// between the two clicks of a double click, so the second click would miss
    /// (or hit a different row).
    fn select_and_scroll(&mut self, index: usize, cx: &mut Context<Self>) {
        self.select(index, cx);
        self.list_state.scroll_to_reveal_item(index);
    }

    /// Moves the selection to the next selectable row in `direction`, wrapping
    /// around the ends of the list. Headers and separators are skipped.
    fn select_step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let len = self.entries.len();
        if len == 0 {
            return;
        }
        let mut index = self.selected_index;
        for _ in 0..len {
            index = if forward {
                (index + 1) % len
            } else {
                (index + len - 1) % len
            };
            if matches!(self.entries.get(index), Some(Entry::Match(_))) {
                self.select_and_scroll(index, cx);
                return;
            }
        }
    }

    fn select_next(&mut self, _: &menu::SelectNext, _: &mut Window, cx: &mut Context<Self>) {
        self.select_step(true, cx);
    }

    fn select_previous(
        &mut self,
        _: &menu::SelectPrevious,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_step(false, cx);
    }

    fn select_first(&mut self, _: &menu::SelectFirst, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.first_selectable_index() {
            self.select_and_scroll(index, cx);
        }
    }

    fn select_last(&mut self, _: &menu::SelectLast, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.last_selectable_index() {
            self.select_and_scroll(index, cx);
        }
    }

    fn confirm(&mut self, _: &menu::Confirm, window: &mut Window, cx: &mut Context<Self>) {
        self.open_selected(false, window, cx);
    }

    fn secondary_confirm(
        &mut self,
        _: &menu::SecondaryConfirm,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_selected(true, window, cx);
    }

    fn cancel(&mut self, _: &menu::Cancel, window: &mut Window, cx: &mut Context<Self>) {
        self.close(window, cx);
    }

    /// Escape reaches the peek as `editor::Cancel` when focus is inside the
    /// preview editor, which propagates the action once it has nothing of its
    /// own left to cancel.
    fn editor_cancel(
        &mut self,
        _: &editor::actions::Cancel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close(window, cx);
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.tear_down(None, window, cx);
    }

    /// Navigates the owning editor to the selected location and closes the peek.
    fn open_selected(&mut self, split: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(location_match) = self.selected_location_match() else {
            return;
        };
        let location = Location {
            buffer: location_match.buffer.clone(),
            range: location_match.anchor_range.clone(),
        };
        self.tear_down(Some((location, split)), window, cx);
    }

    /// Closes this peek and optionally navigates to `location` afterwards:
    /// navigating within the same editor first would leave the block anchored at
    /// the old cursor line.
    ///
    /// Deferred because callers run inside an update of this view, which the
    /// teardown reads back through the editor's addon. The identity check covers
    /// the gap that deferral opens: a peek that has already been replaced (its
    /// focus-out listener fires after the replacement took focus) must not tear
    /// down its successor.
    fn tear_down(
        &mut self,
        navigate_to: Option<(Location, bool)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(owner) = self.owner.upgrade() else {
            return;
        };
        let this = cx.entity().downgrade();
        window.defer(cx, move |window, cx| {
            owner.update(cx, |editor, cx| {
                let is_current = editor
                    .addon::<PeekAddon>()
                    .and_then(|addon| addon.open.as_ref())
                    .is_some_and(|open| open.view.entity_id() == this.entity_id());
                if is_current {
                    close_peek(editor, window, cx);
                }
                if let Some((location, split)) = navigate_to {
                    editor
                        .open_location(location, split, window, cx)
                        .detach_and_log_err(cx);
                }
            });
        });
    }

    /// Points the preview editor at the selected location, highlighting the
    /// matched range and centering it.
    fn update_preview(&mut self, cx: &mut Context<Self>) {
        let Some(location_match) = self.selected_location_match() else {
            return;
        };
        let buffer = location_match.buffer.clone();
        let anchor_range = location_match.anchor_range.clone();
        let focus_row = location_match.line_number.saturating_sub(1);

        self.preview_editor.update(cx, |editor, cx| {
            let multi_buffer = editor.buffer().clone();
            multi_buffer.update(cx, |multi_buffer, cx| {
                multi_buffer.clear(cx);
                multi_buffer.set_excerpts_for_buffer(
                    buffer,
                    [Point::new(focus_row, 0)..Point::new(focus_row, 0)],
                    PREVIEW_CONTEXT_ROWS,
                    cx,
                );
            });

            editor.clear_row_highlights::<PeekMatchLineHighlight>();
            editor.clear_background_highlights(HighlightKey::PeekPreview, cx);

            let snapshot = multi_buffer.read(cx).snapshot(cx);
            let Some(range) = snapshot
                .anchor_in_excerpt(anchor_range.start)
                .zip(snapshot.anchor_in_excerpt(anchor_range.end))
                .map(|(start, end)| start..end)
            else {
                return;
            };

            editor.highlight_rows::<PeekMatchLineHighlight>(
                range.clone(),
                |cx| cx.theme().colors().editor_active_line_background,
                RowHighlightOptions::default(),
                cx,
            );
            editor.highlight_background(
                HighlightKey::PeekPreview,
                std::slice::from_ref(&range),
                |_, theme| theme.colors().search_match_background,
                cx,
            );
            editor.request_autoscroll(Autoscroll::center().for_anchor(range.start), cx);
        });
    }
}

#[cfg(test)]
mod tests;
