use std::rc::Rc;

use anyhow::Context as _;
use gpui_util::ResultExt;
use windows::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::SystemServices::*,
        UI::{
            Controls::*,
            HiDpi::*,
            Input::{Ime::*, KeyboardAndMouse::*},
            WindowsAndMessaging::*,
        },
    },
    core::{Owned, PCWSTR, w},
};

use crate::display::WindowsDisplay;
#[cfg(feature = "d3d11")]
use crate::graphics::GraphicsSession;
use crate::keyboard::{current_capslock, current_modifiers, parse_normal_key};
#[cfg(feature = "d3d11")]
use crate::messages::WM_GPUI_GPU_DEVICE_LOST;
use crate::messages::{
    WM_GPUI_FORCE_UPDATE_WINDOW, WM_GPUI_KEYBOARD_LAYOUT_CHANGED, WM_GPUI_PRESENTABILITY_CHANGED,
    WM_GPUI_SHOW_WINDOW_MENU, WM_GPUI_START_EXTERNAL_DRAG,
};
use crate::util::{HiLoWord, configure_dwm_dark_mode, logical_point, system_appearance};
use crate::window::{
    CaptionButton, CaptionButtonPress, WindowsWindowInner, WindowsWindowState,
    is_window_presentable, start_file_drag,
};
use gpui::*;

const SIZE_MOVE_LOOP_TIMER_ID: usize = 1;

impl WindowsWindowInner {
    pub(super) fn handle_msg(
        self: &Rc<Self>,
        handle: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let handled = match msg {
            // `DefWindowProc` answers `MA_NOACTIVATE` for a left click on `HTCAPTION`.
            // The activation is only triggered when `DefWindowProc` handles the following `WM_NCLBUTTONDOWN`.
            // The GPUI event is dispatched in between, so a click handler runs while `active_window` is still
            // whichever window was active before the click. If that handler consumes the
            // press, `DefWindowProc` never sees it, so the window is never activated at all.
            // So, let's eagerly activate the window.
            WM_MOUSEACTIVATE => Some(MA_ACTIVATE as isize),
            WM_ACTIVATE => self.handle_activate_msg(wparam),
            WM_CREATE => self.handle_create_msg(handle),
            WM_MOVE => self.handle_move_msg(handle),
            WM_SIZE => self.handle_size_msg(wparam),
            WM_GETMINMAXINFO => self.handle_get_min_max_info_msg(lparam),
            WM_ENTERSIZEMOVE | WM_ENTERMENULOOP => self.handle_size_move_loop(handle),
            WM_EXITSIZEMOVE | WM_EXITMENULOOP => self.handle_size_move_loop_exit(handle),
            WM_TIMER => self.handle_timer_msg(handle, wparam),
            WM_NCCALCSIZE => self.handle_calc_client_size(handle, wparam, lparam),
            WM_DPICHANGED => self.handle_dpi_changed_msg(handle, wparam, lparam),
            WM_DISPLAYCHANGE => self.handle_display_change_msg(handle),
            WM_NCHITTEST => self.hit_test(
                handle,
                POINT {
                    x: lparam.signed_loword().into(),
                    y: lparam.signed_hiword().into(),
                },
            ),
            WM_THEMECHANGED => self.handle_theme_changed_msg(),
            WM_CAPTURECHANGED => self.handle_capture_changed_msg(handle, lparam),
            WM_PAINT => self.handle_paint_msg(handle),
            WM_CLOSE => self.handle_close_msg(),
            WM_DESTROY => self.handle_destroy_msg(),
            WM_MOUSEMOVE => self.handle_mouse_move_msg(handle, lparam, wparam),
            WM_MOUSELEAVE | WM_NCMOUSELEAVE => self.handle_mouse_leave_msg(handle),
            WM_NCMOUSEMOVE => self.handle_nc_mouse_move_msg(handle, lparam),
            // Treat double click as a second single click, since we track the double clicks ourselves.
            // If you don't interact with any elements, this will fall through to the windows default
            // behavior of toggling whether the window is maximized.
            WM_NCLBUTTONDBLCLK | WM_NCLBUTTONDOWN => {
                self.handle_nc_mouse_down_msg(handle, MouseButton::Left, wparam, lparam)
            }
            WM_NCRBUTTONDOWN => {
                self.handle_nc_mouse_down_msg(handle, MouseButton::Right, wparam, lparam)
            }
            WM_NCMBUTTONDOWN => {
                self.handle_nc_mouse_down_msg(handle, MouseButton::Middle, wparam, lparam)
            }
            WM_NCLBUTTONUP => {
                self.handle_nc_mouse_up_msg(handle, MouseButton::Left, wparam, lparam)
            }
            WM_NCRBUTTONUP => {
                self.handle_nc_mouse_up_msg(handle, MouseButton::Right, wparam, lparam)
            }
            WM_NCMBUTTONUP => {
                self.handle_nc_mouse_up_msg(handle, MouseButton::Middle, wparam, lparam)
            }
            WM_LBUTTONDOWN => self.handle_mouse_down_msg(handle, MouseButton::Left, lparam),
            WM_RBUTTONDOWN => self.handle_mouse_down_msg(handle, MouseButton::Right, lparam),
            WM_MBUTTONDOWN => self.handle_mouse_down_msg(handle, MouseButton::Middle, lparam),
            WM_XBUTTONDOWN => {
                self.handle_xbutton_msg(handle, wparam, lparam, Self::handle_mouse_down_msg)
            }
            WM_LBUTTONUP => self.handle_mouse_up_msg(handle, MouseButton::Left, lparam),
            WM_RBUTTONUP => self.handle_mouse_up_msg(handle, MouseButton::Right, lparam),
            WM_MBUTTONUP => self.handle_mouse_up_msg(handle, MouseButton::Middle, lparam),
            WM_XBUTTONUP => {
                self.handle_xbutton_msg(handle, wparam, lparam, Self::handle_mouse_up_msg)
            }
            WM_MOUSEWHEEL => self.handle_mouse_wheel_msg(handle, wparam, lparam),
            WM_MOUSEHWHEEL => self.handle_mouse_horizontal_wheel_msg(handle, wparam, lparam),
            WM_SYSKEYUP => self.handle_syskeyup_msg(wparam, lparam),
            WM_KEYUP => self.handle_keyup_msg(wparam, lparam),
            WM_CHAR => self.handle_char_msg(wparam),
            WM_PASTE => self.handle_paste_msg(),
            WM_IME_STARTCOMPOSITION => self.handle_ime_position(handle),
            WM_IME_COMPOSITION => self.handle_ime_composition(handle, lparam),
            WM_SETCURSOR => self.handle_set_cursor(lparam),
            WM_SETTINGCHANGE => self.handle_system_settings_changed(handle, wparam, lparam),
            WM_INPUTLANGCHANGE => self.handle_input_language_changed(),
            WM_SHOWWINDOW => self.handle_window_visibility_changed(handle, wparam),
            DM_POINTERHITTEST => self.handle_dm_pointer_hit_test(wparam),
            WM_GETOBJECT => self.handle_wm_getobject(wparam, lparam),
            WM_GPUI_PRESENTABILITY_CHANGED => self.handle_presentability_changed(wparam),
            WM_GPUI_FORCE_UPDATE_WINDOW
            | WM_GPUI_SHOW_WINDOW_MENU
            | WM_GPUI_START_EXTERNAL_DRAG => self.handle_gpui_events(handle, msg, wparam, lparam),
            #[cfg(feature = "d3d11")]
            WM_GPUI_GPU_DEVICE_LOST => self.handle_gpui_events(handle, msg, wparam, lparam),
            _ => None,
        };
        if let Some(n) = handled {
            LRESULT(n)
        } else {
            unsafe { DefWindowProcW(handle, msg, wparam, lparam) }
        }
    }

    fn handle_move_msg(self: &Rc<Self>, handle: HWND) -> Option<isize> {
        self.state.sync_geometry();
        // WM_MOVE can precede WM_SIZE, so the previous client size can't locate the new window.
        // SAFETY: This is the live HWND receiving WM_MOVE.
        let monitor = unsafe { MonitorFromWindow(handle, MONITOR_DEFAULTTONULL) };
        if !monitor.is_invalid() && self.state.display.get().handle != monitor {
            self.set_display(WindowsDisplay::new(
                WindowsDisplay::display_id_for_monitor(monitor),
            )?);
        }
        self.state.notify_moved();
        Some(0)
    }

    fn handle_get_min_max_info_msg(&self, lparam: LPARAM) -> Option<isize> {
        let min_size = self.state.min_size?;
        let scale_factor = self.state.scale_factor.get();
        let boarder_offset = &self.state.border_offset;

        unsafe {
            let minmax_info = &mut *(lparam.0 as *mut MINMAXINFO);
            minmax_info.ptMinTrackSize.x = min_size.width.scale(scale_factor).as_f32() as i32
                + boarder_offset.width_offset.get();
            minmax_info.ptMinTrackSize.y = min_size.height.scale(scale_factor).as_f32() as i32
                + boarder_offset.height_offset.get();
        }
        Some(0)
    }

    fn handle_size_msg(self: &Rc<Self>, wparam: WPARAM) -> Option<isize> {
        // Minimizing and restoring both arrive as `WM_SIZE`; the deferred report
        // reads `IsIconic` at delivery, so one call covers both directions.
        self.report_visibility();

        // Don't resize the renderer when the window is minimized, but record that it was minimized so
        // that on restore the swap chain can be recreated via `update_drawable_size_even_if_unchanged`.
        if wparam.0 == SIZE_MINIMIZED as usize {
            self.state
                .restore_from_minimized
                .set(self.state.callbacks.request_frame.take());
            return Some(0);
        }

        let restore = self.state.restore_from_minimized.take();
        let should_resize_renderer = restore.is_none();
        if let Some(restore_from_minimized) = restore {
            self.state
                .callbacks
                .request_frame
                .set(Some(restore_from_minimized));
        }

        self.handle_size_change(should_resize_renderer);
        Some(0)
    }

    fn handle_size_change(&self, should_resize_renderer: bool) {
        let Some(device_size) = self.state.sync_geometry() else {
            return;
        };
        if should_resize_renderer {
            self.state.renderer.borrow_mut().resize(device_size);
        }
        if let Some(mut callback) = self.state.callbacks.resize.take() {
            callback(self.state.content_size(), self.state.scale_factor.get());
            self.state.callbacks.resize.set(Some(callback));
        }
    }

    fn handle_size_move_loop(&self, handle: HWND) -> Option<isize> {
        unsafe {
            let ret = SetTimer(
                Some(handle),
                SIZE_MOVE_LOOP_TIMER_ID,
                USER_TIMER_MINIMUM,
                None,
            );
            if ret == 0 {
                log::error!(
                    "unable to create timer: {}",
                    std::io::Error::last_os_error()
                );
            }
        }
        None
    }

    fn handle_size_move_loop_exit(&self, handle: HWND) -> Option<isize> {
        unsafe {
            KillTimer(Some(handle), SIZE_MOVE_LOOP_TIMER_ID).log_err();
        }
        None
    }

    fn handle_timer_msg(&self, handle: HWND, wparam: WPARAM) -> Option<isize> {
        if wparam.0 == SIZE_MOVE_LOOP_TIMER_ID {
            if let Some(platform) = self.resources.platform.upgrade() {
                platform.drain_during_resize();
            }
            self.handle_paint_msg(handle)
        } else {
            None
        }
    }

    fn handle_paint_msg(&self, handle: HWND) -> Option<isize> {
        self.draw_window(handle, false)
    }

    fn handle_close_msg(&self) -> Option<isize> {
        if let Some(mut callback) = self.state.callbacks.should_close.take() {
            let should_close = callback();
            self.state.callbacks.should_close.set(Some(callback));
            if !should_close {
                return Some(0);
            }
        }

        // DefWindowProcW would destroy the HWND before GPUI processes the close.
        // Leave native destruction to WindowsWindow::drop.
        if let Some(callback) = self.state.callbacks.close.take() {
            callback();
        }
        Some(0)
    }

    fn handle_destroy_msg(&self) -> Option<isize> {
        self.destroyed.set(true);
        // Windows also destroys owned windows when their owner is destroyed.
        self.unregister();
        let callback = { self.state.callbacks.close.take() };
        // Re-enable parent window if this was a modal dialog
        if let Some(parent_hwnd) = self.parent_hwnd {
            unsafe {
                let _ = EnableWindow(parent_hwnd, true);
                let _ = SetForegroundWindow(parent_hwnd);
            }
        }

        if let Some(callback) = callback {
            callback();
        }
        Some(0)
    }

    fn handle_mouse_move_msg(&self, handle: HWND, lparam: LPARAM, wparam: WPARAM) -> Option<isize> {
        self.start_tracking_mouse(handle, TME_LEAVE);

        let x = lparam.signed_loword() as f32;
        let y = lparam.signed_hiword() as f32;
        let scale_factor = self.state.scale_factor.get();
        let new_position = logical_point(x, y, scale_factor);

        let pressed_button = match MODIFIERKEYS_FLAGS(wparam.loword() as u32) {
            flags if flags.contains(MK_LBUTTON) => Some(MouseButton::Left),
            flags if flags.contains(MK_RBUTTON) => Some(MouseButton::Right),
            flags if flags.contains(MK_MBUTTON) => Some(MouseButton::Middle),
            flags if flags.contains(MK_XBUTTON1) => {
                Some(MouseButton::Navigate(NavigationDirection::Back))
            }
            flags if flags.contains(MK_XBUTTON2) => {
                Some(MouseButton::Navigate(NavigationDirection::Forward))
            }
            _ => None,
        };

        // Suppress synthetic WM_MOUSEMOVE events that Windows fires when a window
        // repaints under the cursor (e.g. command palette opening). These are not
        // real mouse movements and should not move the editor cursor or clobber
        // selections. A real move always has a different position OR a button held.
        if pressed_button.is_none() && new_position == self.state.mouse_position.get() {
            return Some(1);
        }
        self.restore_cursor_after_hide();
        self.state.mouse_position.set(new_position);

        let Some(mut func) = self.state.callbacks.input.take() else {
            return Some(1);
        };

        let input = PlatformInput::MouseMove(MouseMoveEvent {
            position: new_position,
            pressed_button,
            modifiers: current_modifiers(),
        });
        let handled = !func(input).propagate;
        self.state.callbacks.input.set(Some(func));
        if handled { Some(0) } else { Some(1) }
    }

    fn handle_mouse_leave_msg(&self, handle: HWND) -> Option<isize> {
        self.state.mouse_tracking.set(false);
        // WM_MOUSELEAVE is sent when the mouse moves between the client and non-client area.
        // GPUI handles input in both, so it shouldn't count as leaving the window.
        let mut cursor = POINT::default();
        if unsafe { GetCursorPos(&mut cursor) }.is_ok()
            && unsafe { WindowFromPoint(cursor) } == handle
        {
            return Some(0);
        }
        self.state.hovered.set(false);
        // The next window's `WM_SETCURSOR` picks its own cursor, so we just clear
        // the flag for tight `is_cursor_visible()` semantics.
        if let Some(platform) = self.resources.platform.upgrade() {
            platform.restore_cursor_visibility();
        }
        if let Some(mut callback) = self.state.callbacks.hovered_status_change.take() {
            callback(false);
            self.state
                .callbacks
                .hovered_status_change
                .set(Some(callback));
        }
        if let Some(mut func) = self.state.callbacks.input.take() {
            func(PlatformInput::MouseExited(MouseExitEvent {
                position: self.state.mouse_position.get(),
                pressed_button: None,
                modifiers: current_modifiers(),
            }));
            self.state.callbacks.input.set(Some(func));
        }

        Some(0)
    }

    fn handle_syskeyup_msg(&self, wparam: WPARAM, lparam: LPARAM) -> Option<isize> {
        let input = handle_key_event(wparam, lparam, &self.state, |keystroke, _| {
            PlatformInput::KeyUp(KeyUpEvent { keystroke })
        })?;
        let mut func = self.state.callbacks.input.take()?;

        func(input);
        self.state.callbacks.input.set(Some(func));

        // Always return 0 to indicate that the message was handled, so we could properly handle `ModifiersChanged` event.
        Some(0)
    }

    // It's a known bug that you can't trigger `ctrl-shift-0`. See:
    // https://superuser.com/questions/1455762/ctrl-shift-number-key-combination-has-stopped-working-for-a-few-numbers
    pub(crate) fn handle_keydown_msg(&self, wparam: WPARAM, lparam: LPARAM) -> Option<isize> {
        let Some(input) = handle_key_event(
            wparam,
            lparam,
            &self.state,
            |keystroke, prefer_character_input| {
                PlatformInput::KeyDown(KeyDownEvent {
                    keystroke,
                    is_held: lparam.0 & (0x1 << 30) > 0,
                    prefer_character_input,
                })
            },
        ) else {
            return Some(1);
        };

        let Some(mut func) = self.state.callbacks.input.take() else {
            return Some(1);
        };

        let handled = !func(input).propagate;

        self.state.callbacks.input.set(Some(func));

        if handled { Some(0) } else { Some(1) }
    }

    fn handle_keyup_msg(&self, wparam: WPARAM, lparam: LPARAM) -> Option<isize> {
        let Some(input) = handle_key_event(wparam, lparam, &self.state, |keystroke, _| {
            PlatformInput::KeyUp(KeyUpEvent { keystroke })
        }) else {
            return Some(1);
        };

        let Some(mut func) = self.state.callbacks.input.take() else {
            return Some(1);
        };

        let handled = !func(input).propagate;
        self.state.callbacks.input.set(Some(func));

        if handled { Some(0) } else { Some(1) }
    }

    fn handle_char_msg(&self, wparam: WPARAM) -> Option<isize> {
        let input = self.parse_char_message(wparam)?;
        self.with_input_handler(|input_handler| {
            input_handler.replace_text_in_range(None, &input);
        });

        Some(0)
    }

    fn handle_paste_msg(self: &Rc<Self>) -> Option<isize> {
        let focus_id = self.with_input_handler(|handler| handler.focus_id())??;
        let item = self.resources.platform.upgrade()?.read_from_clipboard()?;

        // WM_PASTE can be sent while App is mutably borrowed, so defer both the query and the edit
        // and check that the original field still has focus before pasting.
        let this = Rc::downgrade(self);
        self.resources
            .executor
            .spawn(async move {
                let Some(this) = this.upgrade() else { return };
                this.with_input_handler(|handler| {
                    if handler.focus_id() == Some(focus_id)
                        && handler.query_accepts_focused_text_input()
                    {
                        handler.paste(item);
                    }
                });
            })
            .detach();
        Some(0)
    }

    fn handle_mouse_down_msg(
        &self,
        handle: HWND,
        button: MouseButton,
        lparam: LPARAM,
    ) -> Option<isize> {
        self.state.pending_caption_cancel.set(None);
        // SAFETY: The receiving HWND belongs to this UI thread.
        unsafe { SetCapture(handle) };

        let Some(mut func) = self.state.callbacks.input.take() else {
            return Some(1);
        };
        let x = lparam.signed_loword();
        let y = lparam.signed_hiword();
        let physical_point = point(DevicePixels(x as i32), DevicePixels(y as i32));
        let click_count = self.state.click_state.update(button, physical_point);
        let scale_factor = self.state.scale_factor.get();

        let input = PlatformInput::MouseDown(MouseDownEvent {
            button,
            position: logical_point(x as f32, y as f32, scale_factor),
            modifiers: current_modifiers(),
            click_count,
            first_mouse: false,
        });
        let handled = !func(input).propagate;
        self.state.callbacks.input.set(Some(func));

        if handled { Some(0) } else { Some(1) }
    }

    fn handle_mouse_up_msg(
        &self,
        handle: HWND,
        button: MouseButton,
        lparam: LPARAM,
    ) -> Option<isize> {
        // Client presses take the capture too; keep it while a caption press
        // still owns it.
        if !self.state.caption_button_press.get().is_held() {
            // SAFETY: Release the client press's capture on the receiving UI thread.
            unsafe { ReleaseCapture().log_err() };
        }

        let position = POINT {
            x: lparam.signed_loword().into(),
            y: lparam.signed_hiword().into(),
        };
        self.mouse_up(handle, button, position, None)
    }

    /// Ends a mouse press, completing a held caption button when the release
    /// lands on it and the app did not handle the release itself.
    ///
    /// `position` is in client coordinates and `nc_hit` is the non-client hit
    /// test for a release that arrived as `WM_NC*BUTTONUP`.
    fn mouse_up(
        &self,
        handle: HWND,
        button: MouseButton,
        position: POINT,
        nc_hit: Option<u32>,
    ) -> Option<isize> {
        let press = if button == MouseButton::Left {
            self.state.pending_caption_cancel.set(None);
            self.state.caption_button_press.take()
        } else {
            CaptionButtonPress::Idle
        };

        let click_count = match nc_hit {
            Some(_) => 1,
            None => self.state.click_state.current_count.get(),
        };
        let logical_position = logical_point(
            position.x as f32,
            position.y as f32,
            self.state.scale_factor.get(),
        );
        let result = self.dispatch_mouse_up(button, logical_position, click_count);
        if !press.is_held() {
            return if result.is_some_and(|result| !result.propagate) {
                Some(0)
            } else {
                nc_hit.is_none().then_some(1)
            };
        }

        // SAFETY: The input callback may have transferred capture to another window.
        if unsafe { GetCapture() } != handle {
            return Some(0);
        }
        // SAFETY: This window owns capture and the press has already been taken.
        unsafe { ReleaseCapture().log_err() };

        let CaptionButtonPress::Held(pressed) = press else {
            return Some(0);
        };
        if !result.is_some_and(|result| result.propagate) || self.destroyed.get() {
            return Some(0);
        }
        // MouseUp updates GPUI's hitboxes before we resolve the native resize border.
        let released_on = nc_hit.or_else(|| {
            let mut screen = position;
            // SAFETY: The message's HWND is live and screen is writable.
            if !unsafe { ClientToScreen(handle, &mut screen) }.as_bool() {
                return None;
            }
            self.hit_test(handle, screen).map(|hit| hit as u32)
        });
        if released_on.and_then(CaptionButton::from_hit) == Some(pressed) {
            self.finish_caption_button_press(handle, pressed);
        }
        Some(0)
    }

    fn dispatch_mouse_up(
        &self,
        button: MouseButton,
        position: Point<Pixels>,
        click_count: usize,
    ) -> Option<DispatchEventResult> {
        let mut func = self.state.callbacks.input.take()?;
        let result = func(PlatformInput::MouseUp(MouseUpEvent {
            button,
            position,
            modifiers: current_modifiers(),
            click_count,
        }));
        self.state.callbacks.input.set(Some(func));
        Some(result)
    }

    fn handle_xbutton_msg(
        &self,
        handle: HWND,
        wparam: WPARAM,
        lparam: LPARAM,
        handler: impl Fn(&Self, HWND, MouseButton, LPARAM) -> Option<isize>,
    ) -> Option<isize> {
        let nav_dir = match wparam.hiword() {
            XBUTTON1 => NavigationDirection::Back,
            XBUTTON2 => NavigationDirection::Forward,
            _ => return Some(1),
        };
        handler(self, handle, MouseButton::Navigate(nav_dir), lparam)
    }

    fn handle_mouse_wheel_msg(
        &self,
        handle: HWND,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<isize> {
        let modifiers = current_modifiers();

        let Some(mut func) = self.state.callbacks.input.take() else {
            return Some(1);
        };
        let scale_factor = self.state.scale_factor.get();
        let wheel_scroll_amount = match modifiers.shift {
            true => self
                .system_settings()
                .mouse_wheel_settings
                .wheel_scroll_chars
                .get(),
            false => self
                .system_settings()
                .mouse_wheel_settings
                .wheel_scroll_lines
                .get(),
        };

        let wheel_distance =
            (wparam.signed_hiword() as f32 / WHEEL_DELTA as f32) * wheel_scroll_amount as f32;
        let mut cursor_point = POINT {
            x: lparam.signed_loword().into(),
            y: lparam.signed_hiword().into(),
        };
        unsafe { ScreenToClient(handle, &mut cursor_point).ok().log_err() };
        let input = PlatformInput::Scroll(ScrollEvent {
            position: logical_point(cursor_point.x as f32, cursor_point.y as f32, scale_factor),
            delta: ScrollDelta::Lines(match modifiers.shift {
                true => Point {
                    x: wheel_distance,
                    y: 0.0,
                },
                false => Point {
                    y: wheel_distance,
                    x: 0.0,
                },
            }),
            modifiers,
            touch_phase: TouchPhase::Moved,
            source: ScrollSource::Pointer,
        });
        let handled = !func(input).propagate;
        self.state.callbacks.input.set(Some(func));

        if handled { Some(0) } else { Some(1) }
    }

    fn handle_mouse_horizontal_wheel_msg(
        &self,
        handle: HWND,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<isize> {
        let Some(mut func) = self.state.callbacks.input.take() else {
            return Some(1);
        };
        let scale_factor = self.state.scale_factor.get();
        let wheel_scroll_chars = self
            .system_settings()
            .mouse_wheel_settings
            .wheel_scroll_chars
            .get();

        let wheel_distance =
            (-wparam.signed_hiword() as f32 / WHEEL_DELTA as f32) * wheel_scroll_chars as f32;
        let mut cursor_point = POINT {
            x: lparam.signed_loword().into(),
            y: lparam.signed_hiword().into(),
        };
        unsafe { ScreenToClient(handle, &mut cursor_point).ok().log_err() };
        let event = PlatformInput::Scroll(ScrollEvent {
            position: logical_point(cursor_point.x as f32, cursor_point.y as f32, scale_factor),
            delta: ScrollDelta::Lines(Point {
                x: wheel_distance,
                y: 0.0,
            }),
            modifiers: current_modifiers(),
            touch_phase: TouchPhase::Moved,
            source: ScrollSource::Pointer,
        });
        let handled = !func(event).propagate;
        self.state.callbacks.input.set(Some(func));

        if handled { Some(0) } else { Some(1) }
    }

    fn retrieve_caret_position(&self) -> Option<POINT> {
        self.with_input_handler_and_scale_factor(|input_handler, scale_factor| {
            let caret_range = input_handler.selected_text_range(false)?;
            let caret_position = input_handler.bounds_for_range(caret_range.range)?;
            Some(POINT {
                // logical to physical
                x: (caret_position.origin.x.as_f32() * scale_factor) as i32,
                y: (caret_position.origin.y.as_f32() * scale_factor) as i32
                    + ((caret_position.size.height.as_f32() * scale_factor) as i32 / 2),
            })
        })
    }

    fn handle_ime_position(&self, handle: HWND) -> Option<isize> {
        if let Some(caret_position) = self.retrieve_caret_position() {
            self.update_ime_position(handle, caret_position);
        }
        Some(0)
    }

    pub(super) fn update_ime_position(&self, handle: HWND, caret_position: POINT) {
        let Some(ctx) = ImeContext::get(handle) else {
            return;
        };
        unsafe {
            ImmSetCompositionWindow(
                *ctx,
                &COMPOSITIONFORM {
                    dwStyle: CFS_POINT,
                    ptCurrentPos: caret_position,
                    ..Default::default()
                },
            )
            .ok()
            .log_err();

            ImmSetCandidateWindow(
                *ctx,
                &CANDIDATEFORM {
                    dwStyle: CFS_CANDIDATEPOS,
                    ptCurrentPos: caret_position,
                    ..Default::default()
                },
            )
            .ok()
            .log_err();
        }
    }

    fn update_ime_enabled(&self, handle: HWND) {
        let ime_enabled = self
            .with_input_handler(|input_handler| input_handler.query_accepts_text_input())
            .unwrap_or(false);
        if ime_enabled == self.state.ime_enabled.get() {
            return;
        }
        self.state.ime_enabled.set(ime_enabled);
        unsafe {
            if ime_enabled {
                ImmAssociateContextEx(handle, HIMC::default(), IACE_DEFAULT)
                    .ok()
                    .log_err();
            } else {
                // The IME context is per-thread, so without this check a change in this
                // window's text input state could commit an IME composition happening in another window.
                if GetFocus() == handle
                    && let Some(ctx) = ImeContext::get(handle)
                {
                    ImmNotifyIME(*ctx, NI_COMPOSITIONSTR, CPS_COMPLETE, 0)
                        .ok()
                        .log_err();
                }
                ImmAssociateContextEx(handle, HIMC::default(), 0)
                    .ok()
                    .log_err();
            }
        }
    }

    fn handle_ime_composition(&self, handle: HWND, lparam: LPARAM) -> Option<isize> {
        let ctx = ImeContext::get(handle)?;
        self.handle_ime_composition_inner(*ctx, lparam)
    }

    fn handle_ime_composition_inner(&self, ctx: HIMC, lparam: LPARAM) -> Option<isize> {
        let lparam = lparam.0 as u32;
        if lparam == 0 {
            // Japanese IME may send this message with lparam = 0, which indicates that
            // there is no composition string.
            self.with_input_handler(|input_handler| {
                input_handler.replace_text_in_range(None, "");
            })?;
            Some(0)
        } else {
            if lparam & GCS_RESULTSTR.0 > 0 {
                let comp_result = parse_ime_composition_string(ctx, GCS_RESULTSTR)?;
                self.with_input_handler(|input_handler| {
                    input_handler
                        .replace_text_in_range(None, &String::from_utf16_lossy(&comp_result));
                })?;
            }
            if lparam & GCS_COMPSTR.0 > 0 {
                let comp_string = parse_ime_composition_string(ctx, GCS_COMPSTR)?;
                let caret_pos =
                    (!comp_string.is_empty() && lparam & GCS_CURSORPOS.0 > 0).then(|| {
                        let cursor_pos = retrieve_composition_cursor_position(ctx);
                        let pos = if should_use_ime_cursor_position(ctx, cursor_pos) {
                            cursor_pos
                        } else {
                            comp_string.len()
                        };
                        pos..pos
                    });
                self.with_input_handler(|input_handler| {
                    input_handler.replace_and_mark_text_in_range(
                        None,
                        &String::from_utf16_lossy(&comp_string),
                        caret_pos,
                    );
                })?;
            }
            if lparam & (GCS_RESULTSTR.0 | GCS_COMPSTR.0) > 0 {
                return Some(0);
            }

            // currently, we don't care other stuff
            None
        }
    }

    fn handle_calc_client_size(
        &self,
        handle: HWND,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<isize> {
        if !self.hide_title_bar || self.state.is_fullscreen() {
            return None;
        }

        unsafe {
            let rect = if wparam.0 == 0 {
                lparam.0 as *mut RECT
            } else {
                &raw mut (*(lparam.0 as *mut NCCALCSIZE_PARAMS)).rgrc[0]
            };
            let saved = *rect;
            let result = DefWindowProcW(handle, WM_NCCALCSIZE, wparam, lparam);
            // Maximized windows overhang the monitor by the full frame on every side.
            let top = if self.state.is_maximized() {
                (*rect).left - saved.left
            } else {
                self.state.border_offset.top_offset.get()
            };
            (*rect).top = saved.top + top;
            Some(result.0 as isize)
        }
    }

    fn handle_activate_msg(self: &Rc<Self>, wparam: WPARAM) -> Option<isize> {
        let activated = wparam.loword() > 0;

        let this = self.clone();

        if !activated && let Some(platform) = self.resources.platform.upgrade() {
            platform.restore_cursor_visibility();
        }

        // When the window is activated (gains focus), reset the modifier tracking state.
        // This fixes the issue where Alt-Tab away and back leaves stale modifier state
        // (especially the Alt key) because Windows doesn't always send key-up events to
        // windows that have lost focus.
        if activated {
            this.state.last_reported_modifiers.set(None);
            this.state.last_reported_capslock.set(None);

            if let Some(mut func) = this.state.callbacks.input.take() {
                let input = PlatformInput::ModifiersChanged(ModifiersChangedEvent {
                    modifiers: current_modifiers(),
                    capslock: current_capslock(),
                });
                func(input);
                this.state.callbacks.input.set(Some(func));
            }
        }

        self.resources
            .executor
            .spawn(async move {
                this.state.a11y.update_window_focus(activated);
                if let Some(mut func) = this.state.callbacks.active_status_change.take() {
                    func(activated);
                    this.state.callbacks.active_status_change.set(Some(func));
                }
            })
            .detach();

        None
    }

    fn handle_wm_getobject(&self, wparam: WPARAM, lparam: LPARAM) -> Option<isize> {
        // When the window draws its own titlebar, Windows still keeps
        // `WS_SYSMENU` / `WS_MINIMIZEBOX` / `WS_MAXIMIZEBOX` so Snap Layouts,
        // the system menu, and window animations keep working, and collapses
        // the non-client top inset via `WM_NCCALCSIZE`. Returning `0` (or
        // falling through to `DefWindowProcW`) for `OBJID_TITLEBAR` makes UIA
        // instantiate the default non-client TitleBar proxy with offscreen
        // Minimize/Maximize/Close buttons alongside the app's own caption
        // buttons. Return `E_NOINTERFACE` so UIA omits the hidden native
        // titlebar while leaving client-area AccessKit nodes untouched.
        if let Some(result) = hidden_titlebar_getobject_result(self.hide_title_bar, lparam) {
            return Some(result);
        }
        let result = self.state.a11y.with_adapter(|a11y| {
            a11y.adapter.handle_wm_getobject(
                accesskit_windows::WPARAM(wparam.0),
                accesskit_windows::LPARAM(lparam.0),
                &mut a11y.activation_handler,
            )
        })?;
        // Release the adapter before calling `.into()`, because
        // it calls `UiaReturnRawElementProvider` which may send a nested
        // `WM_GETOBJECT` back into this window procedure.
        let lresult: accesskit_windows::LRESULT = result.into();
        Some(lresult.0)
    }

    fn handle_create_msg(&self, handle: HWND) -> Option<isize> {
        if self.hide_title_bar {
            notify_frame_changed(handle);
            Some(0)
        } else {
            None
        }
    }

    fn handle_dpi_changed_msg(
        self: &Rc<Self>,
        handle: HWND,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<isize> {
        self.state.window_theme.take();
        let new_dpi = wparam.loword() as f32;

        let is_maximized = self.state.is_maximized();
        let new_scale_factor = new_dpi / USER_DEFAULT_SCREEN_DPI as f32;
        self.state.scale_factor.set(new_scale_factor);
        self.state
            .border_offset
            .update(handle, new_dpi as u32, self.hide_title_bar)
            .log_err();

        self.state
            .direct_manipulation
            .set_scale_factor(new_scale_factor);

        if is_maximized {
            // SAFETY: This is the live HWND receiving WM_DPICHANGED.
            let monitor = unsafe { MonitorFromWindow(handle, MONITOR_DEFAULTTONEAREST) };
            self.state.place_maximized(monitor).log_err();
        } else if let Some(frame) = self.state.pending_dpi_change_frame.take() {
            self.state
                .place_rect(self.state.window_rect_for_frame(frame), SWP_FRAMECHANGED)
                .log_err();
        } else {
            // SAFETY: WM_DPICHANGED supplies a RECT valid for the duration of this message.
            let rect = unsafe { *(lparam.0 as *const RECT) };
            self.state
                .place_rect(rect, SET_WINDOW_POS_FLAGS::default())
                .log_err();
        }

        // `WM_SIZE` and `WM_MOVE` only arrive if the client area's device-pixel
        // size or origin changed, but both logical values change with the scale
        // either way.
        self.handle_size_change(true);
        self.reconcile_display(handle);

        Some(0)
    }

    pub(super) fn reconcile_display(self: &Rc<Self>, handle: HWND) {
        if self.destroyed.get() {
            return;
        }
        // SAFETY: `handle` is this window's live HWND on the UI thread.
        let monitor = unsafe { MonitorFromWindow(handle, MONITOR_DEFAULTTONULL) };
        if monitor.is_invalid() {
            return;
        }
        let Some(new_display) =
            WindowsDisplay::new(WindowsDisplay::display_id_for_monitor(monitor))
        else {
            return;
        };
        let current = self.state.display.get();
        if current.handle != monitor {
            self.set_display(new_display);
        } else if current.scale_factor() != new_display.scale_factor() {
            self.state.display.set(new_display);
        }
    }

    fn handle_display_change_msg(self: &Rc<Self>, handle: HWND) -> Option<isize> {
        let new_monitor = unsafe { MonitorFromWindow(handle, MONITOR_DEFAULTTONULL) };
        if new_monitor.is_invalid() {
            log::error!("No monitor detected!");
            return None;
        }
        let new_display = WindowsDisplay::new(WindowsDisplay::display_id_for_monitor(new_monitor))?;
        self.set_display(new_display);
        Some(0)
    }

    // Windows can deliver `WM_DISPLAYCHANGE` and `WM_MOVE` while GPUI is
    // updating a window (e.g. a clipboard read during a draw pumps sent
    // messages), so report the change after that update completes.
    fn set_display(self: &Rc<Self>, display: WindowsDisplay) {
        self.state.display.set(display);
        let this = self.clone();
        self.resources
            .executor
            .spawn(async move {
                if let Some(mut callback) = this.state.callbacks.display_changed.take() {
                    callback();
                    this.state.callbacks.display_changed.set(Some(callback));
                }
            })
            .detach();
    }

    fn hit_test(&self, handle: HWND, screen: POINT) -> Option<isize> {
        if self.state.is_fullscreen() {
            return None;
        }

        let callback = &self.state.callbacks.hit_test_window_control;
        let area = callback.take().and_then(|mut hit_test| {
            let area = hit_test();
            callback.set(Some(hit_test));
            area
        });
        let drag_area = match area {
            Some(WindowControlArea::Close) => Some(HTCLOSE as isize),
            Some(WindowControlArea::Max) if self.is_resizable => Some(HTMAXBUTTON as isize),
            Some(WindowControlArea::Min) if self.is_minimizable => Some(HTMINBUTTON as isize),
            Some(WindowControlArea::Drag | WindowControlArea::Max | WindowControlArea::Min)
                if self.is_movable =>
            {
                Some(HTCAPTION as isize)
            }
            Some(WindowControlArea::Max | WindowControlArea::Min) => Some(HTNOWHERE as isize),
            Some(WindowControlArea::Drag) | None => None,
        };

        if !self.hide_title_bar {
            // If the OS draws the title bar, we don't need to handle hit test messages.
            return drag_area;
        }

        if !self.is_resizable || self.state.is_maximized() {
            return drag_area;
        }

        // With a custom title bar, ask the system theme where the resize border is
        // over the top of the window, so it matches windows with a system title bar.
        let edge = self.hit_test_caption_resize(handle, screen);
        let is_button = drag_area.is_some_and(|hit| CaptionButton::from_hit(hit as u32).is_some());
        match edge {
            Some(HTTOP | HTTOPLEFT | HTTOPRIGHT) => edge.map(|hit| hit as _),
            Some(HTLEFT | HTRIGHT) if !is_button => edge.map(|hit| hit as _),
            _ => drag_area,
        }
    }

    fn handle_theme_changed_msg(&self) -> Option<isize> {
        self.state.window_theme.take();
        None
    }

    fn hit_test_caption_resize(&self, handle: HWND, screen: POINT) -> Option<u32> {
        let mut window = RECT::default();
        unsafe { GetWindowRect(handle, &mut window) }.log_err()?;
        let width = window.right - window.left;
        let point = POINT {
            x: screen.x - window.left,
            y: screen.y - window.top,
        };
        let mut theme = self.state.window_theme.borrow_mut();
        let theme = theme.get_or_insert_with(|| unsafe {
            Owned::new(OpenThemeDataForDpi(
                Some(handle),
                w!("WINDOW"),
                GetDpiForWindow(handle),
            ))
        });
        if !theme.is_invalid() {
            let caption = RECT {
                left: 0,
                top: 0,
                right: width,
                bottom: self.state.border_offset.caption_height(),
            };
            let hit = unsafe {
                HitTestThemeBackground(
                    **theme,
                    None,
                    WP_CAPTIONSIZINGTEMPLATE.0,
                    FS_ACTIVE.0,
                    HIT_TEST_BACKGROUND_OPTIONS(
                        HTTB_SIZINGTEMPLATE.0
                            | HTTB_RESIZINGBORDER_LEFT.0
                            | HTTB_RESIZINGBORDER_TOP.0
                            | HTTB_RESIZINGBORDER_RIGHT.0,
                    ),
                    &caption,
                    None,
                    point,
                )
            };
            if let Ok(hit) = hit {
                return Some(hit.into());
            }
        }
        // Without a theme, the top edge is as thick as the side frames, and
        // its corners are where it meets them.
        let (frame, _, _, _) = self.state.border_offset.sides();
        if !(0..frame).contains(&point.y) {
            return None;
        }
        Some(if point.x < frame {
            HTTOPLEFT
        } else if point.x >= width - frame {
            HTTOPRIGHT
        } else {
            HTTOP
        })
    }

    fn handle_nc_mouse_move_msg(&self, handle: HWND, lparam: LPARAM) -> Option<isize> {
        self.start_tracking_mouse(handle, TME_LEAVE | TME_NONCLIENT);
        self.restore_cursor_after_hide();

        let mut func = self.state.callbacks.input.take()?;
        let scale_factor = self.state.scale_factor.get();

        let mut cursor_point = POINT {
            x: lparam.signed_loword().into(),
            y: lparam.signed_hiword().into(),
        };
        unsafe { ScreenToClient(handle, &mut cursor_point).ok().log_err() };
        let input = PlatformInput::MouseMove(MouseMoveEvent {
            position: logical_point(cursor_point.x as f32, cursor_point.y as f32, scale_factor),
            pressed_button: None,
            modifiers: current_modifiers(),
        });
        let handled = !func(input).propagate;
        self.state.callbacks.input.set(Some(func));

        if handled { Some(0) } else { None }
    }

    /// Runs the action for a caption button whose press was released on it.
    fn finish_caption_button_press(&self, handle: HWND, pressed: CaptionButton) {
        // A listener can close the window during the `MouseUp` dispatch, and
        // posting the action to a destroyed window would go nowhere.
        if self.destroyed.get() {
            return;
        }

        match pressed {
            CaptionButton::Minimize if self.is_minimizable => {
                // SAFETY: The receiving window is still live and the command takes no pointers.
                unsafe { ShowWindowAsync(handle, SW_MINIMIZE).ok().log_err() };
            }
            CaptionButton::Maximize if self.is_resizable => {
                let command = if self.state.is_maximized() {
                    SW_NORMAL
                } else {
                    SW_MAXIMIZE
                };
                // SAFETY: The receiving window is still live and the command takes no pointers.
                unsafe { ShowWindowAsync(handle, command).ok().log_err() };
            }
            CaptionButton::Close => {
                // SAFETY: WM_CLOSE carries no borrowed data to the receiving window.
                unsafe {
                    PostMessageW(Some(handle), WM_CLOSE, WPARAM::default(), LPARAM::default())
                        .log_err()
                };
            }
            CaptionButton::Minimize | CaptionButton::Maximize => {}
        }
    }

    /// Cancels a press when capture is transferred or released without a mouse-up.
    fn handle_capture_changed_msg(self: &Rc<Self>, handle: HWND, lparam: LPARAM) -> Option<isize> {
        // `WM_CAPTURECHANGED` reports the window gaining the capture in
        // `lParam`; `wParam` is unused.
        let new_capture = HWND(lparam.0 as _);
        if new_capture == handle || !self.state.caption_button_press.take().is_held() {
            return None;
        }

        // This runs in the window procedure, so the update waits for the
        // executor. A listener may still own the input callback at this point.
        let window = Rc::downgrade(self);
        let cancel = self.resources.executor.spawn(async move {
            let Some(window) = window.upgrade() else {
                return;
            };
            // An off-window release can still click a captured hitbox (gpui#615).
            window.dispatch_mouse_up(
                MouseButton::Left,
                point(px(-1.), px(-1.)),
                window.state.click_state.current_count.get(),
            );
            window.handle_mouse_leave_msg(handle);
        });
        self.state.pending_caption_cancel.set(Some(cancel));
        None
    }

    fn handle_nc_mouse_down_msg(
        &self,
        handle: HWND,
        button: MouseButton,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<isize> {
        self.state.pending_caption_cancel.set(None);
        // Only app-drawn caption buttons are ours to end. With the OS title bar
        // `DefWindowProc` owns the press, its capture and the action.
        let captured = if button == MouseButton::Left
            && self.hide_title_bar
            && let Some(control) = CaptionButton::from_hit(wparam.0 as u32)
        {
            // `DefWindowProc` captures the mouse for the caption press we take
            // from it. Without the capture, the moves and the release go to
            // whatever window is under the pointer once it leaves this one.
            // SAFETY: The receiving HWND belongs to this UI thread.
            unsafe { SetCapture(handle) };
            // Another window owns the mouse, so leave the press to
            // `DefWindowProc` instead of holding one that no release can end.
            // SAFETY: GetCapture queries this UI thread's capture.
            if unsafe { GetCapture() } == handle {
                self.state
                    .caption_button_press
                    .set(CaptionButtonPress::Held(control));
                true
            } else {
                false
            }
        } else {
            false
        };

        if let Some(mut func) = self.state.callbacks.input.take() {
            let scale_factor = self.state.scale_factor.get();
            let mut cursor_point = POINT {
                x: lparam.signed_loword().into(),
                y: lparam.signed_hiword().into(),
            };
            // SAFETY: The receiving HWND is live and cursor_point is writable.
            unsafe { ScreenToClient(handle, &mut cursor_point).ok().log_err() };
            let physical_point = point(DevicePixels(cursor_point.x), DevicePixels(cursor_point.y));
            let click_count = self.state.click_state.update(button, physical_point);

            let input = PlatformInput::MouseDown(MouseDownEvent {
                button,
                position: logical_point(cursor_point.x as f32, cursor_point.y as f32, scale_factor),
                modifiers: current_modifiers(),
                click_count,
                first_mouse: false,
            });
            let handled = !func(input).propagate;
            self.state.callbacks.input.set(Some(func));

            if handled {
                // The app took the press, so only the capture stays ours: it
                // still returns the release to this window, but the platform
                // does not act on it.
                if captured && self.state.caption_button_press.get().is_held() {
                    self.state
                        .caption_button_press
                        .set(CaptionButtonPress::AppHandled);
                }
                return Some(0);
            }
        }

        captured.then_some(0)
    }

    fn handle_nc_mouse_up_msg(
        &self,
        handle: HWND,
        button: MouseButton,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<isize> {
        let mut position = POINT {
            x: lparam.signed_loword().into(),
            y: lparam.signed_hiword().into(),
        };
        // SAFETY: The receiving HWND is live and position is writable.
        unsafe { ScreenToClient(handle, &mut position).ok().log_err() };
        if button == MouseButton::Right && self.hide_title_bar && wparam.0 == HTCAPTION as usize {
            let position = logical_point(
                position.x as f32,
                position.y as f32,
                self.state.scale_factor.get(),
            );
            if self
                .dispatch_mouse_up(button, position, 1)
                .is_none_or(|result| result.propagate && !result.default_prevented)
            {
                self.request_window_menu(lparam);
            }
            return Some(0);
        }
        self.mouse_up(handle, button, position, Some(wparam.0 as u32))
    }

    fn handle_set_cursor(&self, lparam: LPARAM) -> Option<isize> {
        let resizing = matches!(
            lparam.loword() as u32,
            HTLEFT
                | HTRIGHT
                | HTTOP
                | HTTOPLEFT
                | HTTOPRIGHT
                | HTBOTTOM
                | HTBOTTOMLEFT
                | HTBOTTOMRIGHT
        );
        self.state.resizing_cursor.set(resizing);
        self.apply_cursor(self.resources.platform.upgrade()?.cursor_handle())
            .then_some(1)
    }

    fn handle_system_settings_changed(
        &self,
        handle: HWND,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<isize> {
        if wparam.0 != 0 {
            self.state.click_state.system_update(wparam.0);
            self.state
                .border_offset
                .update(
                    handle,
                    unsafe { GetDpiForWindow(handle) },
                    self.hide_title_bar,
                )
                .log_err();
            // system settings may emit a window message which wants to take the refcell self.state, so drop it

            self.system_settings().update(wparam.0);
        } else {
            self.handle_system_theme_changed(handle, lparam)?;
        };

        Some(0)
    }

    fn handle_system_theme_changed(&self, handle: HWND, lparam: LPARAM) -> Option<isize> {
        // lParam is a pointer to a string that indicates the area containing the system parameter
        // that was changed.
        let parameter = PCWSTR::from_raw(lparam.0 as _);
        if unsafe { !parameter.is_null() && !parameter.is_empty() }
            && let Some(parameter_string) = unsafe { parameter.to_string() }.log_err()
        {
            log::info!("System settings changed: {}", parameter_string);
            if parameter_string.as_str() == "ImmersiveColorSet" {
                let new_appearance = system_appearance()
                    .context("unable to get system appearance when handling ImmersiveColorSet")
                    .log_err()?;

                if new_appearance != self.state.appearance.get() {
                    self.state.appearance.set(new_appearance);
                    configure_dwm_dark_mode(
                        handle,
                        new_appearance,
                        self.resources.windows_build_number,
                    );
                    if let Some(mut callback) = self.state.callbacks.appearance_changed.take() {
                        callback();
                        self.state.callbacks.appearance_changed.set(Some(callback));
                    }
                }
            }
        }
        Some(0)
    }

    fn handle_input_language_changed(&self) -> Option<isize> {
        unsafe {
            PostMessageW(
                Some(self.resources.platform_window_handle),
                WM_GPUI_KEYBOARD_LAYOUT_CHANGED,
                WPARAM(self.resources.validation_number),
                LPARAM(0),
            )
            .log_err();
        }
        Some(0)
    }

    fn handle_window_visibility_changed(
        self: &Rc<Self>,
        handle: HWND,
        wparam: WPARAM,
    ) -> Option<isize> {
        self.report_visibility();
        if wparam.0 == 1 {
            self.draw_window(handle, false);
        }
        None
    }

    /// The vsync thread saw the window become presentable or stop being so.
    /// Cloaking, e.g. switching virtual desktops, sends the window no message
    /// of its own.
    fn handle_presentability_changed(self: &Rc<Self>, wparam: WPARAM) -> Option<isize> {
        if wparam.0 != self.resources.validation_number {
            return None;
        }
        self.report_visibility();
        Some(0)
    }

    // The window procedure can run while GPUI is updating this window (e.g.
    // `ShowWindow` from an action handler), so deliver observers after that
    // update completes, as activation does. The state is read at delivery so
    // a burst of messages collapses to the final value.
    fn report_visibility(self: &Rc<Self>) {
        if self.state.last_visibility.get().is_none() {
            return;
        }
        let this = self.clone();
        self.resources
            .executor
            .spawn(async move {
                let visibility = this.visibility();
                if this.state.last_visibility.get() == Some(visibility) {
                    return;
                }
                this.state.last_visibility.set(Some(visibility));
                if let Some(mut callback) = this.state.callbacks.visibility_change.take() {
                    callback(visibility);
                    this.state.callbacks.visibility_change.set(Some(callback));
                }
            })
            .detach();
    }

    fn handle_gpui_events(
        self: &Rc<Self>,
        handle: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<isize> {
        if wparam.0 != self.resources.validation_number {
            return None;
        }
        match message {
            WM_GPUI_FORCE_UPDATE_WINDOW => self.draw_window(handle, true),
            #[cfg(feature = "d3d11")]
            WM_GPUI_GPU_DEVICE_LOST => self.handle_device_lost(lparam),
            WM_GPUI_START_EXTERNAL_DRAG => self.handle_start_external_drag(handle),
            WM_GPUI_SHOW_WINDOW_MENU => {
                self.show_system_menu(handle, lparam);
                Some(0)
            }
            _ => unreachable!(),
        }
    }

    fn show_system_menu(&self, handle: HWND, screen_position: LPARAM) {
        if self.state.is_fullscreen() || !is_window_presentable(handle) {
            return;
        }
        let maximized = self.state.is_maximized();
        // SAFETY: The menu belongs to this window and no pointers cross the message loop.
        unsafe {
            let menu = GetSystemMenu(handle, false);
            if menu.is_invalid() {
                return;
            }
            // Unlike Alt+Space, TrackPopupMenu doesn't update the system commands.
            for (command, enabled) in [
                (SC_RESTORE, maximized),
                (SC_MOVE, self.is_movable && !maximized),
                (SC_SIZE, self.is_resizable && !maximized),
                (SC_MINIMIZE, self.is_minimizable),
                (SC_MAXIMIZE, self.is_resizable && !maximized),
            ] {
                let state = if enabled {
                    MF_ENABLED
                } else {
                    MF_GRAYED | MF_DISABLED
                };
                let _ = EnableMenuItem(menu, command, MF_BYCOMMAND | state);
            }
            SetMenuDefaultItem(menu, SC_CLOSE, 0).log_err();
            let command = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_RIGHTBUTTON,
                screen_position.signed_loword().into(),
                screen_position.signed_hiword().into(),
                None,
                handle,
                None,
            );
            if command.0 != 0 && !self.destroyed.get() {
                PostMessageW(
                    Some(handle),
                    WM_SYSCOMMAND,
                    WPARAM(command.0 as usize),
                    LPARAM(0),
                )
                .log_err();
            }
        }
    }

    fn handle_start_external_drag(self: &Rc<Self>, handle: HWND) -> Option<isize> {
        let global = self.state.pending_external_drag.take()?;
        start_file_drag(handle, global).log_err();
        // GPUI handed its drag to the platform when it accepted this drag, and only `Ended`
        // gives it back. When this message is handled in a nested message loop while the
        // input callback is running, deliver `Ended` once that update completes instead.
        let ended = PlatformInput::FileDrop(FileDropEvent::Ended);
        if let Some(mut func) = self.state.callbacks.input.take() {
            func(ended);
            self.state.callbacks.input.set(Some(func));
        } else {
            let this = self.clone();
            self.resources
                .executor
                .spawn(async move {
                    if let Some(mut func) = this.state.callbacks.input.take() {
                        func(ended);
                        this.state.callbacks.input.set(Some(func));
                    } else {
                        log::error!("dropped FileDropEvent::Ended: input callback is in use");
                    }
                })
                .detach();
        }
        Some(0)
    }

    #[cfg(feature = "d3d11")]
    fn handle_device_lost(&self, lparam: LPARAM) -> Option<isize> {
        if lparam.0 == 0 {
            return None;
        }
        let graphics = lparam.0 as *const GraphicsSession;
        // The sender keeps the graphics handle alive for the synchronous message.
        let graphics = unsafe { &*graphics };
        let Some(result) = self.state.renderer.borrow_mut().recover(graphics) else {
            return Some(0);
        };
        if let Err(err) = result {
            panic!("Device lost: {err}");
        }
        // Make sure the first `draw_window` after recovery (whether it comes
        // from the forced WM_GPUI_FORCE_UPDATE_WINDOW or a stray WM_PAINT in
        // between) is treated as a forced render so it both clears
        // `skip_draws` and bypasses the view cache.
        self.state.force_render_pending.set(true);
        Some(0)
    }

    fn handle_dm_pointer_hit_test(&self, wparam: WPARAM) -> Option<isize> {
        self.state.direct_manipulation.on_pointer_hit_test(wparam);
        None
    }

    #[inline]
    fn draw_window(&self, handle: HWND, force_render: bool) -> Option<isize> {
        let Some(_guard) = self.resources.draw_coordinator.try_begin_draw() else {
            log::debug!("deferring re-entrant draw of window {handle:?}");
            if force_render {
                self.state.force_render_pending.set(true);
            }
            // Validate the region so a nested message pump doesn't keep
            // re-dispatching WM_PAINT for the still-invalid region in a busy
            // loop until the in-progress draw unwinds. A presentable window is
            // re-invalidated on each vsync (see `begin_vsync_thread`), so the
            // deferred frame still gets drawn, at most one vsync late. A window
            // that stops being presentable is not drawn again until it is
            // shown, at which point the next vsync invalidates it.
            unsafe { ValidateRect(Some(handle), None).ok().log_err() };
            return Some(0);
        };
        let mut request_frame = self.state.callbacks.request_frame.take()?;

        self.state.direct_manipulation.update();

        let events = self.state.direct_manipulation.drain_events();
        if !events.is_empty() {
            if let Some(mut func) = self.state.callbacks.input.take() {
                for event in events {
                    func(event);
                }
                self.state.callbacks.input.set(Some(func));
            }
        }

        let force_render = force_render || self.state.force_render_pending.take();
        if force_render {
            // Re-enable drawing after a device loss recovery. The forced render
            // will rebuild the scene with fresh atlas textures.
            self.state.renderer.borrow_mut().mark_drawable();
        }
        let (signal_at, signal_source) = self.state.frame_signal.take().map_or(
            (None, FrameRequestSource::NativeCallback),
            |(at, source)| (Some(at), source),
        );
        request_frame(RequestFrameOptions {
            require_presentation: false,
            force_render,
            signal_at,
            signal_source,
        });

        self.state.callbacks.request_frame.set(Some(request_frame));
        self.update_ime_enabled(handle);
        unsafe { ValidateRect(Some(handle), None).ok().log_err() };

        Some(0)
    }

    #[inline]
    fn parse_char_message(&self, wparam: WPARAM) -> Option<String> {
        let code_point = wparam.loword();

        // https://www.unicode.org/versions/Unicode16.0.0/core-spec/chapter-3/#G2630
        match code_point {
            0xD800..=0xDBFF => {
                // High surrogate, wait for low surrogate
                self.state.pending_surrogate.set(Some(code_point));
                None
            }
            0xDC00..=0xDFFF => {
                if let Some(high_surrogate) = self.state.pending_surrogate.take() {
                    // Low surrogate, combine with pending high surrogate
                    String::from_utf16(&[high_surrogate, code_point]).ok()
                } else {
                    // Invalid low surrogate without a preceding high surrogate
                    log::warn!(
                        "Received low surrogate without a preceding high surrogate: {code_point:x}"
                    );
                    None
                }
            }
            _ => {
                self.state.pending_surrogate.set(None);
                char::from_u32(code_point as u32)
                    .filter(|c| !c.is_control())
                    .map(|c| c.to_string())
            }
        }
    }

    /// Clear the hidden flag and restore the cursor immediately
    fn restore_cursor_after_hide(&self) {
        if let Some(platform) = self.resources.platform.upgrade()
            && platform.restore_cursor_visibility()
        {
            self.apply_cursor(platform.cursor_handle());
        }
    }

    fn start_tracking_mouse(&self, handle: HWND, flags: TRACKMOUSEEVENT_FLAGS) {
        if !self.state.mouse_tracking.replace(true) {
            unsafe {
                TrackMouseEvent(&mut TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: flags,
                    hwndTrack: handle,
                    dwHoverTime: HOVER_DEFAULT,
                })
                .log_err()
            };
        }
        if !self.state.hovered.replace(true) {
            if let Some(mut callback) = self.state.callbacks.hovered_status_change.take() {
                callback(true);
                self.state
                    .callbacks
                    .hovered_status_change
                    .set(Some(callback));
            }
        }
    }

    fn with_input_handler<F, R>(&self, f: F) -> Option<R>
    where
        F: FnOnce(&mut PlatformInputHandler) -> R,
    {
        let mut input_handler = self.state.input_handler.take()?;
        let result = f(&mut input_handler);
        self.state.input_handler.set(Some(input_handler));
        Some(result)
    }

    fn with_input_handler_and_scale_factor<F, R>(&self, f: F) -> Option<R>
    where
        F: FnOnce(&mut PlatformInputHandler, f32) -> Option<R>,
    {
        let mut input_handler = self.state.input_handler.take()?;
        let scale_factor = self.state.scale_factor.get();

        let result = f(&mut input_handler, scale_factor);
        self.state.input_handler.set(Some(input_handler));
        result
    }
}

struct ImeContext {
    hwnd: HWND,
    himc: HIMC,
}

impl ImeContext {
    fn get(hwnd: HWND) -> Option<Self> {
        let himc = unsafe { ImmGetContext(hwnd) };
        if himc.is_invalid() {
            return None;
        }
        Some(Self { hwnd, himc })
    }
}

impl std::ops::Deref for ImeContext {
    type Target = HIMC;
    fn deref(&self) -> &HIMC {
        &self.himc
    }
}

impl Drop for ImeContext {
    fn drop(&mut self) {
        unsafe {
            ImmReleaseContext(self.hwnd, self.himc).ok().log_err();
        }
    }
}

fn handle_key_event<F>(
    wparam: WPARAM,
    lparam: LPARAM,
    state: &WindowsWindowState,
    f: F,
) -> Option<PlatformInput>
where
    F: FnOnce(Keystroke, bool) -> PlatformInput,
{
    let virtual_key = VIRTUAL_KEY(wparam.loword());
    let modifiers = current_modifiers();

    match virtual_key {
        VK_SHIFT | VK_CONTROL | VK_MENU | VK_LMENU | VK_RMENU | VK_LWIN | VK_RWIN => {
            if state
                .last_reported_modifiers
                .get()
                .is_some_and(|prev_modifiers| prev_modifiers == modifiers)
            {
                return None;
            }
            state.last_reported_modifiers.set(Some(modifiers));
            Some(PlatformInput::ModifiersChanged(ModifiersChangedEvent {
                modifiers,
                capslock: current_capslock(),
            }))
        }
        VK_PACKET => None,
        VK_CAPITAL => {
            let capslock = current_capslock();
            if state
                .last_reported_capslock
                .get()
                .is_some_and(|prev_capslock| prev_capslock == capslock)
            {
                return None;
            }
            state.last_reported_capslock.set(Some(capslock));
            Some(PlatformInput::ModifiersChanged(ModifiersChangedEvent {
                modifiers,
                capslock,
            }))
        }
        vkey => {
            let keystroke = parse_normal_key(vkey, lparam, modifiers)?;
            Some(f(keystroke.0, keystroke.1))
        }
    }
}

fn parse_ime_composition_string(ctx: HIMC, comp_type: IME_COMPOSITION_STRING) -> Option<Vec<u16>> {
    unsafe {
        let string_len = ImmGetCompositionStringW(ctx, comp_type, None, 0);
        if string_len >= 0 {
            let mut buffer = vec![0u8; string_len as usize + 2];
            ImmGetCompositionStringW(
                ctx,
                comp_type,
                Some(buffer.as_mut_ptr() as _),
                string_len as _,
            );
            let wstring = std::slice::from_raw_parts::<u16>(
                buffer.as_mut_ptr().cast::<u16>(),
                string_len as usize / 2,
            );
            Some(wstring.to_vec())
        } else {
            None
        }
    }
}

#[inline]
fn retrieve_composition_cursor_position(ctx: HIMC) -> usize {
    unsafe { ImmGetCompositionStringW(ctx, GCS_CURSORPOS, None, 0) as usize }
}

fn should_use_ime_cursor_position(ctx: HIMC, cursor_pos: usize) -> bool {
    let attrs_size = unsafe { ImmGetCompositionStringW(ctx, GCS_COMPATTR, None, 0) } as usize;
    if attrs_size == 0 {
        return false;
    }

    let mut attrs = vec![0u8; attrs_size];
    let result = unsafe {
        ImmGetCompositionStringW(
            ctx,
            GCS_COMPATTR,
            Some(attrs.as_mut_ptr() as *mut _),
            attrs_size as u32,
        )
    };
    if result <= 0 {
        return false;
    }

    // Keep the cursor adjacent to the inserted text by only using the suggested position
    // if it's adjacent to unconverted text.
    let at_cursor_is_input = cursor_pos < attrs.len() && attrs[cursor_pos] == (ATTR_INPUT as u8);
    let before_cursor_is_input = cursor_pos > 0
        && (cursor_pos - 1) < attrs.len()
        && attrs[cursor_pos - 1] == (ATTR_INPUT as u8);

    at_cursor_is_input || before_cursor_is_input
}

fn hidden_titlebar_getobject_result(hide_title_bar: bool, lparam: LPARAM) -> Option<isize> {
    if hide_title_bar && (lparam.0 as i32) == OBJID_TITLEBAR.0 {
        Some(E_NOINTERFACE.0 as isize)
    } else {
        None
    }
}

pub(super) fn notify_frame_changed(handle: HWND) {
    unsafe {
        SetWindowPos(
            handle,
            None,
            0,
            0,
            0,
            0,
            SWP_FRAMECHANGED
                | SWP_NOACTIVATE
                | SWP_NOCOPYBITS
                | SWP_NOMOVE
                | SWP_NOOWNERZORDER
                | SWP_NOREPOSITION
                | SWP_NOSENDCHANGING
                | SWP_NOSIZE
                | SWP_NOZORDER,
        )
        .log_err();
    }
}

#[cfg(test)]
mod tests {
    use super::hidden_titlebar_getobject_result;
    use windows::Win32::{
        Foundation::{E_NOINTERFACE, LPARAM},
        UI::WindowsAndMessaging::{OBJID_CLIENT, OBJID_TITLEBAR},
    };

    #[test]
    fn test_hidden_titlebar_suppresses_native_titlebar_getobject() {
        let sign_extended = LPARAM(OBJID_TITLEBAR.0 as isize);
        assert_eq!(
            hidden_titlebar_getobject_result(true, sign_extended),
            Some(E_NOINTERFACE.0 as isize)
        );
        assert!(hidden_titlebar_getobject_result(true, sign_extended).unwrap() < 0);

        // Some callers zero-extend the 32-bit object ID into LPARAM on 64-bit Windows.
        let zero_extended = LPARAM(OBJID_TITLEBAR.0 as u32 as isize);
        assert_eq!(
            hidden_titlebar_getobject_result(true, zero_extended),
            Some(E_NOINTERFACE.0 as isize)
        );

        // Native titlebar windows keep the system TitleBar UIA proxy.
        assert_eq!(hidden_titlebar_getobject_result(false, sign_extended), None);

        // Client-area AccessKit queries pass through untouched.
        let client_objid = LPARAM(OBJID_CLIENT.0 as isize);
        let uia_root_objid = LPARAM(-25);
        assert_eq!(hidden_titlebar_getobject_result(true, client_objid), None);
        assert_eq!(hidden_titlebar_getobject_result(true, uia_root_objid), None);
    }
}
