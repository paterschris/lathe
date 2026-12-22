use crate::test;
use futures::channel::oneshot;
use gpui::{AppContext, AsyncApp, EmptyView, WindowOptions, px, size};
use objc2::MainThreadMarker;
use objc2_app_kit::NSApplication;

#[test]
fn runs_on_appkit_main_thread() {
    let main = MainThreadMarker::new().expect("native tests must run on the main thread");
    assert!(NSApplication::sharedApplication(main).isRunning());
}

fn hidden_window() -> WindowOptions {
    WindowOptions {
        show: false,
        focus: false,
        ..Default::default()
    }
}

#[test]
async fn window_title_round_trip(cx: &mut AsyncApp) {
    let handle = cx
        .open_window(hidden_window(), |_, cx| cx.new(|_| EmptyView))
        .await
        .unwrap();
    let title = handle
        .update(cx, |_, window, _| {
            window.set_window_title("GPUI – native");
            window.window_title()
        })
        .unwrap();
    assert_eq!(title, "GPUI – native");
}

#[test]
async fn resize_updates_viewport(cx: &mut AsyncApp) {
    let (send, resized) = oneshot::channel();
    let handle = cx
        .open_window(hidden_window(), move |window, cx| {
            cx.new(|cx| {
                let mut send = Some(send);
                let initial = window.viewport_size();
                cx.observe_window_bounds(window, move |_, window, _| {
                    if window.viewport_size() != initial
                        && let Some(send) = send.take()
                    {
                        let _ = send.send(window.viewport_size());
                    }
                })
                .detach();
                EmptyView
            })
        })
        .await
        .unwrap();
    let requested = size(px(480.), px(320.));
    handle
        .update(cx, |_, window, _| window.resize(requested))
        .unwrap();
    assert_eq!(resized.await.unwrap(), requested);
}
