#![doc = include_str!("../README.md")]
#![warn(missing_docs)]
#![cfg_attr(
    test,
    expect(
        unreachable_pub,
        reason = "actions! generates public actions in private test modules"
    )
)]
#![allow(clippy::type_complexity)] // Not useful, GPUI makes heavy use of callbacks

pub extern crate accesskit;
pub extern crate http_client;
#[cfg(any(test, feature = "test-support"))]
pub extern crate proptest;
/// Subsecond entry points for hot-patching callbacks outside GPUI's render boundaries.
#[cfg(all(
    feature = "hot-reload",
    any(
        target_os = "macos",
        target_os = "linux",
        target_os = "windows",
        target_os = "ios"
    )
))]
pub extern crate subsecond;

extern crate self as gpui;

pub mod colors;
pub mod prelude;
pub mod profiler;

#[macro_use]
mod action;
mod app;
mod arena;
mod asset_cache;
mod assets;
mod atlas;
mod color;
mod easing;
mod element;
mod elements;
mod executor;
mod file_system;
mod focus;
mod geometry;
mod gestures;
mod global;
mod image_format;
mod input;
mod inspector;
mod interactive;
mod key_dispatch;
mod keymap;
mod path;
mod platform;
mod platform_scheduler;
mod scene;
mod shared_uri;
mod spring;
mod style;
mod styled;
mod subscription;
mod svg_renderer;
mod taffy;
mod text_system;
mod transformation;
mod util;
mod view;
mod window;

#[cfg(feature = "profiler")]
mod debug_overlay;
#[cfg(feature = "profiler")]
pub use debug_overlay::DebugFrameOverlayMode;

#[cfg(gpui_hot_reload)]
mod hot_reload;
pub mod queue;

#[cfg(any(test, feature = "bench-support"))]
pub mod randomized_element_tree;

#[cfg(any(test, feature = "test-support", feature = "bench-support"))]
mod bench;
#[cfg(any(test, feature = "test-support", feature = "bench-support"))]
mod seeds;
#[cfg(any(test, feature = "test-support", feature = "bench-support"))]
pub use seeds::calculate_seeds;

#[cfg(any(test, feature = "test-support"))]
pub mod test;
#[cfg(any(test, feature = "test-support"))]
pub use test::{
    Observation, apply_seed_to_proptest_config, observe, run_test, run_test_once, seed_strategy,
};

/// Do not touch, here be dragons for use by gpui_macros and such.
#[doc(hidden)]
pub mod private {
    pub use anyhow;
    #[cfg(feature = "bench-support")]
    pub use criterion;
    pub use inventory;
    pub use rand;
    pub use schemars;
    pub use serde;
    pub use serde_json;
}

pub use queue::{PriorityQueueReceiver, PriorityQueueSender};

pub use accesskit::{Action as AccessibleAction, Orientation, Role, Toggled};
pub use action::{
    Action, ActionBuildError, NoAction, Unbind, generate_list_of_all_registered_actions,
    is_no_action, is_unbind,
};
#[doc(hidden)]
pub use action::{MacroActionBuilder, MacroActionData};
pub use anyhow::Result;
#[cfg(any(test, feature = "test-support", gpui_leak_detection))]
pub use app::LeakDetectorSnapshot;
#[cfg(all(target_os = "macos", any(test, feature = "test-support")))]
pub use app::VisualTestAppContext;
pub use app::{
    AnyDrag, AnyEntity, AnyTooltip, AnyWeakEntity, App, Application, ApplicationHandle, AsyncApp,
    AsyncWindowContext, Context, CursorHideMode, Entity, EntityId, ExternalDragPayloadSource,
    GpuiBorrow, InputPreference, KeystrokeEvent, QuitMode, SHUTDOWN_TIMEOUT,
    SystemWindowTabController, WeakEntity,
};
#[doc(hidden)]
pub use app::{AppCell, AppRef, AppRefMut, SystemWindowTab};
#[cfg(feature = "bench-support")]
pub use app::{
    BenchAppContext, BenchMeasurement, BenchReport, BenchWindowContext, CountingAllocator,
    MetricReport, bench_platform,
};
#[cfg(any(test, feature = "test-support"))]
pub use app::{HeadlessAppContext, TestApp, TestAppContext, TestAppWindow, VisualTestContext};
pub use asset_cache::{Asset, AssetLogger, Resource, hash};
pub use assets::{
    AnyImageCache, AssetSource, BgraImage, DefaultImageDecoder, Image, ImageAssetLoader,
    ImageCache, ImageCacheError, ImageCacheItem, ImageCacheProvider, ImageDecodeLimits,
    ImageDecoder, ImageFrame, ImageId, ImageSource, ImgResourceLoader, RenderImage,
    RenderImageParams, RetainAllImageCache, RetainAllImageCacheProvider, retain_all,
};
pub use atlas::{AtlasTextureId, AtlasTextureKind, AtlasTile, TileId};
pub use color::{
    Background, ColorSpace, Hsla, LinearColorStop, Rgba, black, blue, checkerboard, green, hsla,
    linear_color_stop, linear_gradient, opaque_grey, pattern_slash, red, rgb, rgba,
    solid_background, swap_rgba_pa_to_bgra, transparent_black, transparent_white, white, yellow,
};
pub use easing::{
    bounce, ease_in_out, ease_out_quint, heartbeat, linear, pulsating_between, quadratic,
};
pub use element::{
    AnyElement, Drawable, Element, Empty, GlobalElementId, IntoElement, ParentElement, Render,
    RenderOnce,
};
#[cfg(any(target_os = "macos", target_os = "ios"))]
pub use elements::surface;
#[doc(hidden)]
pub use elements::{__hash_text_macro_location_unstable_do_not_use, InteractiveTextState};
pub use elements::{
    Anchored, AnchoredFitMode, AnchoredPositionMode, AnchoredState, Animation, AnimationElement,
    AnimationExt, Canvas, ContainerQuery, Deferred, DeferredScrollToItem, Div, DivFrameState,
    DivInspectorState, DragMoveEvent, ElementClickedState, ElementHoverState, FollowMode,
    GroupStyle, HoverListenerMode, ImageCacheElement, ImageStyle, Img, ImgLayoutState,
    InteractiveElement, InteractiveElementState, InteractiveText, Interactivity, ItemSize,
    LOADING_DELAY, List, ListAlignment, ListHorizontalSizingBehavior, ListMeasuringBehavior,
    ListOffset, ListPrepaintState, ListScrollEvent, ListSizingBehavior, ListState, ScrollAnchor,
    ScrollHandle, ScrollStrategy, SpringAnimationElement, Stateful, StatefulInteractiveElement,
    StyledImage, StyledText, Surface, SurfaceSource, Svg, Text, TextLayout, UniformList,
    UniformListDecoration, UniformListFrameState, UniformListScrollHandle, UniformListScrollState,
    anchored, canvas, container_query, deferred, div, image_cache, img, list, svg, uniform_list,
};
pub use executor::{
    BackgroundExecutor, DedicatedBuilder, DedicatedExecutor, FallibleTask, ForegroundExecutor,
    Instant, Priority, SchedulerLocalExecutor, SendForegroundExecutor, Task, TaskExt, Timer,
};
pub use focus::{FocusHandle, FocusId, WeakFocusHandle};
pub use geometry::{
    AbsoluteLength, Along, Anchor, Axis, Bounds, BoundsRefinement, Corners, CornersRefinement,
    DefiniteLength, DevicePixels, Edges, EdgesRefinement, GridLocation, GridPlacement, Half,
    IsZero, Length, Percentage, Pixels, Point, PointRefinement, Radians, Rems, ScaledPixels, Size,
    SizeRefinement, auto, bounds, percentage, phi, point, px, radians, relative, rems, size,
};
pub use gestures::{
    GestureKinds, GestureTuning, NullPlatformGestures, OngoingScroll, PlatformGestures,
    ScrollPhysics,
};
pub use global::{Global, ReadGlobal, UpdateGlobal};
pub use gpui_macros::{
    AppContext, IntoElement, Render, VisualContext, bench, property_test, register_action, test,
};
pub use gpui_shared_string::SharedString;
pub use gpui_util::arc_cow::ArcCow;
pub use image_format::{ClipboardImagePreferences, ImageFormat, ImageFormatIter};
pub use input::{ElementInputHandler, EntityInputHandler};
pub use inspector::InspectorElementId;
#[cfg(any(feature = "inspector", debug_assertions))]
pub use inspector::{Inspector, InspectorElementPath, InspectorRenderer, inspector_reflection};
#[expect(deprecated)]
pub use interactive::ScrollWheelEvent;
pub use interactive::{
    BackGestureEvent, BackGesturePhase, ClickEvent, ExternalDragPayload, ExternalPaths,
    FileDragPaths, FileDropEvent, GestureEvent, InputEvent, KeyDownEvent, KeyEvent, KeyUpEvent,
    KeyboardButton, KeyboardClickEvent, LongPressEvent, ModifiersChangedEvent, MouseButton,
    MouseClickEvent, MouseDownEvent, MouseEvent, MouseExitEvent, MouseMoveEvent,
    MousePressureEvent, MouseUpEvent, NavigationDirection, PinchEvent, PlatformInput,
    PressureStage, ScrollDelta, ScrollEvent, ScrollSource, TouchClickEvent, TouchDragEvent,
    TouchEvent, TouchId, TouchPhase,
};
pub use keymap::{
    BindingIndex, ContextEntry, KeyBinding, KeyBindingContextPredicate, KeyBindingMetaIndex,
    KeyContext, Keymap, KeymapVersion,
};
pub use path::{
    FillOptions, FillRule, LineCap, LineJoin, Path, PathBuilder, PathCurve, PathStyle, PathTile,
    StrokeOptions, Transform,
};
#[cfg(any(test, feature = "headless-renderer"))]
pub use platform::PlatformHeadlessRenderer;
#[cfg(any(test, feature = "test-support"))]
pub use platform::TestDispatcher;
#[cfg(any(test, feature = "test-support", feature = "bench-support"))]
pub use platform::ThreadedDispatcher;
#[cfg(all(target_os = "macos", any(test, feature = "test-support")))]
pub use platform::VisualTestPlatform;
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
pub use platform::WindowingModes;
#[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
pub use platform::layer_shell;
pub use platform::{
    A11yCallbacks, ActivationPolicy, ActivityGuard, AppLifecyclePhase, AsKeystroke, AtlasKey,
    Autocapitalize, Capslock, ClipboardEntry, ClipboardItem, ClipboardReadError, ClipboardString,
    CursorStyle, CursorStyleIter, Decorations, DisplayChanges, DisplayEvent, DisplayId,
    DummyKeyboardMapper, FontData, FrameRequestSource, GenericFontFamily, GraphicalEnvironment,
    HeadlessAtlas, InputHandler, InvalidKeystrokeError, KEYSTROKE_PARSE_EXPECTED_MESSAGE,
    KeybindingKeystroke, Keystroke, KeystrokeDisplay, MAX_BUTTONS_PER_SIDE, Menu, MenuItem,
    Modifiers, NoopTextSystem, OperatingSystem, OsAction, OsMenu, PathPromptOptions, Platform,
    PlatformAtlas, PlatformDisplay, PlatformFrameSignal, PlatformInfo, PlatformInputHandler,
    PlatformKeyboardLayout, PlatformKeyboardMapper, PlatformTarget, PlatformTextSystem,
    PlatformWindow, PowerMode, PromptButton, PromptLevel, RequestFrameOptions, ResizeEdge,
    RunnableMeta, SystemMenuType, SystemNotification, SystemNotificationAction,
    SystemNotificationResponse, TextInputAction, TextInputConfiguration, TextInputStateChange,
    TextRenderingMode, ThermalState, Tiling, TitlebarOptions, UTF16Selection, WindowAppearance,
    WindowBackgroundAppearance, WindowBounds, WindowButton, WindowButtonLayout, WindowControls,
    WindowDecorations, WindowInsets, WindowKind, WindowOptions, WindowParams, WindowVisibility,
    WindowingRequest, get_gamma_correction_ratios, popup, refresh_interval_from_hz,
};
#[doc(hidden)]
pub use platform::{
    AtlasBackend, AtlasInvalidationFlag, AtlasState, AtlasTextureList, HeadlessAtlasBackend,
    PlatformDispatcher, TasksIncluded,
};
#[cfg(feature = "bench-support")]
pub use platform::{GpuStats, GpuStatsUnsupported};
#[expect(deprecated)]
pub use platform::{OwnedMenu, OwnedMenuItem, OwnedOsMenu};
#[doc(inline)]
pub use platform::{RunnableVariant, TimerResolutionGuard};
pub use profiler::{
    ActionStatistics, ActionTiming, ActiveTiming, GLOBAL_THREAD_TIMINGS, GlobalThreadTimings,
    GuardedTaskTimings, ProfilingCollector, SerializedLocation, SerializedTaskTiming,
    SerializedThreadTaskTimings, TaskStatistics, TaskTiming, ThreadTaskStatistics,
    ThreadTaskTimings, ThreadTimings, ThreadTimingsDelta, YieldTime, get_all_timings,
    get_current_thread_task_timings, get_current_thread_timings, save_task_timing,
    set_trace_enabled, take_action_stats, take_all_stats, trace_enabled, update_running_task,
};
#[cfg(feature = "profiler")]
pub use profiler::{
    DrawPhases, FRAME_BUDGET_FLOOR, FRAME_DURATION_BUCKETS_MS, FRAME_WORK_BUCKETS_PERCENT,
    FrameDurationSnapshot, FrameEvent, FrameTiming, FrameTimingCollector, InputLatencySnapshot,
    PresentTiming, RefreshIntervalFrames, UNKNOWN_REFRESH_FRAME_BUDGET, VIEW_TIMING_FLOOR,
    ViewPhase, ViewTiming, WindowProfiler, hang, histogram_bucket_counts, journal,
    record_frame_event,
};
pub use refineable::{Cascade, CascadeSlot, IsEmpty, Refineable};
pub use scene::{
    BorderStyle, ContentMask, DrawOrder, HitboxId, MonochromeSprite, NativeViewId, PaddedBool32,
    PaintNativeView, PaintSurface, PaintedPath, PathPaint, PolychromeSprite, Primitive,
    PrimitiveBatch, Quad, Scene, Shadow, SpriteAnimationId, SubpixelSprite, Underline, quad_depth,
    quad_depth_scale,
};
pub use shared_uri::SharedUri;
pub use spring::{
    AnimationPhase, Interpolate, SpringAnimation, SpringConfig, SpringPlayback, SpringState,
    SpringTarget, sampled_easing,
};
pub use style::{
    AlignContent, AlignItems, AlignSelf, BoxShadow, Display, Fill, FlexDirection, FlexWrap,
    GridTemplate, GridTemplateMinSize, GridTemplateRefinement, HighlightStyle, JustifyContent,
    JustifyItems, JustifySelf, ObjectFit, Overflow, Position, Style, StyleRefinement, TextOverflow,
    TextStyle, TextStyleRefinement, Visibility, WhiteSpace, combine_highlights,
};
#[cfg(all(any(feature = "inspector", debug_assertions), not(rust_analyzer)))]
pub use styled::styled_reflection;
pub use styled::{
    Styled, border_style_methods, box_shadow_style_methods, cursor_style_methods,
    margin_style_methods, overflow_style_methods, padding_style_methods, position_style_methods,
    visibility_style_methods,
};
pub use subscription::Subscription;
pub use svg_renderer::{
    ParsedSvg, RenderSvgParams, SMOOTH_SVG_SCALE_FACTOR, SvgRenderer, SvgSize, SvgTextFont,
};
pub use taffy::{AvailableSpace, LayoutId};
pub use text_system::{
    Boundary, ColorBitmapSupport, ColorGlyphSupport, ColrSupport, DecorationRun, FallbackFontClass,
    Font, FontFaceInfo, FontFallbacks, FontFamilyId, FontFeatureTag, FontFeatures, FontId,
    FontMetrics, FontRun, FontStyle, FontWeight, GlyphId, GlyphRasterData, IndentAdjustment,
    InvalidFontFeatureTag, LineFragment, LineLayout, LineWrapper, LineWrapperHandle, MissingGlyph,
    MissingGlyphSink, PlacedLine, RenderGlyphParams, SUBPIXEL_VARIANTS_X, SUBPIXEL_VARIANTS_Y,
    ShapedGlyph, ShapedGlyphs, ShapedLine, ShapedLineCursor, ShapedRun, StrikethroughStyle,
    StrikethroughStyleRefinement, TextAlign, TextRun, TextSystem, TruncateFrom, UnderlineStyle,
    UnderlineStyleRefinement, VisualRow, WindowTextSystem, WrapAffinity, WrapBoundary, WrappedLine,
    WrappedLineLayout, font, font_name_with_fallbacks, font_name_with_fallbacks_shared,
    underline_y_offset,
};
pub use transformation::{Easing, TimedTransformation, Transformation, TransformationMatrix};
pub use util::{FutureExt, Timeout};
#[doc(hidden)]
pub use view::ViewElement;
pub use view::{AnyView, AnyWeakView, EmptyView, View};
#[cfg(debug_assertions)]
pub use window::DebugBelow;
pub use window::{
    A11ySubtreeBuilder, AnyWindowHandle, ArenaClearNeeded, DEFAULT_ADDITIONAL_WINDOW_SIZE,
    DEFAULT_WINDOW_SIZE, DismissEvent, DispatchEventResult, DispatchPhase, ElementId,
    FallbackPromptRenderer, FocusOutEvent, Focusable, Hitbox, HitboxBehavior, ManagedView,
    NativeView, PaintQuad, PendingInputStatus, PendingInputTimeoutStatus, Prompt, PromptHandle,
    PromptResponse, RenderablePromptHandle, TooltipId, Window, WindowControlArea, WindowHandle,
    WindowId, fallback_prompt_renderer, fill, outline, quad,
};

#[cfg(not(target_family = "wasm"))]
pub use pollster::block_on;

use std::{any::Any, future::Future};

mod seal {
    /// A mechanism for restricting implementations of a trait to only those in GPUI.
    /// See: <https://predr.ag/blog/definitive-guide-to-sealed-traits-in-rust/>
    pub trait Sealed {}
}

/// The context trait, allows the different contexts in GPUI to be used
/// interchangeably for certain operations.
pub trait AppContext {
    /// Create a new entity in the app context.
    #[expect(
        clippy::wrong_self_convention,
        reason = "`App::new` is an ubiquitous function for creating entities"
    )]
    fn new<T: 'static>(&mut self, build_entity: impl FnOnce(&mut Context<T>) -> T) -> Entity<T>;

    /// Reserve a slot for a entity to be inserted later.
    /// The returned [Reservation] allows you to obtain the [EntityId] for the future entity.
    fn reserve_entity<T: 'static>(&mut self) -> Reservation<T>;

    /// Insert a new entity in the app context based on a [Reservation] previously obtained from [`reserve_entity`].
    ///
    /// [`reserve_entity`]: Self::reserve_entity
    fn insert_entity<T: 'static>(
        &mut self,
        reservation: Reservation<T>,
        build_entity: impl FnOnce(&mut Context<T>) -> T,
    ) -> Entity<T>;

    /// Update a entity in the app context.
    #[track_caller]
    fn update_entity<T, R>(
        &mut self,
        handle: &Entity<T>,
        update: impl FnOnce(&mut T, &mut Context<T>) -> R,
    ) -> R
    where
        T: 'static;

    /// Update a entity in the app context.
    fn as_mut<'a, T>(&'a mut self, handle: &Entity<T>) -> GpuiBorrow<'a, T>
    where
        T: 'static;

    /// Read a entity from the app context.
    fn read_entity<T, R>(&self, handle: &Entity<T>, read: impl FnOnce(&T, &App) -> R) -> R
    where
        T: 'static;

    /// Update a window for the given handle.
    #[track_caller]
    fn update_window<T, F>(&mut self, window: AnyWindowHandle, f: F) -> Result<T>
    where
        F: FnOnce(AnyView, &mut Window, &mut App) -> T;

    /// Run `f` against the entity's *current* window — the most recently
    /// rendered window that referenced the entity. Returns `None` if the
    /// entity has no current window or that window is unavailable. See
    /// [`App::with_window`] for the underlying lookup.
    fn with_window<R>(
        &mut self,
        entity_id: EntityId,
        f: impl FnOnce(&mut Window, &mut App) -> R,
    ) -> Option<R>;

    /// Read a window off of the application context.
    fn read_window<T, R>(
        &self,
        window: &WindowHandle<T>,
        read: impl FnOnce(Entity<T>, &App) -> R,
    ) -> Result<R>
    where
        T: 'static;

    /// Spawn a future on a background thread
    fn background_spawn<R>(&self, future: impl Future<Output = R> + Send + 'static) -> Task<R>
    where
        R: Send + 'static;

    /// Read a global from this app context
    fn read_global<G, R>(&self, callback: impl FnOnce(&G, &App) -> R) -> R
    where
        G: Global;
}

/// Returned by [Context::reserve_entity] to later be passed to [Context::insert_entity].
/// Allows you to obtain the [EntityId] for a entity before it is created.
pub struct Reservation<T>(pub(crate) app::Slot<T>);

impl<T: 'static> Reservation<T> {
    /// Returns the [EntityId] that will be associated with the entity once it is inserted.
    pub fn entity_id(&self) -> EntityId {
        self.0.entity_id()
    }
}

/// This trait is used for the different visual contexts in GPUI that
/// require a window to be present.
pub trait VisualContext: AppContext {
    /// The result type for window operations.
    type Result<T>;

    /// Returns the handle of the window associated with this context.
    fn window_handle(&self) -> AnyWindowHandle;

    /// Update a view with the given callback
    fn update_window_entity<T: 'static, R>(
        &mut self,
        entity: &Entity<T>,
        update: impl FnOnce(&mut T, &mut Window, &mut Context<T>) -> R,
    ) -> Self::Result<R>;

    /// Create a new entity, with access to `Window`.
    fn new_window_entity<T: 'static>(
        &mut self,
        build_entity: impl FnOnce(&mut Window, &mut Context<T>) -> T,
    ) -> Self::Result<Entity<T>>;

    /// Replace the root view of a window with a new view.
    fn replace_root_view<V>(
        &mut self,
        build_view: impl FnOnce(&mut Window, &mut Context<V>) -> V,
    ) -> Self::Result<Entity<V>>
    where
        V: 'static + Render;

    /// Focus a entity in the window, if it implements the [`Focusable`] trait.
    fn focus<V>(&mut self, entity: &Entity<V>) -> Self::Result<()>
    where
        V: Focusable;
}

/// A trait for tying together the types of a GPUI entity and the events it can
/// emit.
pub trait EventEmitter<E: Any>: 'static {}

/// A helper trait for auto-implementing certain methods on contexts that
/// can be used interchangeably.
pub trait BorrowAppContext {
    /// Set a global value on the context.
    fn set_global<T: Global>(&mut self, global: T);
    /// Updates the global state of the given type.
    fn update_global<G, R>(&mut self, f: impl FnOnce(&mut G, &mut Self) -> R) -> R
    where
        G: Global;
    /// Updates the global state of the given type, creating a default if it didn't exist before.
    fn update_default_global<G, R>(&mut self, f: impl FnOnce(&mut G, &mut Self) -> R) -> R
    where
        G: Global + Default;
}

impl<C> BorrowAppContext for C
where
    C: std::borrow::BorrowMut<App>,
{
    fn set_global<G: Global>(&mut self, global: G) {
        self.borrow_mut().set_global(global)
    }

    #[track_caller]
    fn update_global<G, R>(&mut self, f: impl FnOnce(&mut G, &mut Self) -> R) -> R
    where
        G: Global,
    {
        let mut global = self.borrow_mut().lease_global::<G>();
        let result = f(&mut global, self);
        self.borrow_mut().end_global_lease(global);
        result
    }

    fn update_default_global<G, R>(&mut self, f: impl FnOnce(&mut G, &mut Self) -> R) -> R
    where
        G: Global + Default,
    {
        self.borrow_mut().default_global::<G>();
        self.update_global(f)
    }
}

/// Information about the GPU GPUI is running on.
#[derive(Default, Debug, serde::Serialize, serde::Deserialize, Clone)]
pub struct GpuSpecs {
    /// Whether the GPU is really a fake (like `llvmpipe`) running on the CPU.
    pub is_software_emulated: bool,
    /// The name of the device, as reported by Vulkan.
    pub device_name: String,
    /// The name of the driver, as reported by Vulkan.
    pub driver_name: String,
    /// Further information about the driver, as reported by Vulkan.
    pub driver_info: String,
}
