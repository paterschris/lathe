mod color_literal;

use std::{cell::Cell, ops::Range, rc::Rc};

use gpui::{
    Bounds, DismissEvent, DragMoveEvent, Empty, Entity, EventEmitter, FocusHandle, Focusable, Hsla,
    MouseButton, MouseDownEvent, Pixels, Point as PixelPoint, Rgba, Stateful, Subscription,
    WeakEntity, canvas, linear_color_stop, linear_gradient, relative,
};
use multi_buffer::{Anchor, MultiBufferRow, MultiBufferSnapshot, ToPoint as _};
use text::Point;
use ui::prelude::*;
use workspace::ModalView;

use crate::{Editor, EditorEvent, actions::PickColor};

pub(crate) use color_literal::color_literals;
use color_literal::{ColorLiteral, color_literal_at};

impl Editor {
    /// The color literal under the newest cursor, as an anchor range plus the
    /// parsed literal.
    pub(crate) fn color_literal_at_cursor(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<(Range<Anchor>, ColorLiteral)> {
        let display_snapshot = self.display_snapshot(cx);
        let cursor = self.selections.newest::<Point>(&display_snapshot).head();
        let snapshot = self.buffer().read(cx).snapshot(cx);
        color_literal_at_point(&snapshot, cursor)
    }

    pub(crate) fn pick_color(
        &mut self,
        _: &PickColor,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((range, literal)) = self.color_literal_at_cursor(cx) else {
            return;
        };
        self.open_color_picker(range, literal, window, cx);
    }

    /// Opens the picker on the color literal at `position`: where a swatch
    /// sits, which is the literal's start.
    pub(crate) fn pick_color_at(
        &mut self,
        position: Anchor,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let snapshot = self.buffer().read(cx).snapshot(cx);
        let point = position.to_point(&snapshot);
        let Some((range, literal)) = color_literal_at_point(&snapshot, point) else {
            return;
        };
        self.open_color_picker(range, literal, window, cx);
    }

    fn open_color_picker(
        &mut self,
        range: Range<Anchor>,
        literal: ColorLiteral,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.read_only(cx) {
            return;
        }
        let Some(workspace) = self.workspace() else {
            return;
        };
        let editor = cx.entity().downgrade();
        workspace.update(cx, |workspace, cx| {
            workspace.toggle_modal(window, cx, |window, cx| {
                ColorPicker::new(editor, range, literal, window, cx)
            });
        });
    }
}

fn color_literal_at_point(
    snapshot: &MultiBufferSnapshot,
    point: Point,
) -> Option<(Range<Anchor>, ColorLiteral)> {
    let line_start = Point::new(point.row, 0);
    let line_end = Point::new(point.row, snapshot.line_len(MultiBufferRow(point.row)));
    let line: String = snapshot.text_for_range(line_start..line_end).collect();
    let literal = color_literal_at(&line, point.column as usize)?;
    let start = snapshot.anchor_before(Point::new(point.row, literal.range.0 as u32));
    let end = snapshot.anchor_after(Point::new(point.row, literal.range.1 as u32));
    Some((start..end, literal))
}

/// Hue, saturation, value and alpha, each in `0.0..=1.0`. The picker keeps its
/// own HSV state rather than round-tripping through RGB, which would lose the
/// hue whenever saturation or value reaches zero.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Hsva {
    h: f32,
    s: f32,
    v: f32,
    a: f32,
}

impl Hsva {
    fn to_rgba(self) -> Rgba {
        let hue = self.h.rem_euclid(1.) * 6.;
        let chroma = self.v * self.s;
        let second = chroma * (1. - (hue % 2. - 1.).abs());
        let (red, green, blue) = match hue as u32 {
            0 => (chroma, second, 0.),
            1 => (second, chroma, 0.),
            2 => (0., chroma, second),
            3 => (0., second, chroma),
            4 => (second, 0., chroma),
            _ => (chroma, 0., second),
        };
        let offset = self.v - chroma;
        Rgba {
            r: red + offset,
            g: green + offset,
            b: blue + offset,
            a: self.a,
        }
    }

    fn from_rgba(color: Rgba) -> Self {
        let max = color.r.max(color.g).max(color.b);
        let min = color.r.min(color.g).min(color.b);
        let delta = max - min;
        let hue = if delta == 0. {
            0.
        } else if max == color.r {
            ((color.g - color.b) / delta).rem_euclid(6.)
        } else if max == color.g {
            (color.b - color.r) / delta + 2.
        } else {
            (color.r - color.g) / delta + 4.
        };
        Self {
            h: hue / 6.,
            s: if max == 0. { 0. } else { delta / max },
            v: max,
            a: color.a,
        }
    }

    fn with_alpha(self, alpha: f32) -> Rgba {
        Rgba {
            a: alpha,
            ..self.to_rgba()
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum ColorChannel {
    SaturationValue,
    Hue,
    Alpha,
}

struct ColorDrag(ColorChannel);

/// A color picker drawn in the workspace's modal layer, which sits above every
/// pane, dock and border in the window. Edits the literal it was opened on
/// only when confirmed, so the change lands as a single undo step.
pub struct ColorPicker {
    editor: WeakEntity<Editor>,
    range: Range<Anchor>,
    literal: ColorLiteral,
    color: Hsva,
    input: Entity<Editor>,
    input_invalid: bool,
    syncing_input: bool,
    saturation_value_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    hue_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    alpha_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    _subscriptions: Vec<Subscription>,
}

impl ModalView for ColorPicker {}

impl EventEmitter<DismissEvent> for ColorPicker {}

impl Focusable for ColorPicker {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.focus_handle(cx)
    }
}

impl ColorPicker {
    fn new(
        editor: WeakEntity<Editor>,
        range: Range<Anchor>,
        literal: ColorLiteral,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let text = literal.format(literal.color);
        let input = cx.new(|cx| {
            let mut input = Editor::single_line(window, cx);
            input.set_text(text, window, cx);
            input.select_all(&Default::default(), window, cx);
            input
        });
        let subscription = cx.subscribe(&input, |this, _, event: &EditorEvent, cx| {
            if matches!(event, EditorEvent::BufferEdited) {
                this.input_edited(cx);
            }
        });
        Self {
            editor,
            range,
            literal,
            color: Hsva::from_rgba(literal.color),
            input,
            input_invalid: false,
            syncing_input: false,
            saturation_value_bounds: Rc::default(),
            hue_bounds: Rc::default(),
            alpha_bounds: Rc::default(),
            _subscriptions: vec![subscription],
        }
    }

    fn input_edited(&mut self, cx: &mut Context<Self>) {
        if self.syncing_input {
            return;
        }
        let text = self.input.read(cx).text(cx);
        let text = text.trim();
        let parsed = color_literals(text)
            .into_iter()
            .find(|literal| literal.range == (0, text.len()));
        self.input_invalid = parsed.is_none();
        if let Some(parsed) = parsed {
            let mut color = Hsva::from_rgba(parsed.color);
            // Keep the hue the user had when the typed color is a gray, which
            // has no hue of its own.
            if color.s == 0. || color.v == 0. {
                color.h = self.color.h;
            }
            self.color = color;
        }
        cx.notify();
    }

    fn set_color(&mut self, color: Hsva, window: &mut Window, cx: &mut Context<Self>) {
        self.color = color;
        self.input_invalid = false;
        let text = self.literal.format(color.to_rgba());
        self.syncing_input = true;
        self.input
            .update(cx, |input, cx| input.set_text(text, window, cx));
        self.syncing_input = false;
        cx.notify();
    }

    fn set_from_position(
        &mut self,
        channel: ColorChannel,
        position: PixelPoint<Pixels>,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let fraction = |offset: Pixels, length: Pixels| {
            if length <= px(0.) {
                0.
            } else {
                (offset / length).clamp(0., 1.)
            }
        };
        let x = fraction(position.x - bounds.left(), bounds.size.width);
        let y = fraction(position.y - bounds.top(), bounds.size.height);
        let mut color = self.color;
        match channel {
            ColorChannel::SaturationValue => {
                color.s = x;
                color.v = 1. - y;
            }
            // Stop just short of 1.0 so the far end of the bar stays red at
            // the end rather than wrapping back to the start.
            ColorChannel::Hue => color.h = x.min(0.9999),
            ColorChannel::Alpha => color.a = x,
        }
        self.set_color(color, window, cx);
    }

    fn confirm(&mut self, _: &menu::Confirm, _window: &mut Window, cx: &mut Context<Self>) {
        if self.input_invalid {
            return;
        }
        let text = self.literal.format(self.color.to_rgba());
        let range = self.range.clone();
        self.editor
            .update(cx, |editor, cx| editor.edit([(range, text)], cx))
            .ok();
        cx.emit(DismissEvent);
    }

    fn cancel(&mut self, _: &menu::Cancel, _window: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn render_track(
        &self,
        channel: ColorChannel,
        bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let id = match channel {
            ColorChannel::SaturationValue => "color-picker-saturation-value",
            ColorChannel::Hue => "color-picker-hue",
            ColorChannel::Alpha => "color-picker-alpha",
        };
        div()
            .id(id)
            .relative()
            .w_full()
            .rounded_sm()
            .border_1()
            .border_color(cx.theme().colors().border)
            .cursor_crosshair()
            .child(
                canvas(
                    {
                        let bounds = bounds.clone();
                        move |element_bounds, _, _| bounds.set(Some(element_bounds))
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    if let Some(bounds) = bounds.get() {
                        this.set_from_position(channel, event.position, bounds, window, cx);
                    }
                }),
            )
            .on_drag(ColorDrag(channel), |_, _, _, cx| cx.new(|_| Empty))
            .on_drag_move(
                cx.listener(move |this, event: &DragMoveEvent<ColorDrag>, window, cx| {
                    if event.drag(cx).0 == channel {
                        this.set_from_position(
                            channel,
                            event.event.position,
                            event.bounds,
                            window,
                            cx,
                        );
                    }
                }),
            )
    }
}

fn thumb(color: Hsla) -> Div {
    div()
        .absolute()
        .size_3()
        .rounded_full()
        .border_2()
        .border_color(gpui::white())
        .shadow_sm()
        .bg(color)
}

fn swatch(color: Rgba, cx: &App) -> Div {
    // A light backdrop so a translucent color still reads as translucent.
    div()
        .flex_1()
        .h_8()
        .bg(gpui::rgb(0xcccccc))
        .child(div().size_full().bg(color))
        .border_1()
        .border_color(cx.theme().colors().border)
}

impl Render for ColorPicker {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let color = self.color.to_rgba();
        let pure_hue = Hsva {
            h: self.color.h,
            s: 1.,
            v: 1.,
            a: 1.,
        }
        .to_rgba();
        let opaque = self.color.with_alpha(1.);
        let thumb_inset = rems(0.375);

        let saturation_value = self
            .render_track(
                ColorChannel::SaturationValue,
                self.saturation_value_bounds.clone(),
                cx,
            )
            .h(rems(10.))
            .bg(linear_gradient(
                90.,
                linear_color_stop(gpui::white(), 0.),
                linear_color_stop(pure_hue, 1.),
            ))
            .child(div().absolute().size_full().bg(linear_gradient(
                180.,
                linear_color_stop(gpui::transparent_black(), 0.),
                linear_color_stop(gpui::black(), 1.),
            )))
            .child(
                thumb(opaque.into())
                    .left(relative(self.color.s))
                    .top(relative(1. - self.color.v))
                    .ml(-thumb_inset)
                    .mt(-thumb_inset),
            );

        let hue_stops: Vec<Rgba> = (0..=6)
            .map(|index| {
                Hsva {
                    h: index as f32 / 6.,
                    s: 1.,
                    v: 1.,
                    a: 1.,
                }
                .to_rgba()
            })
            .collect();
        let hue = self
            .render_track(ColorChannel::Hue, self.hue_bounds.clone(), cx)
            .h_4()
            .child(
                h_flex()
                    .size_full()
                    .children(hue_stops.windows(2).map(|pair| {
                        div().h_full().flex_1().bg(linear_gradient(
                            90.,
                            linear_color_stop(pair[0], 0.),
                            linear_color_stop(pair[1], 1.),
                        ))
                    })),
            )
            .child(
                thumb(pure_hue.into())
                    .left(relative(self.color.h))
                    .top(px(1.))
                    .ml(-thumb_inset),
            );

        let alpha = self
            .render_track(ColorChannel::Alpha, self.alpha_bounds.clone(), cx)
            .h_4()
            .bg(gpui::rgb(0xcccccc))
            .child(div().absolute().size_full().bg(linear_gradient(
                90.,
                linear_color_stop(self.color.with_alpha(0.), 0.),
                linear_color_stop(opaque, 1.),
            )))
            .child(
                thumb(color.into())
                    .left(relative(self.color.a))
                    .top(px(1.))
                    .ml(-thumb_inset),
            );

        let original = self.literal.color;
        v_flex()
            .key_context("ColorPicker")
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::cancel))
            .w(rems(20.))
            .elevation_3(cx)
            .p_3()
            .gap_3()
            .child(
                h_flex()
                    .justify_between()
                    .child(Label::new("Pick Color"))
                    .child(
                        Label::new("Enter to apply, Escape to cancel")
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    ),
            )
            .child(saturation_value)
            .child(hue)
            .child(alpha)
            .child(
                h_flex()
                    .gap_2()
                    .child(swatch(original, cx))
                    .child(swatch(color, cx)),
            )
            .child(
                div()
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .border_1()
                    .border_color(if self.input_invalid {
                        cx.theme().status().error_border
                    } else {
                        cx.theme().colors().border
                    })
                    .child(self.input.clone()),
            )
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(Button::new("color-picker-cancel", "Cancel").on_click(
                        cx.listener(|this, _, window, cx| this.cancel(&menu::Cancel, window, cx)),
                    ))
                    .child(
                        Button::new("color-picker-apply", "Apply")
                            .style(ButtonStyle::Filled)
                            .disabled(self.input_invalid)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.confirm(&menu::Confirm, window, cx)
                            })),
                    ),
            )
    }
}

#[cfg(test)]
mod tests;
