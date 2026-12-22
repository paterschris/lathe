//! Lists the screens that can be captured and streams their frames, for screen sharing.

#[cfg(target_os = "macos")]
mod macos;
#[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "windows"))]
mod scap_capture;
mod test;

use anyhow::Result;
use futures::channel::oneshot;
use gpui::{App, DevicePixels, ForegroundExecutor, SharedString, Size};
use std::rc::Rc;

pub use test::{TestScreenCaptureSource, TestScreenCaptureStream, set_test_sources};

/// What kind of on-screen content a [`ScreenCaptureSource`] represents.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SourceKind {
    /// An entire physical or virtual display.
    Display,
    /// A single application window.
    Window {
        /// The owning application's display name when available
        /// (e.g. "Lathe", "Google Chrome"). Used by picker UIs to
        /// group windows by app.
        app_name: Option<SharedString>,
        /// True if this window belongs to the same process that is
        /// enumerating sources. Picker UIs can surface these first so
        /// users can easily share their own app's window.
        is_own_app: bool,
    },
}

impl SourceKind {
    /// Returns true if this source represents a display.
    pub fn is_display(&self) -> bool {
        matches!(self, SourceKind::Display)
    }

    /// Returns true if this source represents a window.
    pub fn is_window(&self) -> bool {
        matches!(self, SourceKind::Window { .. })
    }
}

/// Metadata for a given [`ScreenCaptureSource`].
#[derive(Clone)]
pub struct SourceMetadata {
    /// Opaque identifier of this screen.
    pub id: u64,
    /// Human-readable label for this source.
    pub label: Option<SharedString>,
    /// Whether this source is the main display. Only meaningful when
    /// `kind` is [`SourceKind::Display`].
    pub is_main: Option<bool>,
    /// Video resolution of this source.
    pub resolution: Size<DevicePixels>,
    /// What kind of source this is. Used to distinguish displays from
    /// individual application windows in picker UI.
    pub kind: SourceKind,
}

/// A source of on-screen video content that can be captured.
pub trait ScreenCaptureSource {
    fn metadata(&self) -> Result<SourceMetadata>;

    /// Starts capturing video from this source, calling `frame_callback` with each frame.
    fn stream(
        &self,
        foreground_executor: &ForegroundExecutor,
        frame_callback: Box<dyn Fn(ScreenCaptureFrame) + Send>,
    ) -> oneshot::Receiver<Result<Box<dyn ScreenCaptureStream>>>;
}

/// A video stream captured from a screen. Capture stops when it is dropped.
pub trait ScreenCaptureStream {
    fn metadata(&self) -> Result<SourceMetadata>;
}

#[cfg(target_os = "macos")]
pub type PlatformScreenCaptureFrame =
    objc2_core_foundation::CFRetained<objc2_core_video::CVImageBuffer>;
#[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "windows"))]
pub type PlatformScreenCaptureFrame = scap::frame::Frame;
#[cfg(not(any(
    target_os = "macos",
    target_os = "linux",
    target_os = "freebsd",
    target_os = "windows"
)))]
pub type PlatformScreenCaptureFrame = ();

/// A frame of video captured from a screen.
pub struct ScreenCaptureFrame(pub PlatformScreenCaptureFrame);

/// Returns whether [`sources`] may return screens on this system.
pub fn is_supported(cx: &App) -> bool {
    if cx.is_test() {
        return true;
    }
    #[cfg(target_os = "macos")]
    return macos::is_supported();
    #[cfg(target_os = "windows")]
    return true;
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    return matches!(cx.compositor_name(), "X11" | "Wayland");
    #[cfg(not(any(
        target_os = "macos",
        target_os = "linux",
        target_os = "freebsd",
        target_os = "windows"
    )))]
    return false;
}

/// Lists the screens that can be captured.
///
/// On Wayland this returns an error: screens are picked through the desktop portal when sharing
/// starts instead.
pub fn sources(cx: &App) -> oneshot::Receiver<Result<Vec<Rc<dyn ScreenCaptureSource>>>> {
    if cx.is_test() {
        return test::sources(cx);
    }
    #[cfg(target_os = "macos")]
    return macos::sources(cx);
    #[cfg(target_os = "windows")]
    return scap_capture::sources(cx.foreground_executor());
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    return match cx.compositor_name() {
        "X11" => scap_capture::sources(cx.foreground_executor()),
        "Wayland" => failed_sources(anyhow::anyhow!(
            "Wayland screen capture not yet implemented."
        )),
        _ => failed_sources(anyhow::anyhow!(
            "screen capture is not supported without a display server"
        )),
    };
    #[cfg(not(any(
        target_os = "macos",
        target_os = "linux",
        target_os = "freebsd",
        target_os = "windows"
    )))]
    return failed_sources(anyhow::anyhow!(
        "screen capture is not supported on this platform"
    ));
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn failed_sources(
    error: anyhow::Error,
) -> oneshot::Receiver<Result<Vec<Rc<dyn ScreenCaptureSource>>>> {
    let (tx, rx) = oneshot::channel();
    tx.send(Err(error)).ok();
    rx
}
