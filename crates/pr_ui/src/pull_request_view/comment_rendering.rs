//! Rendering descriptions, comment threads, reviewer chips and the new comment composer.

use super::*;

/// Full markdown styling for PR descriptions and comments: prose body in the UI
/// font, code blocks and inline code in the buffer font with syntax colors,
/// styled block quotes and links. The previous minimal style left code blocks and
/// inline code unstyled, so fenced snippets rendered as plain indented text.
///
/// Inline code spans (single backticks) are additionally tinted orange so the
/// short `identifier`-style references reviewers drop into prose stand out from
/// the surrounding text and from fenced code blocks.
pub(super) fn pr_markdown_style(window: &Window, cx: &App) -> MarkdownStyle {
    let mut style = MarkdownStyle::themed(MarkdownFont::Editor, window, cx);
    // Render the description prose at the same size as the small header labels so
    // it reads as part of the metadata block sitting above the action buttons,
    // rather than a larger prose section. Code spans/blocks keep the buffer font.
    style.base_text_style.font_size = ui::TextSize::Small.rems(cx).into();
    let orange: gpui::Hsla = gpui::rgb(0xE5_8E_2A).into();
    style.inline_code.color = Some(orange);
    style.inline_code.background_color = Some(orange.opacity(0.12));
    style
}

/// Renders one resolved review thread as the body of an editor block: a stack of
/// comment cards (replies indented by nesting depth so a chain reads as a
/// conversation), followed by an inline reply affordance. Clicking "Reply" opens
/// a composer in place; reading the open-reply state off the view here is safe
/// because block rendering runs during the diff editor's layout, after the view's
/// own `render` has returned.
/// Drag payload identifying the description resize handle.
#[derive(Clone)]
pub(super) struct DescriptionResizeDrag;

/// A reviewer chip for the PR header: the reviewer's name plus a verdict icon
/// (green check = approved, red x = changes requested, muted dash = pending).
pub(super) fn render_reviewer_chip(reviewer: &PullRequestReviewer) -> impl IntoElement {
    let (icon, color) = match reviewer.verdict {
        Some(PullRequestReviewVerdict::Approve) => (IconName::Check, Color::Success),
        Some(PullRequestReviewVerdict::RequestChanges) => (IconName::Close, Color::Error),
        // Someone who commented has engaged, which a dash does not convey and
        // cannot be told apart from a reviewer who has not looked yet.
        Some(PullRequestReviewVerdict::Comment) => (IconName::Chat, Color::Info),
        None => (IconName::Dash, Color::Muted),
    };
    h_flex()
        .gap_1()
        .child(Icon::new(icon).size(IconSize::Small).color(color))
        .child(
            Label::new(reviewer.login.clone())
                .size(LabelSize::Small)
                .color(if reviewer.is_me {
                    Color::Default
                } else {
                    Color::Muted
                }),
        )
}

/// Renders the inline composer block for a brand-new review comment, anchored at
/// the clicked diff line. Mirrors the reply composer footer.
pub(super) fn render_new_comment_composer(
    weak_view: &WeakEntity<PullRequestView>,
    block_cx: &mut BlockContext,
) -> AnyElement {
    let accent = block_cx.app.theme().colors().border_focused;
    let editor_background = block_cx.app.theme().colors().editor_background;

    let Some(view) = weak_view.upgrade() else {
        return Empty.into_any_element();
    };
    let (editor, in_flight, location) = {
        let view = view.read(block_cx.app);
        let location = view
            .new_comment
            .as_ref()
            .map(|comment| format!("{}:{}", comment.path, comment.line));
        (
            view.new_comment_editor.clone(),
            view.new_comment_in_flight,
            location,
        )
    };
    let (Some(editor), Some(location)) = (editor, location) else {
        return Empty.into_any_element();
    };

    v_flex()
        .gap_1()
        .child(
            Label::new(format!("New comment on {location}"))
                .color(Color::Muted)
                .size(LabelSize::Small),
        )
        .child(
            div()
                .p_2()
                .rounded_md()
                .border_1()
                .border_color(accent)
                .bg(editor_background)
                .child(editor),
        )
        .child(
            h_flex()
                .gap_2()
                .child(
                    Button::new("pr-new-comment-send", "Comment")
                        .style(ButtonStyle::Filled)
                        .disabled(in_flight)
                        .on_click({
                            let weak_view = weak_view.clone();
                            move |_, _window, cx| {
                                weak_view
                                    .update(cx, |view, cx| view.submit_new_comment(cx))
                                    .ok();
                            }
                        }),
                )
                .child(
                    Button::new("pr-new-comment-cancel", "Cancel")
                        .style(ButtonStyle::Outlined)
                        .disabled(in_flight)
                        .on_click({
                            let weak_view = weak_view.clone();
                            move |_, _window, cx| {
                                weak_view
                                    .update(cx, |view, cx| view.cancel_new_comment(cx))
                                    .ok();
                            }
                        }),
                )
                .when(in_flight, |this| {
                    this.child(Label::new("…").color(Color::Muted).size(LabelSize::Small))
                }),
        )
        .into_any_element()
}

pub(super) fn render_comment_thread(
    comments: &[(ThreadComment, Entity<Markdown>)],
    root_id: u64,
    resolved: bool,
    weak_view: &WeakEntity<PullRequestView>,
    block_cx: &mut BlockContext,
) -> AnyElement {
    let border = block_cx.app.theme().colors().border_variant;
    let background = block_cx.app.theme().colors().element_background;
    let accent = block_cx.app.theme().colors().border_focused;
    let editor_background = block_cx.app.theme().colors().editor_background;
    let style = pr_markdown_style(block_cx.window, block_cx.app);

    let (reply_open, reply_editor, reply_in_flight, expanded) = match weak_view.upgrade() {
        Some(view) => {
            let view = view.read(block_cx.app);
            (
                view.reply_target == Some(root_id),
                view.reply_editor.clone(),
                view.reply_in_flight,
                view.expanded_threads.contains(&root_id),
            )
        }
        None => (false, None, false, false),
    };

    // A resolved thread collapses to a single decorator row until expanded.
    if resolved && !expanded {
        let author = comments
            .first()
            .map(|(comment, _)| comment.author.clone())
            .unwrap_or_default();
        let count = comments.len();
        return h_flex()
            .mx_4()
            .my_1()
            .p_2()
            .gap_2()
            .flex_wrap()
            .rounded_md()
            .border_1()
            .border_color(border)
            .bg(background)
            .child(
                Icon::new(IconName::Check)
                    .size(IconSize::Small)
                    .color(Color::Success),
            )
            .child(
                Label::new("Resolved")
                    .color(Color::Success)
                    .size(LabelSize::Small),
            )
            .child(Label::new(author).size(LabelSize::Small))
            .child(
                Label::new(format!(
                    "{count} {}",
                    if count == 1 { "comment" } else { "comments" }
                ))
                .color(Color::Muted)
                .size(LabelSize::Small),
            )
            .child(
                Button::new(("pr-thread-expand", root_id as usize), "Show")
                    .style(ButtonStyle::Outlined)
                    .on_click({
                        let weak_view = weak_view.clone();
                        move |_, _window, cx| {
                            weak_view
                                .update(cx, |view, cx| view.toggle_thread_expanded(root_id, cx))
                                .ok();
                        }
                    }),
            )
            .into_any_element();
    }

    let reply_editor = reply_open.then_some(reply_editor).flatten();

    let cards = v_flex()
        .gap_1()
        .children(comments.iter().map(|(comment, markdown)| {
            // Indent replies; cap the depth so a deep chain stays on-screen.
            let indent = px((comment.depth.min(6) as f32) * 16.0);
            v_flex()
                .ml(indent)
                .p_2()
                .gap_1()
                .rounded_md()
                .border_1()
                .border_color(border)
                .bg(background)
                .when(comment.depth > 0, |this| {
                    this.border_l_2().border_color(accent)
                })
                .child(
                    h_flex()
                        .gap_2()
                        .flex_wrap()
                        .child(Label::new(comment.author.clone()).size(LabelSize::Small))
                        .when(comment.depth == 0, |this| {
                            this.child(
                                Label::new(comment.location.clone())
                                    .color(Color::Muted)
                                    .size(LabelSize::Small),
                            )
                        })
                        .child(
                            // Hosts return a full ISO-8601 timestamp; show the
                            // calendar date, matching the PR header, rather than
                            // a raw machine string in the middle of a thread.
                            Label::new(
                                iso_calendar_date(&comment.created_at)
                                    .unwrap_or_else(|| comment.created_at.clone()),
                            )
                            .color(Color::Muted)
                            .size(LabelSize::Small),
                        ),
                )
                .child(MarkdownElement::new(markdown.clone(), style.clone()))
        }));

    let footer = match reply_editor {
        Some(editor) => v_flex()
            .gap_1()
            .child(
                div()
                    .p_2()
                    .rounded_md()
                    .border_1()
                    .border_color(accent)
                    .bg(editor_background)
                    .child(editor),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new(("pr-reply-send", root_id as usize), "Reply")
                            .style(ButtonStyle::Filled)
                            .disabled(reply_in_flight)
                            .on_click({
                                let weak_view = weak_view.clone();
                                move |_, _window, cx| {
                                    weak_view.update(cx, |view, cx| view.submit_reply(cx)).ok();
                                }
                            }),
                    )
                    .child(
                        Button::new(("pr-reply-cancel", root_id as usize), "Cancel")
                            .style(ButtonStyle::Outlined)
                            .disabled(reply_in_flight)
                            .on_click({
                                let weak_view = weak_view.clone();
                                move |_, _window, cx| {
                                    weak_view.update(cx, |view, cx| view.cancel_reply(cx)).ok();
                                }
                            }),
                    )
                    .when(reply_in_flight, |this| {
                        this.child(Label::new("…").color(Color::Muted).size(LabelSize::Small))
                    }),
            )
            .into_any_element(),
        None => Button::new(("pr-reply", root_id as usize), "Reply")
            .style(ButtonStyle::Outlined)
            .on_click({
                let weak_view = weak_view.clone();
                move |_, window, cx| {
                    weak_view
                        .update(cx, |view, cx| view.start_reply(root_id, window, cx))
                        .ok();
                }
            })
            .into_any_element(),
    };

    v_flex()
        .mx_4()
        .my_1()
        .gap_1()
        // An expanded resolved thread keeps the decorator plus a control to
        // collapse it again.
        .when(resolved, |this| {
            this.child(
                h_flex()
                    .gap_2()
                    .child(
                        Icon::new(IconName::Check)
                            .size(IconSize::Small)
                            .color(Color::Success),
                    )
                    .child(
                        Label::new("Resolved")
                            .color(Color::Success)
                            .size(LabelSize::Small),
                    )
                    .child(
                        Button::new(("pr-thread-collapse", root_id as usize), "Hide")
                            .style(ButtonStyle::Outlined)
                            .on_click({
                                let weak_view = weak_view.clone();
                                move |_, _window, cx| {
                                    weak_view
                                        .update(cx, |view, cx| {
                                            view.toggle_thread_expanded(root_id, cx)
                                        })
                                        .ok();
                                }
                            }),
                    ),
            )
        })
        .child(cards)
        .child(footer)
        .into_any_element()
}
