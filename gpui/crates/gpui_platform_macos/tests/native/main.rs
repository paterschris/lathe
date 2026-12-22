//! Native AppKit tests. Import `crate::test` instead of using libtest's `#[test]`.
//! Cases can be sync or async and optionally take `&mut AsyncApp`.

#[cfg(target_os = "macos")]
use gpui_macros::macos_test as test;
#[cfg(target_os = "macos")]
use runner::NativeTest;

#[cfg(target_os = "macos")]
mod window;

fn main() {
    #[cfg(target_os = "macos")]
    runner::run();
}

#[cfg(target_os = "macos")]
mod runner {
    use std::{panic, rc::Rc, sync::mpsc, time::Duration};

    use futures::{FutureExt, StreamExt, channel::mpsc::unbounded, future::LocalBoxFuture};
    use gpui::{Application, AsyncApp, WindowingRequest};
    use gpui_platform_macos::MacPlatform;
    use libtest_mimic::{Arguments, Trial};

    pub(crate) struct NativeTest {
        pub name: &'static str,
        pub run: fn(&mut AsyncApp) -> LocalBoxFuture<'_, ()>,
    }

    inventory::collect!(NativeTest);

    pub(crate) fn run() {
        let mut args = Arguments::from_args();
        args.test_threads = Some(1);
        let (send, mut cases) = unbounded();
        let trials = inventory::iter::<NativeTest>
            .into_iter()
            .map(|case| {
                let send = send.clone();
                Trial::test(case.name, move || {
                    let (reply, result) = mpsc::channel();
                    send.unbounded_send((case, reply)).unwrap();
                    match result.recv_timeout(Duration::from_secs(30)) {
                        Ok(Ok(())) => Ok(()),
                        Ok(Err(payload)) => panic::resume_unwind(payload),
                        Err(error) => {
                            // AppKit may be wedged. Don't queue more cases behind this one.
                            eprintln!("{}: waiting for AppKit: {error}", case.name);
                            std::process::exit(1);
                        }
                    }
                })
            })
            .collect::<Vec<_>>();

        // nextest discovers tests without needing a WindowServer connection.
        if args.list || trials.iter().all(|trial| args.is_filtered_out(trial)) {
            libtest_mimic::run(&args, trials).exit();
        }

        // The synchronous runner waits off-thread so AppKit can keep dispatching
        // events on main, including while a test awaits a native callback.
        // Headless windowing means no Dock icon, not a headless MacPlatform.
        let app = Application::with_platform(Rc::new(MacPlatform::new(false)))
            .with_windowing(WindowingRequest::Headless);
        app.background_executor()
            .dedicated()
            .name("native-test-runner")
            .spawn(move |_| async move { libtest_mimic::run(&args, trials).exit() })
            .detach();
        app.run(move |cx| {
            cx.spawn(async move |cx| {
                while let Some((case, reply)) = cases.next().await {
                    let result = panic::AssertUnwindSafe((case.run)(cx)).catch_unwind().await;
                    for handle in cx.update(|cx| cx.windows()) {
                        // A panic inside WindowHandle::update can leave the window
                        // unavailable. Don't mask the original assertion failure.
                        let _ = handle.update(cx, |_, window, _| window.remove_window());
                    }
                    let _ = reply.send(result);
                }
            })
            .detach();
        });
        panic!("AppKit exited before the test runner finished");
    }
}
