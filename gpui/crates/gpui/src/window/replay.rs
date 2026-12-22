use crate::window::{PaintIndex, PrepaintStateIndex};
use crate::{
    AnyElement, App, AvailableSpace, Bounds, ContentMask, EntityId, GlobalElementId, Pixels, Size,
    TextStyle, Window,
};
use gpui_util::collections::FxHashSet;
use std::{mem, ops::Range};

struct ViewRecording {
    prepaint_range: Range<PrepaintStateIndex>,
    paint: ViewPaint,
    cache_key: ViewCacheKey,
    /// Reads from both phases, restored during prepaint replay so the window stays subscribed.
    accessed_entities: FxHashSet<EntityId>,
}

/// Prepaint may be retried or never followed by paint. Only a completed
/// recording indexes both buffers of the same frame.
enum ViewPaint {
    Pending,
    Replaying(Range<PaintIndex>),
    Recorded {
        frame: u64,
        range: Range<PaintIndex>,
    },
}

struct ViewCacheKey {
    bounds: Bounds<Pixels>,
    content_mask: ContentMask<Pixels>,
    text_style: TextStyle,
    rem_size: Pixels,
    opacity: f32,
}

impl ViewCacheKey {
    /// Compare opacity by bits so that a NaN opacity still matches itself.
    fn matches(&self, other: &Self) -> bool {
        let Self {
            bounds,
            content_mask,
            text_style,
            rem_size,
            opacity,
        } = self;
        *bounds == other.bounds
            && *content_mask == other.content_mask
            && *text_style == other.text_style
            && *rem_size == other.rem_size
            && opacity.to_bits() == other.opacity.to_bits()
    }
}

impl Window {
    pub(super) fn begin_replay_frame(&mut self) {
        self.next_frame.generation = self.rendered_frame.generation.wrapping_add(1);
    }

    #[inline(never)]
    pub(crate) fn prepaint_view(
        &mut self,
        entity_id: EntityId,
        global_id: Option<&GlobalElementId>,
        bounds: Bounds<Pixels>,
        element: &mut Option<AnyElement>,
        cx: &mut App,
        render: &mut dyn FnMut(&mut Window, &mut App) -> AnyElement,
    ) -> Option<AnyElement> {
        self.set_view_id(entity_id);
        self.with_rendered_view(entity_id, |window| {
            if let Some(mut element) = element.take() {
                element.prepaint(window, cx);
                return Some(element);
            }

            window.with_element_state::<ViewRecording, _>(
                global_id.unwrap(),
                |recording, window| {
                    let cache_key = ViewCacheKey {
                        bounds,
                        content_mask: window.content_mask(),
                        text_style: window.text_style(),
                        rem_size: window.rem_size(),
                        opacity: window.element_opacity(),
                    };

                    if let Some(mut recording) = recording
                        && let ViewPaint::Recorded { frame, range } = recording.paint
                        && frame == window.rendered_frame.generation
                        && recording.cache_key.matches(&cache_key)
                        && !window.dirty_views.contains(&entity_id)
                        && !window.refreshing
                    {
                        let ((), prepaint_range) = window.capture_prepaint(|window| {
                            window.reuse_prepaint(recording.prepaint_range.clone());
                            cx.replay_accessed_entities(&recording.accessed_entities);
                        });
                        recording.prepaint_range = prepaint_range;
                        recording.paint = ViewPaint::Replaying(range);
                        return (None, recording);
                    }

                    let ((element, accessed_entities), prepaint_range) =
                        window.with_view_refresh(|window| {
                            window.capture_prepaint(|window| {
                                cx.detect_accessed_entities(|cx| {
                                    let mut element = render(window, cx);
                                    element.layout_as_root(
                                        Size::<AvailableSpace>::from(bounds.size),
                                        window,
                                        cx,
                                    );
                                    element.prepaint_at(bounds.origin, window, cx);
                                    element
                                })
                            })
                        });

                    (
                        Some(element),
                        ViewRecording {
                            prepaint_range,
                            paint: ViewPaint::Pending,
                            cache_key,
                            accessed_entities,
                        },
                    )
                },
            )
        })
    }

    #[inline(never)]
    pub(crate) fn paint_view(
        &mut self,
        entity_id: EntityId,
        cached: bool,
        global_id: Option<&GlobalElementId>,
        element: &mut Option<AnyElement>,
        cx: &mut App,
    ) {
        self.with_rendered_view(entity_id, |window| {
            if window.is_inspector_picking(cx) || !cached {
                element.as_mut().unwrap().paint(window, cx);
                return;
            }

            window.with_element_state::<ViewRecording, _>(
                global_id.unwrap(),
                |recording, window| {
                    let mut recording = recording.unwrap();
                    let ((), range) = window.capture_paint(|window| {
                        let opacity = window.element_opacity();

                        // Hover and drag-over styles use the current frame's hit test, which isn't
                        // known until prepaint finishes. Keep the opacity that actually produced the
                        // output and schedule a correction if replay used a different opacity.
                        if let Some(element) = element {
                            window.with_view_refresh(|window| {
                                let ((), accessed_entities) =
                                    cx.detect_accessed_entities(|cx| element.paint(window, cx));
                                recording.accessed_entities.extend(accessed_entities);
                            });
                            recording.cache_key.opacity = opacity;
                        } else {
                            let ViewPaint::Replaying(range) = recording.paint else {
                                unreachable!("cached view must be prepainted before replay");
                            };
                            window.reuse_paint(range);
                            if recording.cache_key.opacity.to_bits() != opacity.to_bits() {
                                window.request_animation_frame();
                            }
                        }
                    });
                    recording.paint = ViewPaint::Recorded {
                        frame: window.next_frame.generation,
                        range,
                    };
                    ((), recording)
                },
            );
        });
    }

    #[inline]
    pub(super) fn capture_prepaint<R>(
        &mut self,
        prepaint: impl FnOnce(&mut Self) -> R,
    ) -> (R, Range<PrepaintStateIndex>) {
        let start = self.prepaint_index();
        let result = prepaint(self);
        (result, start..self.prepaint_index())
    }

    #[inline]
    pub(super) fn capture_paint<R>(
        &mut self,
        paint: impl FnOnce(&mut Self) -> R,
    ) -> (R, Range<PaintIndex>) {
        let start = self.paint_index();
        let result = paint(self);
        (result, start..self.paint_index())
    }

    #[inline]
    fn with_view_refresh<R>(&mut self, draw: impl FnOnce(&mut Self) -> R) -> R {
        let refreshing = mem::replace(&mut self.refreshing, true);
        let result = draw(self);
        self.refreshing = refreshing;
        result
    }
}
