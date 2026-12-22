#![cfg(all(target_os = "windows", not(feature = "d3d11")))]

use std::{cell::RefCell, rc::Rc};

use anyhow::Context as _;
use gpui::{AppContext, Application, Empty, GraphicalEnvironment, WindowOptions, WindowingRequest};
use gpui_platform_windows::WindowsPlatform;
use windows::Win32::UI::WindowsAndMessaging::PostQuitMessage;

#[test]
fn test_platform_runs_headless_without_d3d11() -> anyhow::Result<()> {
    let error = WindowsPlatform::new(false)
        .err()
        .context("non-headless construction should fail without d3d11")?;
    assert_eq!(
        error.to_string(),
        "Windows windowing requires the `d3d11` feature"
    );
    let platform = Rc::new(WindowsPlatform::new(true)?);
    let environment = GraphicalEnvironment::detect();
    let outcome = Rc::new(RefCell::new(None));
    Application::with_platform(platform).run({
        let outcome = outcome.clone();
        move |cx| {
            let headless = cx.graphical_environment().is_none();
            let windowing = cx.request_windowing(WindowingRequest::Windowed(environment));
            let window = cx.open_window(WindowOptions::default(), |_, cx| cx.new(|_| Empty));
            cx.foreground_executor()
                .spawn(async move {
                    let windowing = windowing.await;
                    let window = window.await;
                    *outcome.borrow_mut() = Some((headless, windowing, window));
                    // SAFETY: This is the test's own UI thread.
                    unsafe { PostQuitMessage(0) };
                })
                .detach();
        }
    });

    let (headless, windowing, window) = outcome.take().context("launch task did not run")?;
    assert!(headless);
    assert_eq!(
        windowing.expect_err("windowing should fail").to_string(),
        "a platform created headless can't switch windowing modes",
    );
    assert_eq!(
        window
            .expect_err("opening a window should fail")
            .to_string(),
        "cannot open windows while headless",
    );
    Ok(())
}
