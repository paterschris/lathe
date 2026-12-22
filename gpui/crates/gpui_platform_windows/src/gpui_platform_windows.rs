#![cfg(target_os = "windows")]

mod clipboard;
mod destination_list;
mod dialog;
mod direct_write;
mod dispatcher;
mod display;
mod graphics;
mod keyboard;
mod messages;
mod platform;
mod system_notifications;
mod system_settings;
mod util;
mod vsync;
mod wic;
mod window;
mod wrapper;

pub use platform::WindowsPlatform;

// `cfg(test)` here doesn't build `gpui_renderer_d3d11`'s headless renderer; only its features do.
#[cfg(all(feature = "d3d11", feature = "headless-renderer"))]
pub use gpui_renderer_d3d11::D3D11HeadlessRenderer;

/// Returns a new DirectWrite text system, without a [`WindowsPlatform`].
///
/// A headless [`WindowsPlatform`] shapes no text, so code that needs real text shaping without a
/// window, such as tests and benchmarks, builds the text system directly.
pub fn text_system() -> anyhow::Result<std::sync::Arc<dyn gpui::PlatformTextSystem>> {
    Ok(std::sync::Arc::new(
        direct_write::DirectWriteTextSystem::new()?,
    ))
}
