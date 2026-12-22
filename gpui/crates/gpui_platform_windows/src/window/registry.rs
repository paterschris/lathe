use std::{
    cell::RefCell,
    rc::{Rc, Weak},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use gpui::{FrameRequestSource, PlatformFrameSignal};
use gpui_util::ResultExt;
use parking_lot::RwLock;
use smallvec::SmallVec;
use windows::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    Graphics::Gdi::{RDW_INVALIDATE, RedrawWindow},
    UI::WindowsAndMessaging::PostMessageW,
};

use crate::messages::WM_GPUI_PRESENTABILITY_CHANGED;
use crate::window::{WindowsWindowInner, is_window_presentable};
use crate::wrapper::SafeHwnd;

/// Keeps UI and vsync entries in registration order. Only the UI thread
/// can resolve a registered HWND to its Rust window.
pub(crate) struct WindowRegistry {
    windows: RefCell<SmallVec<[(HWND, Weak<WindowsWindowInner>); 4]>>,
    vsync: Arc<VsyncWindows>,
}

impl WindowRegistry {
    pub(crate) fn new(validation_number: usize) -> Rc<Self> {
        Rc::new(Self {
            windows: RefCell::default(),
            vsync: Arc::new(VsyncWindows {
                windows: RwLock::default(),
                validation_number,
            }),
        })
    }

    pub(super) fn register(&self, window: &Rc<WindowsWindowInner>) -> anyhow::Result<()> {
        // Native placement can deliver WM_DESTROY before the window is registered.
        anyhow::ensure!(!window.destroyed.get(), "window destroyed during creation");
        let hwnd = window.hwnd;
        let mut windows = self.windows.borrow_mut();
        let mut vsync = self.vsync.windows.write();
        debug_assert_eq!(windows.len(), vsync.len());
        debug_assert!(!windows.iter().any(|(handle, _)| *handle == hwnd));
        windows.push((hwnd, Rc::downgrade(window)));
        vsync.push(VsyncWindow {
            handle: hwnd.into(),
            frame_signal: window.state.frame_signal.clone(),
            presentable: AtomicBool::new(false),
        });
        Ok(())
    }

    pub(super) fn remove(&self, hwnd: HWND) {
        let mut windows = self.windows.borrow_mut();
        let Some(index) = windows.iter().position(|(handle, _)| *handle == hwnd) else {
            return;
        };
        let mut vsync = self.vsync.windows.write();
        debug_assert_eq!(windows.len(), vsync.len());
        debug_assert_eq!(vsync[index].handle.as_raw(), hwnd);
        windows.remove(index);
        vsync.remove(index);
    }

    pub(crate) fn get(&self, hwnd: HWND) -> Option<Rc<WindowsWindowInner>> {
        self.windows
            .borrow()
            .iter()
            .find(|(handle, _)| *handle == hwnd)
            .and_then(|(_, window)| window.upgrade())
    }

    /// Dispatch can re-enter teardown. Release the borrow before the first
    /// callback and skip HWNDs destroyed and possibly reused since the snapshot.
    #[cfg(any(feature = "d3d11", test))]
    pub(crate) fn for_each_live_window(&self, mut visit: impl FnMut(HWND)) {
        let windows: SmallVec<[_; 4]> = self
            .windows
            .borrow()
            .iter()
            .filter_map(|(_, window)| window.upgrade())
            .collect();
        for window in windows {
            if !window.destroyed.get() {
                visit(window.hwnd);
            }
        }
    }

    pub(crate) fn vsync_windows(&self) -> std::sync::Weak<VsyncWindows> {
        Arc::downgrade(&self.vsync)
    }
}

/// The vsync thread holds a read lock while using HWNDs. Removing a window
/// waits for that use to finish before the UI thread can destroy the HWND.
pub(crate) struct VsyncWindows {
    windows: RwLock<SmallVec<[VsyncWindow; 4]>>,
    validation_number: usize,
}

struct VsyncWindow {
    handle: SafeHwnd,
    frame_signal: Arc<PlatformFrameSignal>,
    presentable: AtomicBool,
}

impl VsyncWindows {
    #[cfg(test)]
    pub(crate) fn contains(&self, hwnd: HWND) -> bool {
        self.windows
            .read()
            .iter()
            .any(|window| window.handle.as_raw() == hwnd)
    }

    pub(crate) fn request_frames(
        &self,
        signal_at: Option<gpui_scheduler::Instant>,
        signal_source: FrameRequestSource,
    ) {
        for window in self.windows.read().iter() {
            let hwnd = window.handle.as_raw();
            let presentable = is_window_presentable(hwnd);
            if window.presentable.swap(presentable, Ordering::Relaxed) != presentable {
                // SAFETY: The read lock keeps the HWND registered. The message carries no pointers.
                unsafe {
                    PostMessageW(
                        Some(hwnd),
                        WM_GPUI_PRESENTABILITY_CHANGED,
                        WPARAM(self.validation_number),
                        LPARAM(0),
                    )
                }
                .log_err();
            }
            if !presentable {
                window.frame_signal.take();
                continue;
            }
            if let Some(signal_at) = signal_at {
                window.frame_signal.record(signal_at, signal_source);
            }
            // SAFETY: The HWND remains registered and invalidation does not force synchronous paint.
            unsafe { RedrawWindow(Some(hwnd), None, None, RDW_INVALIDATE) }
                .ok()
                .log_err();
        }
    }
}
