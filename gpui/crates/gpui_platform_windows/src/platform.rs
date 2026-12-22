use std::{
    cell::{Cell, RefCell},
    ffi::{OsStr, OsString},
    os::windows::ffi::{OsStrExt as _, OsStringExt as _},
    path::{Path, PathBuf},
    rc::{Rc, Weak},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::{Context as _, Result, anyhow};
use futures::channel::oneshot::Receiver;
use gpui_util::{ResultExt, get_powershell, new_std_command};
use itertools::Itertools;
use parking_lot::Mutex;
use smallvec::SmallVec;
use windows::{
    UI::ViewManagement::UISettings,
    Win32::{
        Foundation::*,
        Security::Credentials::*,
        System::{
            Com::*,
            Ole::*,
            Power::*,
            SystemInformation::*,
            SystemServices::{GUID_POWER_SAVING_STATUS, POWER_REQUEST_CONTEXT_VERSION},
            Threading::{POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0},
        },
        UI::{Input::KeyboardAndMouse::*, Shell::*, WindowsAndMessaging::*},
    },
    core::*,
};

use crate::clipboard::{read_from_clipboard, write_to_clipboard};
use crate::destination_list::JumpList;
use crate::dialog::{self, DialogOwner};
use crate::direct_write::DirectWriteTextSystem;
use crate::dispatcher::ForegroundQueue;
use crate::display::WindowsDisplay;
use crate::graphics::{GraphicsSession, WINDOWING_REQUIRES_D3D11, WindowGraphics};
use crate::keyboard::WindowsKeyboardLayout;
use crate::messages::{
    WM_GPUI_CURSOR_STYLE_CHANGED, WM_GPUI_DOCK_MENU_ACTION, WM_GPUI_FORCE_UPDATE_WINDOW,
    WM_GPUI_GPU_DEVICE_LOST, WM_GPUI_KEYBOARD_LAYOUT_CHANGED,
    WM_GPUI_TASK_DISPATCHED_ON_MAIN_THREAD,
};
use crate::system_notifications::SystemNotificationState;
use crate::util::{
    get_window_long, load_cursor, set_window_long, system_appearance,
    windows_credentials_target_name,
};
use crate::vsync::VSyncProvider;
use crate::window::{WindowRegistry, WindowResources, WindowsWindowInner};
use crate::wrapper::SafeHwnd;
use gpui::*;

pub struct WindowsPlatform {
    inner: Rc<WindowsPlatformInner>,
    /// Absent only for a platform created headless. These resources survive GPU detachment.
    window_resources: Option<Rc<WindowResources>>,
    /// The windowing mode to start in, applied when `run` starts. Windowed when unset.
    initial_windowing: RefCell<Option<WindowingRequest>>,
    /// Set to stop the current `VSyncProvider` thread, which runs while windowed.
    vsync_stop: RefCell<Option<Arc<AtomicBool>>>,
    // The below members will never change throughout the entire lifecycle of the app.
    foreground_executor: ForegroundExecutor,
    text_system: Arc<dyn PlatformTextSystem>,
    handle: HWND,
    suspend_resume_notification: RefCell<Option<HPOWERNOTIFY>>,
    power_saving_notification: RefCell<Option<HPOWERNOTIFY>>,
    disable_direct_composition: bool,
    has_package_identity: bool,
    app_identity: RefCell<Option<(String, String)>>,
    system_notifications: RefCell<SystemNotificationState>,
}

pub(crate) struct WindowsPlatformInner {
    windows: Rc<WindowRegistry>,
    state: WindowsPlatformState,
    clipboard_image_preferences: RefCell<Option<ClipboardImagePreferences>>,
    shutting_down: Cell<bool>,
    closing_windows: RefCell<Vec<Task<()>>>,
    // The below members will never change throughout the entire lifecycle of the app.
    validation_number: usize,
    foreground: ForegroundQueue,
}

struct WindowsPlatformState {
    callbacks: PlatformCallbacks,
    jump_list: RefCell<JumpList>,
    current_cursor: Cell<(CursorStyle, HCURSOR)>,
    cursor_visible: Cell<bool>,
    graphics: RefCell<Option<WindowGraphics>>,
    low_power_mode_enabled: Cell<bool>,
}

#[derive(Default)]
struct PlatformCallbacks {
    open_urls: Cell<Option<Box<dyn FnMut(Vec<String>)>>>,
    quit: Cell<Option<Box<dyn FnMut() -> bool>>>,
    reopen: Cell<Option<Box<dyn FnMut()>>>,
    app_menu_action: Cell<Option<Box<dyn FnMut(&dyn Action)>>>,
    keyboard_layout_change: Cell<Option<Box<dyn FnMut()>>>,
    system_sleep: Cell<Option<Box<dyn FnMut()>>>,
    system_wake: Cell<Option<Box<dyn FnMut()>>>,
    low_power_mode_change: Cell<Option<Box<dyn FnMut()>>>,
    displays_changed: Cell<Option<Box<dyn FnMut()>>>,
}

impl WindowsPlatformState {
    fn new() -> Result<Self> {
        let callbacks = PlatformCallbacks::default();
        Ok(Self {
            callbacks,
            jump_list: RefCell::default(),
            current_cursor: Cell::new((CursorStyle::Arrow, load_cursor(CursorStyle::Arrow)?)),
            cursor_visible: Cell::new(true),
            graphics: RefCell::new(None),
            low_power_mode_enabled: Cell::new(false),
        })
    }
}

struct PowerRequest {
    handle: HANDLE,
    // `PowerCreateRequest` retains a pointer into the reason string for the
    // lifetime of the handle, so the UTF-16 buffer must outlive the request.
    _reason: Vec<u16>,
}

unsafe impl Send for PowerRequest {}

impl PowerRequest {
    fn prevent_idle_sleep(reason: &str) -> Result<Self> {
        let mut reason = reason.encode_utf16().chain([0]).collect::<Vec<_>>();
        let context = REASON_CONTEXT {
            Version: POWER_REQUEST_CONTEXT_VERSION,
            Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
            Reason: REASON_CONTEXT_0 {
                SimpleReasonString: PWSTR(reason.as_mut_ptr()),
            },
        };
        let handle = unsafe { PowerCreateRequest(&context) }
            .context("Failed to create a Windows power request")?;
        if let Err(error) = unsafe { PowerSetRequest(handle, PowerRequestSystemRequired) } {
            unsafe { CloseHandle(handle) }
                .context("Failed to close the Windows power request")
                .log_err();
            return Err(error).context("Failed to set the Windows power request");
        }
        Ok(Self {
            handle,
            _reason: reason,
        })
    }
}

impl Drop for PowerRequest {
    fn drop(&mut self) {
        unsafe { PowerClearRequest(self.handle, PowerRequestSystemRequired) }
            .context("Failed to clear the Windows power request")
            .log_err();
        unsafe { CloseHandle(self.handle) }
            .context("Failed to close the Windows power request")
            .log_err();
    }
}

impl WindowsPlatform {
    pub fn new(headless: bool) -> Result<Self> {
        anyhow::ensure!(
            headless || cfg!(feature = "d3d11"),
            WINDOWING_REQUIRES_D3D11
        );
        Self::create(headless)
    }

    /// Runs the native message loop for hidden test windows without a GPU or vsync.
    #[cfg(test)]
    pub(crate) fn for_window_tests() -> Result<Self> {
        let platform = Self::create(false)?;
        platform
            .inner
            .state
            .graphics
            .replace(Some(WindowGraphics::Unrendered));
        Ok(platform)
    }

    /// Serializes tests that open windows on threads of the same process.
    ///
    /// Showing and activating a window races with other test windows for the
    /// foreground. When Windows loses that race it can maximize a window without
    /// sending `WM_MOVE` or `WM_SIZE`. `.config/nextest.toml` does the same across
    /// processes.
    #[cfg(test)]
    pub(crate) fn lock_desktop_for_test() -> std::sync::MutexGuard<'static, ()> {
        static DESKTOP: std::sync::Mutex<()> = std::sync::Mutex::new(());
        DESKTOP
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn create(headless: bool) -> Result<Self> {
        keep_winrt_factories_loaded()?;
        unsafe {
            OleInitialize(None).context("unable to initialize Windows OLE")?;
        }
        // A platform that can become windowed needs the real text system from the start: the app
        // keeps the one it's created with.
        let text_system: Arc<dyn PlatformTextSystem> = if !headless {
            Arc::new(DirectWriteTextSystem::new().context("Error creating DirectWriteTextSystem")?)
        } else {
            Arc::new(gpui::NoopTextSystem::new())
        };

        let validation_number = if usize::BITS == 64 {
            rand::random::<u64>() as usize
        } else {
            rand::random::<u32>() as usize
        };

        register_platform_window_class();
        let mut context = PlatformWindowCreateContext {
            inner: None,
            validation_number,
        };
        // A hidden top-level window rather than a message-only one, since only
        // top-level windows receive system broadcasts such as `WM_DISPLAYCHANGE`
        // and `WM_ENDSESSION`, which the app needs even with no windows open.
        let result = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                PLATFORM_WINDOW_CLASS_NAME,
                None,
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                None,
                None,
                None,
                Some(&raw const context as *const _),
            )
        };
        let inner = context
            .inner
            .take()
            .context("CreateWindowExW did not run correctly")??;
        let mut power_status = SYSTEM_POWER_STATUS::default();
        match unsafe { GetSystemPowerStatus(&mut power_status) } {
            Ok(()) => inner
                .state
                .low_power_mode_enabled
                .set(power_status.SystemStatusFlag == 1),
            Err(error) => log::warn!("Failed to query Windows battery saver status: {error}"),
        }
        let handle = result?;

        let disable_direct_composition = std::env::var("GPUI_DISABLE_DIRECT_COMPOSITION")
            .is_ok_and(|value| value == "true" || value == "1");
        let foreground_executor = inner.foreground.executor().clone();
        let system_notifications =
            SystemNotificationState::new(foreground_executor.background_executor());

        let window_resources = if headless {
            None
        } else {
            Some(WindowResources::new(
                &inner,
                foreground_executor.clone(),
                handle,
                validation_number,
                inner.windows.clone(),
                load_icon().unwrap_or_default(),
            )?)
        };

        Ok(Self {
            inner,
            handle,
            window_resources,
            initial_windowing: RefCell::new(None),
            vsync_stop: RefCell::new(None),
            foreground_executor,
            text_system,
            suspend_resume_notification: RefCell::new(None),
            power_saving_notification: RefCell::new(None),
            disable_direct_composition,
            has_package_identity: has_package_identity(),
            app_identity: RefCell::new(None),
            system_notifications: RefCell::new(system_notifications),
        })
    }

    #[cfg(test)]
    pub(crate) fn window_for_test(&self, hwnd: HWND) -> Option<Rc<WindowsWindowInner>> {
        self.inner.windows.get(hwnd)
    }

    fn active_window_inner(&self) -> Option<Rc<WindowsWindowInner>> {
        // SAFETY: GetActiveWindow queries the calling UI thread.
        self.inner.windows.get(unsafe { GetActiveWindow() })
    }

    fn dialog_owner(&self) -> Option<Rc<DialogOwner>> {
        self.active_window_inner()
            .map(|window| window.dialog_owner.clone())
    }

    fn is_windowed(&self) -> bool {
        self.inner.state.graphics.borrow().is_some()
    }

    /// Connects in the initial windowing mode, before the app finishes launching.
    ///
    /// # Panics
    ///
    /// Panics if graphics can't be initialized, since the app can't start. Starts headless if this
    /// process can't show windows, for example when started over SSH.
    fn connect_initially(&self) {
        #[cfg(test)]
        if matches!(
            *self.inner.state.graphics.borrow(),
            Some(WindowGraphics::Unrendered)
        ) {
            return;
        }
        let request = self
            .initial_windowing
            .borrow_mut()
            .take()
            .unwrap_or_else(|| WindowingRequest::Windowed(GraphicalEnvironment::detect()));
        let WindowingRequest::Windowed(environment) = request else {
            return;
        };
        if let Err(error) = check_can_show_windows(&environment) {
            log::info!("starting headless: {error:#}");
            return;
        }
        self.attach_gpu()
            .unwrap_or_else(|error| panic!("failed to initialize graphics: {error:#}"));
    }

    fn attach_gpu(&self) -> Result<()> {
        let graphics = GraphicsSession::new(self.disable_direct_composition)?;
        let platform_window: SafeHwnd = self.handle.into();
        let validation_number = WPARAM(self.inner.validation_number);
        let device_monitor = graphics.device_monitor(move |recovered| {
            // The UI thread must finish installing this borrowed snapshot before the
            // monitor resumes. Posting the pointer instead would outlive the borrow.
            unsafe {
                SendMessageW(
                    platform_window.as_raw(),
                    WM_GPUI_GPU_DEVICE_LOST,
                    Some(validation_number),
                    Some(LPARAM(std::ptr::from_ref(recovered) as isize)),
                );
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
            unsafe {
                SendMessageW(
                    platform_window.as_raw(),
                    WM_GPUI_FORCE_UPDATE_WINDOW,
                    Some(validation_number),
                    None,
                );
            }
        });
        *self.inner.state.graphics.borrow_mut() = Some(WindowGraphics::D3D11(graphics));
        self.begin_vsync_thread(device_monitor);
        Ok(())
    }

    /// Stops vsync and releases the graphics session. No window may be open.
    fn detach_gpu(&self) {
        if let Some(stop) = self.vsync_stop.borrow_mut().take() {
            // Not joined: the thread can be sending this thread a message. It exits after its
            // next vsync, and drops its reference to the devices then.
            stop.store(true, Ordering::Release);
        }
        self.inner.state.graphics.borrow_mut().take();
    }

    fn begin_vsync_thread(&self, mut device_monitor: impl FnMut() -> Result<()> + Send + 'static) {
        let stop = Arc::new(AtomicBool::new(false));
        *self.vsync_stop.borrow_mut() = Some(stop.clone());
        let all_windows = self.inner.windows.vsync_windows();

        self.foreground_executor
            .background_executor()
            .dedicated()
            .name("VSyncProvider")
            .spawn(move |_| async move {
                let vsync_provider = VSyncProvider::new();
                loop {
                    let signal_source = vsync_provider.wait_for_vsync();
                    let signal_at = PlatformFrameSignal::capture(gpui_scheduler::Instant::now);
                    if stop.load(Ordering::Acquire) {
                        break;
                    }
                    if let Err(err) = device_monitor() {
                        panic!("Device lost: {err}");
                    }
                    let Some(all_windows) = all_windows.upgrade() else {
                        break;
                    };
                    all_windows.request_frames(signal_at, signal_source);
                }
            })
            .detach();
    }
}

fn encode_restart_arguments(arguments: &[OsString]) -> OsString {
    // `Start-Process` accepts a single native command line, so quote each argument according to
    // the Windows argv parsing rules before passing the complete string through the environment.
    let mut encoded = Vec::new();

    for (index, argument) in arguments.iter().enumerate() {
        if index > 0 {
            encoded.push(b' ' as u16);
        }
        encoded.push(b'"' as u16);

        let mut backslash_count = 0;
        for code_unit in argument.encode_wide() {
            if code_unit == b'\\' as u16 {
                backslash_count += 1;
            } else {
                if code_unit == b'"' as u16 {
                    encoded.extend(std::iter::repeat_n(b'\\' as u16, backslash_count * 2 + 1));
                } else {
                    encoded.extend(std::iter::repeat_n(b'\\' as u16, backslash_count));
                }
                backslash_count = 0;
                encoded.push(code_unit);
            }
        }

        encoded.extend(std::iter::repeat_n(b'\\' as u16, backslash_count * 2));
        encoded.push(b'"' as u16);
    }

    OsString::from_wide(&encoded)
}

impl Platform for WindowsPlatform {
    fn platform_info(&self) -> gpui::PlatformInfo {
        gpui::PlatformInfo {
            os: gpui::OperatingSystem::Windows,
            target: gpui::PlatformTarget::Native,
        }
    }

    fn foreground_executor(&self) -> ForegroundExecutor {
        self.foreground_executor.clone()
    }

    fn text_system(&self) -> Arc<dyn PlatformTextSystem> {
        self.text_system.clone()
    }

    fn keyboard_layout(&self) -> Box<dyn PlatformKeyboardLayout> {
        Box::new(
            WindowsKeyboardLayout::new()
                .log_err()
                .unwrap_or(WindowsKeyboardLayout::unknown()),
        )
    }

    fn on_keyboard_layout_change(&self, callback: Box<dyn FnMut()>) {
        self.inner
            .state
            .callbacks
            .keyboard_layout_change
            .set(Some(callback));
    }

    fn prevent_idle_sleep(&self, reason: &str) -> Task<Result<ActivityGuard>> {
        Task::ready(
            PowerRequest::prevent_idle_sleep(reason)
                .map(|request| ActivityGuard::new(move || drop(request))),
        )
    }

    fn run(&self, on_finish_launching: Box<dyn 'static + FnOnce()>) {
        self.inner.shutting_down.set(false);
        if self.window_resources.is_some() {
            self.connect_initially();
        }
        on_finish_launching();

        while self.inner.dispatch_next_message() {}
        self.inner.shutdown();
    }

    fn quit(&self) {
        if self.inner.shutting_down.get() {
            return;
        }
        self.foreground_executor()
            .spawn(async { unsafe { PostQuitMessage(0) } })
            .detach();
    }

    fn set_initial_windowing(&self, request: WindowingRequest) {
        *self.initial_windowing.borrow_mut() = Some(request);
    }

    fn request_windowing(&self, request: WindowingRequest) -> Task<Result<()>> {
        if self.window_resources.is_none() {
            return Task::ready(Err(anyhow!(
                "a platform created headless can't switch windowing modes"
            )));
        }
        let windowed = self.is_windowed();
        Task::ready(match request {
            WindowingRequest::Headless if !windowed => Err(anyhow!("already headless")),
            WindowingRequest::Headless => {
                self.detach_gpu();
                Ok(())
            }
            WindowingRequest::Windowed(_) if windowed => Err(anyhow!("already windowed")),
            WindowingRequest::Windowed(environment) => {
                check_can_show_windows(&environment).and_then(|()| self.attach_gpu())
            }
        })
    }

    fn graphical_environment(&self) -> Option<GraphicalEnvironment> {
        self.is_windowed().then(GraphicalEnvironment::detect)
    }

    fn restart(&self, binary_path: Option<PathBuf>, arguments: Vec<OsString>) {
        let pid = std::process::id();
        let Some(app_path) = binary_path.or(self.app_path().log_err()) else {
            return;
        };
        let script = r#"
            $pidToWaitFor = $env:GPUI_RESTART_PID
            $exePath = $env:GPUI_RESTART_EXECUTABLE
            $argumentList = $env:GPUI_RESTART_ARGUMENTS

            [Environment]::SetEnvironmentVariable("GPUI_RESTART_PID", $null)
            [Environment]::SetEnvironmentVariable("GPUI_RESTART_EXECUTABLE", $null)
            [Environment]::SetEnvironmentVariable("GPUI_RESTART_ARGUMENTS", $null)

            while ($true) {
                $process = Get-Process -Id $pidToWaitFor -ErrorAction SilentlyContinue
                if (-not $process) {
                    if ([string]::IsNullOrEmpty($argumentList)) {
                        Start-Process -FilePath $exePath
                    } else {
                        Start-Process -FilePath $exePath -ArgumentList $argumentList
                    }
                    break
                }
                Start-Sleep -Seconds 0.1
            }
            "#;

        // Defer spawning to the foreground executor so it runs after the
        // current `AppCell` borrow is released. On Windows, `Command::spawn()`
        // can pump the Win32 message loop (via `CreateProcessW`), which
        // re-enters message handling possibly resulting in another mutable
        // borrow of the `AppCell` ending up with a double borrow panic
        let Some(powershell) = get_powershell() else {
            log::error!("failed to restart: PowerShell is unavailable");
            return;
        };
        self.foreground_executor
            .spawn(async move {
                let mut command = new_std_command(powershell);
                let arguments = encode_restart_arguments(&arguments);
                command
                    .arg("-command")
                    .arg(script)
                    .env("GPUI_RESTART_PID", pid.to_string())
                    .env("GPUI_RESTART_EXECUTABLE", app_path)
                    .env("GPUI_RESTART_ARGUMENTS", arguments);
                #[allow(
                    clippy::disallowed_methods,
                    reason = "We are restarting ourselves, using std command thus is fine"
                )]
                let restart_process = command.spawn();

                match restart_process {
                    Ok(_) => unsafe { PostQuitMessage(0) },
                    Err(e) => log::error!("failed to spawn restart script: {:?}", e),
                }
            })
            .detach();
    }

    fn activate(&self, _ignoring_other_apps: bool) {}

    fn hide(&self) {}

    fn displays(&self) -> Vec<Rc<dyn PlatformDisplay>> {
        WindowsDisplay::displays()
    }

    fn primary_display(&self) -> Option<Rc<dyn PlatformDisplay>> {
        WindowsDisplay::primary_monitor().map(|display| Rc::new(display) as Rc<dyn PlatformDisplay>)
    }

    fn on_displays_changed(&self, callback: Box<dyn FnMut()>) {
        self.inner
            .state
            .callbacks
            .displays_changed
            .set(Some(callback));
    }

    fn active_window(&self) -> Option<AnyWindowHandle> {
        self.active_window_inner().map(|inner| inner.handle)
    }

    fn open_window(
        &self,
        handle: AnyWindowHandle,
        options: WindowParams,
    ) -> Result<Box<dyn PlatformWindow>> {
        anyhow::ensure!(!self.inner.shutting_down.get(), "app is quitting");
        let graphics = self
            .inner
            .state
            .graphics
            .borrow()
            .clone()
            .context("cannot open windows while headless")?;
        let resources = self
            .window_resources
            .as_ref()
            .context("cannot open windows while headless")?;
        resources.open(handle, options, graphics)
    }

    fn window_appearance(&self) -> WindowAppearance {
        system_appearance().log_err().unwrap_or_default()
    }

    fn open_url(&self, url: &str) {
        if url.is_empty() {
            return;
        }
        let url_string = url.to_string();
        self.foreground_executor
            .background_executor()
            .spawn(async move {
                open_target(&url_string)
                    .with_context(|| format!("Opening url: {}", url_string))
                    .log_err();
            })
            .detach();
    }

    fn on_open_urls(&self, callback: Box<dyn FnMut(Vec<String>)>) {
        self.inner.state.callbacks.open_urls.set(Some(callback));
    }

    fn prompt_for_paths(
        &self,
        options: PathPromptOptions,
    ) -> Receiver<Result<Option<Vec<PathBuf>>>> {
        dialog::prompt_for_paths(self.dialog_owner(), &self.foreground_executor, options)
    }

    fn prompt_for_new_path(
        &self,
        directory: &Path,
        suggested_name: Option<&str>,
    ) -> Receiver<Result<Option<PathBuf>>> {
        dialog::prompt_for_new_path(
            self.dialog_owner(),
            &self.foreground_executor,
            directory,
            suggested_name,
        )
    }

    fn reveal_path(&self, path: &Path) {
        if path.as_os_str().is_empty() {
            return;
        }
        let path = path.to_path_buf();
        self.foreground_executor
            .background_executor()
            .spawn(async move {
                open_target_in_explorer(&path)
                    .with_context(|| format!("Revealing path {} in explorer", path.display()))
                    .log_err();
            })
            .detach();
    }

    fn open_with_system(&self, path: &Path) {
        if path.as_os_str().is_empty() {
            return;
        }
        let path = path.to_path_buf();
        self.foreground_executor
            .background_executor()
            .spawn(async move {
                open_target(&path)
                    .with_context(|| format!("Opening {} with system", path.display()))
                    .log_err();
            })
            .detach();
    }

    fn on_quit(&self, callback: Box<dyn FnMut() -> bool>) {
        self.inner.state.callbacks.quit.set(Some(callback));
    }

    fn on_reopen(&self, callback: Box<dyn FnMut()>) {
        self.inner.state.callbacks.reopen.set(Some(callback));
    }

    fn on_system_sleep(&self, callback: Box<dyn FnMut()>) {
        self.inner.state.callbacks.system_sleep.set(Some(callback));
    }

    fn on_system_wake(&self, callback: Box<dyn FnMut()>) {
        self.inner.state.callbacks.system_wake.set(Some(callback));
        let mut notification = self.suspend_resume_notification.borrow_mut();
        if notification.is_none() {
            *notification = unsafe {
                // SAFETY: self.handle is the platform window receiving WM_POWERBROADCAST.
                RegisterSuspendResumeNotification(
                    HANDLE(self.handle.0),
                    DEVICE_NOTIFY_WINDOW_HANDLE,
                )
                .log_err()
            };
        }
    }

    fn power_mode(&self) -> PowerMode {
        if self.inner.state.low_power_mode_enabled.get() {
            PowerMode::LowPower
        } else {
            PowerMode::HighPower
        }
    }

    fn on_power_mode_change(&self, callback: Box<dyn FnMut()>) {
        self.inner
            .state
            .callbacks
            .low_power_mode_change
            .set(Some(callback));
        let mut notification = self.power_saving_notification.borrow_mut();
        if notification.is_none() {
            *notification = unsafe {
                RegisterPowerSettingNotification(
                    HANDLE(self.handle.0),
                    &GUID_POWER_SAVING_STATUS,
                    DEVICE_NOTIFY_WINDOW_HANDLE,
                )
                .log_err()
            };
        }
    }

    fn set_app_identity(&self, identifier: &str, name: &str) {
        // If the process has package identity, it's automatally granted an AUMID by the system.
        if self.has_package_identity {
            return;
        }

        let identifier_utf16 = windows::core::HSTRING::from(identifier);
        // SAFETY: `identifier_utf16` outlives the call and is null-terminated.
        if let Err(error) = unsafe {
            windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID(
                windows::core::PCWSTR(identifier_utf16.as_ptr()),
            )
        } {
            log::warn!("failed to set the process AppUserModelID: {error}");
        }
        *self.app_identity.borrow_mut() = Some((identifier.to_string(), name.to_string()));
    }

    fn show_system_notification(&self, notification: gpui::SystemNotification) {
        let app_identity = self.app_identity.borrow().clone();
        self.system_notifications.borrow_mut().show(
            self.has_package_identity,
            app_identity,
            notification,
        );
    }

    fn dismiss_system_notification(&self, tag: &str) -> Task<()> {
        self.system_notifications
            .borrow_mut()
            .dismiss(&self.foreground_executor, tag)
    }

    fn on_system_notification_response(
        &self,
        callback: Box<dyn FnMut(gpui::SystemNotificationResponse)>,
    ) {
        self.system_notifications
            .borrow_mut()
            .on_response(&self.foreground_executor, callback);
    }

    fn set_dock_menu(&self, menus: Vec<MenuItem>, _keymap: &Keymap) {
        self.inner
            .state
            .jump_list
            .borrow_mut()
            .update(self.foreground_executor.background_executor(), menus, None)
            .detach();
    }

    fn on_app_menu_action(&self, callback: Box<dyn FnMut(&dyn Action)>) {
        self.inner
            .state
            .callbacks
            .app_menu_action
            .set(Some(callback));
    }

    fn app_path(&self) -> Result<PathBuf> {
        Ok(std::env::current_exe()?)
    }

    // todo(windows)
    fn path_for_auxiliary_executable(&self, _name: &str) -> Result<PathBuf> {
        anyhow::bail!("not yet implemented");
    }

    fn set_cursor_style(&self, style: CursorStyle) {
        let state = &self.inner.state;
        let (previous_style, previous_handle) = state.current_cursor.get();
        if style == previous_style {
            return;
        }
        let Some(handle) = load_cursor(style).log_err() else {
            return;
        };
        state.current_cursor.set((style, handle));
        if handle == previous_handle || !state.cursor_visible.get() {
            return;
        }
        // SAFETY: Only the platform token crosses the queue. Dispatch reads the latest style.
        unsafe {
            PostMessageW(
                Some(self.handle),
                WM_GPUI_CURSOR_STYLE_CHANGED,
                WPARAM(self.inner.validation_number),
                LPARAM(0),
            )
            .log_err();
        }
    }

    fn hide_cursor_until_mouse_moves(&self) {
        if self.inner.state.cursor_visible.replace(false) {
            self.inner.refresh_cursor();
        }
    }

    fn is_cursor_visible(&self) -> bool {
        self.inner.state.cursor_visible.get()
    }

    fn should_auto_hide_scrollbars(&self) -> bool {
        should_auto_hide_scrollbars().log_err().unwrap_or(false)
    }

    fn write_to_clipboard(&self, item: ClipboardItem) {
        write_to_clipboard(item);
    }

    fn read_from_clipboard(&self) -> Option<ClipboardItem> {
        self.inner.read_from_clipboard()
    }

    fn set_clipboard_image_preferences(&self, preferences: ClipboardImagePreferences) {
        self.inner
            .clipboard_image_preferences
            .replace(Some(preferences));
    }

    fn write_credentials(&self, url: &str, username: &str, password: &[u8]) -> Task<Result<()>> {
        // CredWriteW rejects larger blobs with the opaque RPC error
        // 0x800706F7 "The stub received bad data", so fail with a clear
        // message instead.
        if password.len() > CRED_MAX_CREDENTIAL_BLOB_SIZE as usize {
            return Task::ready(Err(anyhow!(
                "credential for {url} is {} bytes, which exceeds the Windows Credential Manager limit of {CRED_MAX_CREDENTIAL_BLOB_SIZE} bytes",
                password.len()
            )));
        }
        let password = password.to_vec();
        let mut username = username.encode_utf16().chain(Some(0)).collect_vec();
        let mut target_name = windows_credentials_target_name(url)
            .encode_utf16()
            .chain(Some(0))
            .collect_vec();
        let executor = self.foreground_executor.background_executor();
        executor.spawn(async move {
            let credentials = CREDENTIALW {
                LastWritten: unsafe { GetSystemTimeAsFileTime() },
                Flags: CRED_FLAGS(0),
                Type: CRED_TYPE_GENERIC,
                TargetName: PWSTR::from_raw(target_name.as_mut_ptr()),
                CredentialBlobSize: password.len() as u32,
                CredentialBlob: password.as_ptr() as *mut _,
                Persist: CRED_PERSIST_LOCAL_MACHINE,
                UserName: PWSTR::from_raw(username.as_mut_ptr()),
                ..CREDENTIALW::default()
            };
            unsafe {
                CredWriteW(&credentials, 0).map_err(|err| {
                    anyhow!(
                        "Failed to write credentials to Windows Credential Manager: {}",
                        err,
                    )
                })?;
            }
            Ok(())
        })
    }

    fn read_credentials(&self, url: &str) -> Task<Result<Option<(String, Vec<u8>)>>> {
        let target_name = windows_credentials_target_name(url)
            .encode_utf16()
            .chain(Some(0))
            .collect_vec();
        let executor = self.foreground_executor.background_executor();
        executor.spawn(async move {
            let mut credentials: *mut CREDENTIALW = std::ptr::null_mut();
            let result = unsafe {
                CredReadW(
                    PCWSTR::from_raw(target_name.as_ptr()),
                    CRED_TYPE_GENERIC,
                    None,
                    &mut credentials,
                )
            };

            if let Err(err) = result {
                // ERROR_NOT_FOUND means the credential doesn't exist.
                // Return Ok(None) to match macOS and Linux behavior.
                if err.code() == ERROR_NOT_FOUND.to_hresult() {
                    return Ok(None);
                }
                return Err(err.into());
            }

            if credentials.is_null() {
                return Ok(None);
            }

            // SAFETY: `CredReadW` succeeded, so this points to a valid `CREDENTIALW` until `CredFree` below.
            let result = unsafe { username_and_password(&*credentials) };
            unsafe { CredFree(credentials as *const _ as _) };
            result.map(Some)
        })
    }

    fn delete_credentials(&self, url: &str) -> Task<Result<()>> {
        let target_name = windows_credentials_target_name(url)
            .encode_utf16()
            .chain(Some(0))
            .collect_vec();
        let executor = self.foreground_executor.background_executor();
        executor.spawn(async move {
            unsafe {
                CredDeleteW(
                    PCWSTR::from_raw(target_name.as_ptr()),
                    CRED_TYPE_GENERIC,
                    None,
                )?
            };
            Ok(())
        })
    }

    fn register_url_scheme(&self, _: &str) -> Task<anyhow::Result<()>> {
        Task::ready(Err(anyhow!("register_url_scheme unimplemented")))
    }

    fn perform_dock_menu_action(&self, action: usize) {
        unsafe {
            PostMessageW(
                Some(self.handle),
                WM_GPUI_DOCK_MENU_ACTION,
                WPARAM(self.inner.validation_number),
                LPARAM(action as isize),
            )
            .log_err();
        }
    }

    fn update_jump_list(
        &self,
        menus: Vec<MenuItem>,
        entries: Vec<SmallVec<[PathBuf; 2]>>,
    ) -> Task<Vec<SmallVec<[PathBuf; 2]>>> {
        self.inner.state.jump_list.borrow_mut().update(
            self.foreground_executor.background_executor(),
            menus,
            Some(entries),
        )
    }
}

impl WindowsPlatformInner {
    pub(crate) fn read_from_clipboard(&self) -> Option<ClipboardItem> {
        let preferences = self.clipboard_image_preferences.borrow().clone();
        read_from_clipboard(preferences.as_ref())
    }

    fn new(context: &PlatformWindowCreateContext, hwnd: HWND) -> Result<Rc<Self>> {
        Ok(Rc::new(Self {
            state: WindowsPlatformState::new()?,
            clipboard_image_preferences: RefCell::default(),
            windows: WindowRegistry::new(context.validation_number),
            shutting_down: Cell::new(false),
            closing_windows: RefCell::default(),
            foreground: ForegroundQueue::new(hwnd, context.validation_number),
            validation_number: context.validation_number,
        }))
    }

    pub(crate) fn cursor_handle(&self) -> Option<HCURSOR> {
        let (_, handle) = self.state.current_cursor.get();
        self.state.cursor_visible.get().then_some(handle)
    }

    /// Returns whether the cursor was hidden before this call.
    pub(crate) fn restore_cursor_visibility(&self) -> bool {
        !self.state.cursor_visible.replace(true)
    }

    fn refresh_cursor(&self) {
        // SAFETY: GetCapture queries the calling UI thread.
        let capture = unsafe { GetCapture() };
        let owner = if capture.is_invalid() {
            let mut point = POINT::default();
            // SAFETY: `point` outlives the write and WindowFromPoint takes it by value.
            unsafe {
                if GetCursorPos(&mut point).is_err() {
                    return;
                }
                WindowFromPoint(point)
            }
        } else {
            capture
        };
        let Some(window) = self.windows.get(owner) else {
            return;
        };
        if capture.is_invalid() && !window.is_hovered() {
            return;
        }
        window.apply_cursor(self.cursor_handle());
    }

    fn translate_accelerator(&self, msg: &MSG) -> bool {
        if msg.message != WM_KEYDOWN && msg.message != WM_SYSKEYDOWN {
            return false;
        }

        self.windows
            .get(msg.hwnd)
            .is_some_and(|window| window.handle_keydown_msg(msg.wParam, msg.lParam) == Some(0))
    }

    /// Calls `project` to project to the corresponding callback field, removes it from callbacks, calls `f` with the callback and then puts the callback back.
    fn with_callback<T>(
        &self,
        project: impl Fn(&PlatformCallbacks) -> &Cell<Option<T>>,
        f: impl FnOnce(&mut T),
    ) {
        let callback = project(&self.state.callbacks).take();
        if let Some(mut callback) = callback {
            f(&mut callback);
            project(&self.state.callbacks).set(Some(callback));
        }
    }

    fn handle_msg(
        self: &Rc<Self>,
        handle: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let handled = match msg {
            WM_GPUI_CURSOR_STYLE_CHANGED
            | WM_GPUI_TASK_DISPATCHED_ON_MAIN_THREAD
            | WM_GPUI_DOCK_MENU_ACTION
            | WM_GPUI_KEYBOARD_LAYOUT_CHANGED => self.handle_gpui_events(msg, wparam, lparam),
            #[cfg(feature = "d3d11")]
            WM_GPUI_FORCE_UPDATE_WINDOW | WM_GPUI_GPU_DEVICE_LOST => {
                self.handle_gpui_events(msg, wparam, lparam)
            }
            WM_POWERBROADCAST => self.handle_power_broadcast(wparam, lparam),
            WM_DISPLAYCHANGE => self.handle_display_change(),
            WM_QUERYENDSESSION => Some(1),
            WM_ENDSESSION if wparam.0 != 0 => self.handle_end_session(),
            _ => None,
        };
        if let Some(result) = handled {
            LRESULT(result)
        } else {
            unsafe { DefWindowProcW(handle, msg, wparam, lparam) }
        }
    }

    fn handle_gpui_events(&self, message: u32, wparam: WPARAM, lparam: LPARAM) -> Option<isize> {
        if wparam.0 != self.validation_number {
            log::error!("Wrong validation number while processing message: {message}");
            return None;
        }
        match message {
            #[cfg(feature = "d3d11")]
            WM_GPUI_FORCE_UPDATE_WINDOW => {
                self.broadcast_recovery_message(message, lparam);
                Some(0)
            }
            WM_GPUI_CURSOR_STYLE_CHANGED => {
                self.refresh_cursor();
                Some(0)
            }
            WM_GPUI_TASK_DISPATCHED_ON_MAIN_THREAD => {
                self.foreground
                    .handle_wake(Duration::from_millis(10), || self.pump_paint_and_input());
                Some(0)
            }
            WM_GPUI_DOCK_MENU_ACTION => self.handle_dock_action_event(lparam.0 as _),
            WM_GPUI_KEYBOARD_LAYOUT_CHANGED => self.handle_keyboard_layout_change(),
            #[cfg(feature = "d3d11")]
            WM_GPUI_GPU_DEVICE_LOST => self.handle_device_lost(lparam),
            _ => unreachable!(),
        }
    }

    fn handle_display_change(self: &Rc<Self>) -> Option<isize> {
        // Broadcasts can be delivered while the app is mid-update, e.g. inside a
        // COM call, so run the callback from a foreground task instead.
        let this = self.clone();
        self.foreground
            .executor()
            .spawn(async move {
                this.with_callback(
                    |callbacks| &callbacks.displays_changed,
                    |callback| callback(),
                )
            })
            .detach();
        Some(0)
    }

    fn handle_end_session(&self) -> Option<isize> {
        let mut shutdown_completed = false;
        self.with_callback(
            |callbacks| &callbacks.quit,
            |callback| shutdown_completed = callback(),
        );
        log::logger().flush();
        if shutdown_completed {
            std::process::exit(0);
        }

        // Shutdown couldn't run synchronously, since the AppCell is already borrowed.
        // Windows may terminate the application as soon as we return from this handler, but if we post a WM_QUIT message now,
        // we may get to gracefully shut down the app before we're terminated by the OS.
        unsafe { PostQuitMessage(0) };
        Some(0)
    }

    fn dispatch_next_message(&self) -> bool {
        let mut msg = MSG::default();
        // SAFETY: msg is writable and belongs to the calling thread.
        if !unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
            return false;
        }
        self.dispatch_message(&msg);
        true
    }

    fn dispatch_message(&self, msg: &MSG) {
        if self.translate_accelerator(msg) {
            return;
        }
        // SAFETY: The message was retrieved on this thread and is still live.
        unsafe {
            _ = TranslateMessage(msg);
            DispatchMessageW(msg);
        }
    }

    fn shutdown(&self) {
        self.shutting_down.set(true);
        self.with_callback(
            |callbacks| &callbacks.quit,
            |callback| {
                callback();
            },
        );

        // A native dialog can synchronously message its owner while cancelling.
        // Keep servicing those messages until the foreground tasks destroy their HWNDs.
        loop {
            let Some(task) = self.closing_windows.borrow_mut().pop() else {
                return;
            };
            while !task.is_ready() {
                self.dispatch_next_message();
            }
        }
    }

    pub(crate) fn track_window_destruction(&self, destruction: Task<()>) {
        let mut closing = self.closing_windows.borrow_mut();
        if !self.shutting_down.get() {
            closing.retain(|task| !task.is_ready());
        }
        closing.push(destruction);
    }

    fn pump_paint_and_input(&self) {
        let mut msg = MSG::default();
        // SAFETY: PeekMessageW writes a message from this UI thread's queue.
        let peek = |msg: &mut MSG, kind| unsafe {
            PeekMessageW(msg, None, 0, 0, PM_REMOVE | kind).as_bool()
        };
        // Posted wakes take priority over paint messages. Give one paint a turn
        // before draining input and returning to the main loop.
        if peek(&mut msg, PM_QS_PAINT) {
            self.dispatch_message(&msg);
        }
        while peek(&mut msg, PM_QS_INPUT) {
            self.dispatch_message(&msg);
        }
    }

    pub(crate) fn drain_during_resize(&self) {
        self.foreground.drain_during_resize();
    }

    fn handle_dock_action_event(&self, action_idx: usize) -> Option<isize> {
        let Some(action) = self.state.jump_list.borrow().action(action_idx) else {
            log::error!("Dock menu for index {action_idx} not found");
            return Some(1);
        };
        self.with_callback(
            |callbacks| &callbacks.app_menu_action,
            |callback| callback(&*action),
        );
        Some(0)
    }

    fn handle_keyboard_layout_change(&self) -> Option<isize> {
        self.with_callback(
            |callbacks| &callbacks.keyboard_layout_change,
            |callback| callback(),
        );
        Some(0)
    }

    fn handle_power_broadcast(self: &Rc<Self>, wparam: WPARAM, lparam: LPARAM) -> Option<isize> {
        let event = wparam.0 as u32;
        let project: fn(&PlatformCallbacks) -> &Cell<Option<Box<dyn FnMut()>>> = match event {
            PBT_APMSUSPEND => |callbacks| &callbacks.system_sleep,
            PBT_APMRESUMEAUTOMATIC => |callbacks| &callbacks.system_wake,
            // The setting behind `lparam` is only valid during this broadcast,
            // so it is read now and only the callback runs later.
            PBT_POWERSETTINGCHANGE => match unsafe { power_saving_status(lparam) } {
                Some(enabled) if self.state.low_power_mode_enabled.replace(enabled) != enabled => {
                    |callbacks| &callbacks.low_power_mode_change
                }
                _ => return Some(1),
            },
            _ => return Some(1),
        };
        // Broadcasts can be delivered while the app is mid-update, e.g. inside a
        // COM call, so run the callback from a foreground task instead. As on
        // macOS, this means the system no longer waits for the sleep callback.
        let this = self.clone();
        self.foreground
            .executor()
            .spawn(async move { this.with_callback(project, |callback| callback()) })
            .detach();
        Some(1)
    }

    #[cfg(feature = "d3d11")]
    fn handle_device_lost(&self, lparam: LPARAM) -> Option<isize> {
        let graphics = unsafe { (lparam.0 as *const GraphicsSession).as_ref()? };
        // A detached monitor can finish recovery after a new session has started.
        if !matches!(
            self.state.graphics.borrow().as_ref(),
            Some(WindowGraphics::D3D11(active)) if active.same_session(graphics)
        ) {
            return Some(0);
        }
        self.state
            .graphics
            .replace(Some(WindowGraphics::D3D11(graphics.clone())));
        self.broadcast_recovery_message(WM_GPUI_GPU_DEVICE_LOST, lparam);
        Some(0)
    }

    #[cfg(feature = "d3d11")]
    fn broadcast_recovery_message(&self, message: u32, lparam: LPARAM) {
        self.windows.for_each_live_window(|hwnd| {
            // SAFETY: The monitor keeps the recovery payload alive until synchronous dispatch returns.
            unsafe {
                SendMessageW(
                    hwnd,
                    message,
                    Some(WPARAM(self.validation_number)),
                    Some(lparam),
                )
            };
        });
    }
}

unsafe fn power_saving_status(lparam: LPARAM) -> Option<bool> {
    let setting = unsafe { (lparam.0 as *const POWERBROADCAST_SETTING).as_ref()? };
    if setting.PowerSetting != GUID_POWER_SAVING_STATUS || setting.DataLength != 4 {
        return None;
    }
    let data = unsafe {
        std::ptr::addr_of!(setting.Data)
            .cast::<u32>()
            .read_unaligned()
    };
    match data {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    }
}

impl Drop for WindowsPlatform {
    fn drop(&mut self) {
        if let Some(stop) = self.vsync_stop.borrow_mut().take() {
            stop.store(true, Ordering::Release);
        }
        unsafe {
            if let Some(notification) = self.suspend_resume_notification.borrow_mut().take() {
                // SAFETY: notification was returned by RegisterSuspendResumeNotification.
                UnregisterSuspendResumeNotification(notification).log_err();
            }
            if let Some(notification) = self.power_saving_notification.borrow_mut().take() {
                UnregisterPowerSettingNotification(notification).log_err();
            }
            DestroyWindow(self.handle)
                .context("Destroying platform window")
                .log_err();
            OleUninitialize();
        }
    }
}

struct PlatformWindowCreateContext {
    inner: Option<Result<Rc<WindowsPlatformInner>>>,
    validation_number: usize,
}

fn has_package_identity() -> bool {
    let mut package_full_name_length = 0;
    let result = unsafe {
        windows::Win32::Storage::Packaging::Appx::GetCurrentPackageFullName(
            &mut package_full_name_length,
            None,
        )
    };
    if result == ERROR_INSUFFICIENT_BUFFER {
        true
    } else if result == APPMODEL_ERROR_NO_PACKAGE {
        false
    } else {
        log::warn!("failed to determine whether the process has package identity: {result:?}");
        false
    }
}

fn open_target(target: impl AsRef<OsStr>) -> Result<()> {
    let target = target.as_ref();
    let ret = unsafe {
        ShellExecuteW(
            None,
            windows::core::w!("open"),
            &HSTRING::from(target),
            None,
            None,
            SW_SHOWDEFAULT,
        )
    };
    if ret.0 as isize <= 32 {
        Err(anyhow::anyhow!(
            "Unable to open target: {}",
            std::io::Error::last_os_error()
        ))
    } else {
        Ok(())
    }
}

fn open_target_in_explorer(target: &Path) -> Result<()> {
    let dir = target.parent().context("No parent folder found")?;
    let desktop = unsafe { SHGetDesktopFolder()? };

    let mut dir_item = std::ptr::null_mut();
    unsafe {
        desktop.ParseDisplayName(
            HWND::default(),
            None,
            &HSTRING::from(dir),
            None,
            &mut dir_item,
            std::ptr::null_mut(),
        )?;
    }

    let mut file_item = std::ptr::null_mut();
    unsafe {
        desktop.ParseDisplayName(
            HWND::default(),
            None,
            &HSTRING::from(target),
            None,
            &mut file_item,
            std::ptr::null_mut(),
        )?;
    }

    let highlight = [file_item as *const _];
    unsafe { SHOpenFolderAndSelectItems(dir_item as _, Some(&highlight), 0) }.or_else(|err| {
        if err.code().0 == ERROR_FILE_NOT_FOUND.0 as i32 {
            // On some systems, the above call mysteriously fails with "file not
            // found" even though the file is there.  In these cases, ShellExecute()
            // seems to work as a fallback (although it won't select the file).
            open_target(dir).context("Opening target parent folder")
        } else {
            Err(anyhow::anyhow!("Can not open target path: {}", err))
        }
    })
}

fn load_icon() -> Result<HICON> {
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    let module = unsafe { GetModuleHandleW(None).context("unable to get module handle")? };
    let handle = unsafe {
        LoadImageW(
            Some(module.into()),
            windows::core::PCWSTR(1 as _),
            IMAGE_ICON,
            0,
            0,
            LR_DEFAULTSIZE | LR_SHARED,
        )
        .context("unable to load icon file")?
    };
    Ok(HICON(handle.0))
}

/// `windows-core` caches agile WinRT factories for the process lifetime but
/// doesn't keep COM alive if OLE is already initialized on first activation.
/// Without a persistent MTA, the last `OleUninitialize` can unload the DLL
/// behind a cached factory. Establish the MTA before allowing any activation:
/// pinning it later cannot repair a stale pointer.
/// See https://github.com/microsoft/windows-rs/issues/1169.
fn keep_winrt_factories_loaded() -> Result<()> {
    static PINNED: Mutex<bool> = Mutex::new(false);

    let mut pinned = PINNED.lock();
    if !*pinned {
        // SAFETY: This runs during platform startup, outside DllMain and process
        // shutdown. We intentionally never decrement the MTA usage count so it
        // outlives every platform, just like the cached factories.
        unsafe { CoIncrementMTAUsage() }.context("unable to keep WinRT factories loaded")?;
        *pinned = true;
    }
    Ok(())
}

#[inline]
fn should_auto_hide_scrollbars() -> Result<bool> {
    let ui_settings = UISettings::new()?;
    Ok(ui_settings.AutoHideScrollBars()?)
}

/// Checks that this process can show windows in the session `environment` names.
fn check_can_show_windows(environment: &GraphicalEnvironment) -> Result<()> {
    let current = GraphicalEnvironment::detect().session_id;
    if let (Some(requested), Some(current)) = (environment.session_id, current)
        && requested != current
    {
        return Err(anyhow!(
            "windows can only be shown in this process's session ({current}), not session \
             {requested}"
        ));
    }
    if !is_window_station_visible() {
        return Err(anyhow!(
            "this process's window station is not interactive, so it can't show windows"
        ));
    }
    Ok(())
}

/// Whether this process's window station has a visible desktop. A service's, or an SSH login's,
/// doesn't.
fn is_window_station_visible() -> bool {
    use windows::Win32::System::StationsAndDesktops::{
        GetProcessWindowStation, GetUserObjectInformationW, UOI_FLAGS, USEROBJECTFLAGS,
    };

    let Ok(station) = (unsafe { GetProcessWindowStation() }) else {
        return false;
    };
    let mut flags = USEROBJECTFLAGS::default();
    // SAFETY: `flags` is valid for writes of the size passed.
    let result = unsafe {
        GetUserObjectInformationW(
            HANDLE(station.0),
            UOI_FLAGS,
            Some(&mut flags as *mut USEROBJECTFLAGS as *mut std::ffi::c_void),
            std::mem::size_of::<USEROBJECTFLAGS>() as u32,
            None,
        )
    };
    result.is_ok() && flags.dwFlags & WSF_VISIBLE as u32 != 0
}

const PLATFORM_WINDOW_CLASS_NAME: PCWSTR = w!("Zed::PlatformWindow");

fn register_platform_window_class() {
    let wc = WNDCLASSW {
        lpfnWndProc: Some(window_procedure),
        lpszClassName: PCWSTR(PLATFORM_WINDOW_CLASS_NAME.as_ptr()),
        ..Default::default()
    };
    unsafe { RegisterClassW(&wc) };
}

unsafe extern "system" fn window_procedure(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        let params = unsafe { &*(lparam.0 as *const CREATESTRUCTW) };
        let creation_context = params.lpCreateParams as *mut PlatformWindowCreateContext;
        let creation_context = unsafe { &mut *creation_context };

        return match WindowsPlatformInner::new(creation_context, hwnd) {
            Ok(inner) => {
                let weak = Box::new(Rc::downgrade(&inner));
                unsafe { set_window_long(hwnd, GWLP_USERDATA, Box::into_raw(weak) as isize) };
                creation_context.inner = Some(Ok(inner));
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            Err(error) => {
                creation_context.inner = Some(Err(error));
                LRESULT(0)
            }
        };
    }

    let ptr = get_window_long(hwnd, GWLP_USERDATA) as *mut Weak<WindowsPlatformInner>;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let inner = unsafe { &*ptr };
    let result = if let Some(inner) = inner.upgrade() {
        if cfg!(debug_assertions) {
            let inner = std::panic::AssertUnwindSafe(inner);
            match std::panic::catch_unwind(|| { inner }.handle_msg(hwnd, msg, wparam, lparam)) {
                Ok(result) => result,
                Err(_) => std::process::abort(),
            }
        } else {
            inner.handle_msg(hwnd, msg, wparam, lparam)
        }
    } else {
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    };

    if msg == WM_NCDESTROY {
        unsafe { set_window_long(hwnd, GWLP_USERDATA, 0) };
        unsafe { drop(Box::from_raw(ptr)) };
    }

    result
}

/// Copies the username and secret out of a credential returned by `CredReadW`.
///
/// Both `UserName` and `CredentialBlob` are optional in Credential Manager and
/// come back as null pointers when absent, so they are treated as empty here.
///
/// # Safety
///
/// A non-null `UserName` must point to a NUL-terminated wide string and a
/// non-null `CredentialBlob` must be readable for `CredentialBlobSize` bytes,
/// as is the case for credentials returned by `CredReadW`.
unsafe fn username_and_password(credential: &CREDENTIALW) -> Result<(String, Vec<u8>)> {
    let username = if credential.UserName.is_null() {
        String::new()
    } else {
        // SAFETY: guaranteed by the caller.
        unsafe { credential.UserName.to_string()? }
    };
    let password = if credential.CredentialBlob.is_null() {
        Vec::new()
    } else {
        // SAFETY: guaranteed by the caller.
        unsafe {
            std::slice::from_raw_parts(
                credential.CredentialBlob,
                credential.CredentialBlobSize as usize,
            )
        }
        .to_vec()
    };
    Ok((username, password))
}

#[cfg(test)]
mod tests {
    use std::ffi::{OsStr, OsString};

    use crate::clipboard::{read_raw_clipboard_text, write_to_clipboard};
    use gpui::ClipboardItem;
    use windows::Win32::Security::Credentials::{
        CRED_PERSIST_SESSION, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree, CredReadW,
        CredWriteW,
    };
    use windows::core::{PCWSTR, PWSTR};

    use super::{encode_restart_arguments, username_and_password};

    #[test]
    fn foreground_wakes_coalesce_across_resize_and_repost_after_yield() -> anyhow::Result<()> {
        use crate::messages::WM_GPUI_TASK_DISPATCHED_ON_MAIN_THREAD as WAKE;
        use std::{cell::Cell, rc::Rc, time::Duration};
        use windows::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, MSG, PM_REMOVE, PeekMessageW,
        };

        let platform = super::WindowsPlatform::new(true)?;
        let queue = &platform.inner.foreground;
        let completed = Rc::new(Cell::new(0));
        let enqueue = {
            let executor = platform.foreground_executor.clone();
            let completed = completed.clone();
            move || {
                let completed = completed.clone();
                executor
                    .spawn(async move {
                        completed.set(completed.get() + 1);
                    })
                    .detach();
            }
        };
        let take_wake = || {
            let mut msg = MSG::default();
            // SAFETY: Only remove wake messages for this thread's live platform window.
            unsafe { PeekMessageW(&mut msg, Some(platform.handle), WAKE, WAKE, PM_REMOVE) }
                .as_bool()
                .then_some(msg)
        };

        enqueue();
        enqueue();
        platform.inner.drain_during_resize();
        assert_eq!(completed.get(), 2);
        enqueue();
        assert!(take_wake().is_some());
        assert!(take_wake().is_none());

        let mut yielded = false;
        queue.handle_wake(Duration::ZERO, || {
            yielded = true;
            enqueue();
            assert!(take_wake().is_none());
        });
        assert!(yielded);
        assert_eq!(completed.get(), 2);
        assert!(take_wake().is_some());
        assert!(take_wake().is_none());

        queue.after_empty_pop.set(Some(Box::new(enqueue.clone())));
        queue.handle_wake(Duration::MAX, || unreachable!());
        assert_eq!(completed.get(), 5);
        assert!(take_wake().is_none());

        enqueue();
        let wake = take_wake().expect("idle queue did not post a wake");
        let mut invalid = wake;
        invalid.wParam.0 ^= 1;
        // SAFETY: Both messages target the live platform HWND on its owner thread.
        // Only the scalar validation token differs.
        unsafe { DispatchMessageW(&invalid) };
        assert_eq!(completed.get(), 5);
        // SAFETY: Dispatch the original wake and any budget-driven reposts on this UI thread.
        unsafe {
            DispatchMessageW(&wake);
            while let Some(reposted) = take_wake() {
                DispatchMessageW(&reposted);
            }
        }
        assert_eq!(completed.get(), 6);
        Ok(())
    }

    #[test]
    fn quitting_with_an_open_window_releases_it() -> anyhow::Result<()> {
        use std::{cell::RefCell, rc::Rc};

        use anyhow::Context as _;
        use gpui::{AppContext, Application, Empty, WindowOptions};
        use windows::Win32::UI::WindowsAndMessaging::IsWindow;

        use super::WindowsPlatform;

        enum QuitScenario {
            OpenWindow,
            ClosingWindowWithDialog,
        }

        let _desktop = WindowsPlatform::lock_desktop_for_test();
        for scenario in [
            QuitScenario::OpenWindow,
            QuitScenario::ClosingWindowWithDialog,
        ] {
            let platform = Rc::new(WindowsPlatform::for_window_tests()?);
            let weak_platform = Rc::downgrade(&platform);
            let outcome = Rc::new(RefCell::new(None));
            Application::with_platform(platform.clone()).run({
                let outcome = outcome.clone();
                move |cx| {
                    let options = WindowOptions {
                        show: false,
                        ..Default::default()
                    };
                    let window = cx.open_window(options, |_, cx| cx.new(|_| Empty));
                    cx.spawn(async move |cx| {
                        let result: anyhow::Result<_> = async {
                            let handle = window.await?;
                            let windows = &platform.inner.windows;
                            let mut hwnd = None;
                            windows.for_each_live_window(|handle| hwnd = Some(handle));
                            let hwnd = hwnd.context("no registered window")?;
                            let inner = windows.get(hwnd).context("missing native window")?;
                            let vsync = windows
                                .vsync_windows()
                                .upgrade()
                                .context("missing vsync list")?;
                            anyhow::ensure!(vsync.contains(hwnd), "window missing from vsync");
                            let dialog = match scenario {
                                QuitScenario::OpenWindow => None,
                                QuitScenario::ClosingWindowWithDialog => {
                                    let dialog =
                                        hold_dialog_until_quit(inner.dialog_owner.clone(), cx)
                                            .await?;
                                    handle.update(cx, |_, window, _| window.remove_window())?;
                                    // SAFETY: IsWindow checks the handle without dereferencing it.
                                    anyhow::ensure!(
                                        unsafe { IsWindow(Some(hwnd)) }.as_bool(),
                                        "dialog lost its owner"
                                    );
                                    anyhow::ensure!(
                                        windows.get(hwnd).is_none(),
                                        "closing window still registered"
                                    );
                                    anyhow::ensure!(
                                        !vsync.contains(hwnd),
                                        "closing window still receives vsync"
                                    );
                                    Some(dialog)
                                }
                            };
                            Ok((hwnd, Rc::downgrade(&inner), dialog))
                        }
                        .await;
                        *outcome.borrow_mut() = Some(result);
                        cx.update(|cx| cx.quit());
                    })
                    .detach();
                }
            });

            let (hwnd, window, dialog) = outcome.take().context("launch task did not run")??;
            assert!(
                weak_platform.upgrade().is_none(),
                "platform retained after quit"
            );
            assert!(window.upgrade().is_none(), "window retained after quit");
            // SAFETY: IsWindow checks the handle without dereferencing it.
            assert!(
                !unsafe { IsWindow(Some(hwnd)) }.as_bool(),
                "native window retained after quit"
            );
            if let Some(mut dialog) = dialog {
                assert!(dialog.try_recv()?.is_some(), "dialog did not finish");
            }
        }
        Ok(())
    }

    async fn hold_dialog_until_quit(
        owner: std::rc::Rc<crate::dialog::DialogOwner>,
        cx: &mut gpui::AsyncApp,
    ) -> anyhow::Result<futures::channel::oneshot::Receiver<anyhow::Result<()>>> {
        use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WM_NULL};

        let (started, active) = futures::channel::oneshot::channel();
        let (finish, quitting) = std::sync::mpsc::channel();
        let dialog =
            crate::dialog::show_dialog(Some(owner), cx.foreground_executor(), move |hwnd| {
                started.send(()).unwrap();
                quitting.recv()?;
                // SAFETY: the dialog holds its owner alive. Like a modal loop, it needs
                // the foreground thread to service a synchronous message before returning.
                unsafe { SendMessageW(hwnd, WM_NULL, None, None) };
                Ok(())
            });
        active.await?;
        cx.update(|cx| {
            cx.on_app_quit(move |_| {
                finish.send(()).unwrap();
                async {}
            })
            .detach();
        });
        Ok(dialog)
    }

    /// A window activated while its accessibility adapter is in use, as when a screen reader
    /// asks for the tree just as the window comes up, still tells the adapter, so the screen
    /// reader finds the focused element.
    #[test]
    fn test_activation_reaches_a_busy_accessibility_adapter() -> anyhow::Result<()> {
        use std::{cell::RefCell, rc::Rc};

        use anyhow::Context as _;
        use gpui::{Application, Empty, WindowOptions, prelude::*};
        use raw_window_handle::{HasWindowHandle as _, RawWindowHandle};
        use windows::Win32::{
            Foundation::{HWND, LPARAM, WPARAM},
            System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance},
            System::Variant::VARIANT,
            UI::{
                Accessibility::{
                    CUIAutomation, IUIAutomation, TreeScope_Subtree, UIA_HasKeyboardFocusPropertyId,
                },
                WindowsAndMessaging::{
                    PostQuitMessage, SendMessageW, WA_ACTIVE, WA_INACTIVE, WM_ACTIVATE,
                },
            },
        };

        use super::WindowsPlatform;
        use crate::util::ComApartment;

        /// Whether a UI Automation client, asking from another thread as screen readers do,
        /// finds any element in the window with the keyboard focus.
        fn screen_reader_finds_focus(hwnd: isize) -> anyhow::Result<bool> {
            let _com = ComApartment::new(COINIT_MULTITHREADED)?;
            // SAFETY: COM is initialized on this thread, and the window stays open while the
            // UI thread waits for this thread's answer.
            unsafe {
                let automation: IUIAutomation =
                    CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
                let window = automation.ElementFromHandle(HWND(hwnd as _))?;
                let has_focus = automation.CreatePropertyCondition(
                    UIA_HasKeyboardFocusPropertyId,
                    &VARIANT::from(true),
                )?;
                Ok(window.FindAll(TreeScope_Subtree, &has_focus)?.Length()? > 0)
            }
        }

        let _desktop = WindowsPlatform::lock_desktop_for_test();
        let platform = Rc::new(WindowsPlatform::for_window_tests()?);
        let outcome = Rc::new(RefCell::new(None));
        Application::with_platform(platform.clone()).run({
            let outcome = outcome.clone();
            move |cx| {
                // Keep the window hidden so only the test sends WM_ACTIVATE.
                let options = WindowOptions {
                    show: false,
                    focus: false,
                    ..Default::default()
                };
                let window = cx.open_window(options, |_, cx| cx.new(|_| Empty));
                cx.spawn(async move |cx| {
                    let window = window.await;
                    let result = async {
                        let window = window
                            .as_ref()
                            .map_err(|error| anyhow::anyhow!("{error}"))?;
                        let hwnd = window.update(cx, |_, window, _| {
                            match window.window_handle().map(|handle| handle.as_raw()) {
                                Ok(RawWindowHandle::Win32(handle)) => Some(handle.hwnd.get()),
                                _ => None,
                            }
                        })?;
                        let hwnd = hwnd.context("window has no HWND")?;
                        let inner = platform
                            .window_for_test(HWND(hwnd as _))
                            .context("no window state for the HWND")?;
                        let activate = |state: u32| {
                            // SAFETY: `hwnd` is the window just opened, which is still open.
                            unsafe {
                                SendMessageW(
                                    HWND(hwnd as _),
                                    WM_ACTIVATE,
                                    Some(WPARAM(state as usize)),
                                    Some(LPARAM(0)),
                                )
                            };
                        };
                        {
                            // Let the activation tasks run while the adapter is still busy,
                            // without recursively polling the foreground executor.
                            let _in_use = inner.hold_accessibility_adapter();
                            activate(WA_INACTIVE);
                            cx.spawn(async |_| {}).await;
                            activate(WA_ACTIVE);
                            cx.spawn(async |_| {}).await;
                        }
                        cx.background_executor()
                            .dedicated()
                            .name("screen-reader")
                            .spawn(move |_| async move { screen_reader_finds_focus(hwnd) })
                            .await
                    }
                    .await;
                    *outcome.borrow_mut() = Some(result);
                    // Destroy the window before the thread ends, so no message reaches its
                    // accessibility adapter while thread-locals are torn down. Removing the
                    // last window ends the app.
                    match window {
                        Ok(window) => {
                            gpui_util::ResultExt::log_err(
                                window.update(cx, |_, window, _| window.remove_window()),
                            );
                        }
                        // SAFETY: called on the thread whose message loop `run` drives.
                        Err(_) => unsafe { PostQuitMessage(0) },
                    }
                })
                .detach();
            }
        });

        let found_focus = outcome.take().context("launch task did not run")??;
        assert!(found_focus, "the screen reader found no focused element");
        Ok(())
    }

    #[test]
    fn test_read_credential_with_username() {
        assert_eq!(
            round_trip_credential(Some("alice"), b"secret"),
            ("alice".to_string(), b"secret".to_vec())
        );
    }

    #[test]
    fn test_read_credential_without_username() {
        assert_eq!(
            round_trip_credential(None, b"secret"),
            (String::new(), b"secret".to_vec())
        );
    }

    fn round_trip_credential(username: Option<&str>, secret: &[u8]) -> (String, Vec<u8>) {
        let mut target_name: Vec<u16> = format!(
            "zed-test-{}-{}",
            std::process::id(),
            username.unwrap_or_default()
        )
        .encode_utf16()
        .chain(Some(0))
        .collect();
        let mut username: Vec<u16> = username
            .map(|username| username.encode_utf16().chain(Some(0)).collect())
            .unwrap_or_default();
        let mut secret = secret.to_vec();
        let credential = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: PWSTR::from_raw(target_name.as_mut_ptr()),
            CredentialBlobSize: secret.len() as u32,
            CredentialBlob: secret.as_mut_ptr(),
            Persist: CRED_PERSIST_SESSION,
            UserName: if username.is_empty() {
                PWSTR::null()
            } else {
                PWSTR::from_raw(username.as_mut_ptr())
            },
            ..CREDENTIALW::default()
        };
        let target_name = PCWSTR::from_raw(target_name.as_ptr());
        unsafe { CredWriteW(&credential, 0) }.unwrap();

        let mut credentials: *mut CREDENTIALW = std::ptr::null_mut();
        unsafe { CredReadW(target_name, CRED_TYPE_GENERIC, None, &mut credentials) }.unwrap();
        let result = unsafe { username_and_password(&*credentials) };
        unsafe { CredFree(credentials as *const _ as _) };
        unsafe { CredDeleteW(target_name, CRED_TYPE_GENERIC, None) }.unwrap();
        result.unwrap()
    }

    #[test]
    fn test_broadcasts_run_callbacks_from_message_loop() {
        use super::WindowsPlatform;
        use gpui::{Platform as _, PowerMode};
        use std::{cell::RefCell, rc::Rc};
        use windows::{
            Win32::{
                Foundation::{LPARAM, WPARAM},
                System::SystemServices::GUID_POWER_SAVING_STATUS,
                UI::WindowsAndMessaging::{
                    DispatchMessageW, MSG, PBT_APMRESUMEAUTOMATIC, PBT_APMSUSPEND,
                    PBT_POWERSETTINGCHANGE, PM_REMOVE, PeekMessageW, SendMessageW,
                    WM_DISPLAYCHANGE, WM_POWERBROADCAST,
                },
            },
            core::GUID,
        };

        // `POWERBROADCAST_SETTING` with room for the 4-byte power saving status.
        #[repr(C)]
        struct PowerSavingStatus {
            power_setting: GUID,
            data_length: u32,
            data: u32,
        }
        let power_saving_status = |enabled: bool| PowerSavingStatus {
            power_setting: GUID_POWER_SAVING_STATUS,
            data_length: 4,
            data: enabled as u32,
        };

        let platform = WindowsPlatform::new(true).unwrap();
        let events = Rc::new(RefCell::new(Vec::new()));
        // Set directly rather than through `Platform`, so no real power
        // notifications are registered while the test runs.
        let callbacks = &platform.inner.state.callbacks;
        for (callback, name) in [
            (&callbacks.system_sleep, "sleep"),
            (&callbacks.system_wake, "wake"),
            (&callbacks.low_power_mode_change, "power mode"),
            (&callbacks.displays_changed, "displays"),
        ] {
            let events = events.clone();
            callback.set(Some(Box::new(move || events.borrow_mut().push(name))));
        }

        let send = |message: u32, wparam: usize, lparam: isize| unsafe {
            SendMessageW(
                platform.handle,
                message,
                Some(WPARAM(wparam)),
                Some(LPARAM(lparam)),
            )
            .0
        };
        let broadcast = |event: u32, lparam: isize| send(WM_POWERBROADCAST, event as usize, lparam);
        let initially_low_power = platform.power_mode() == PowerMode::LowPower;
        assert_eq!(broadcast(PBT_APMSUSPEND, 0), 1);
        assert_eq!(broadcast(PBT_APMRESUMEAUTOMATIC, 0), 1);
        let mut status = power_saving_status(!initially_low_power);
        assert_eq!(
            broadcast(PBT_POWERSETTINGCHANGE, &raw const status as isize),
            1
        );
        // The setting is only valid during the broadcast, so a later read
        // would see this instead.
        std::hint::black_box(&mut status).data = u32::MAX;
        let unchanged = power_saving_status(!initially_low_power);
        assert_eq!(
            broadcast(PBT_POWERSETTINGCHANGE, &raw const unchanged as isize),
            1
        );

        assert_eq!(send(WM_DISPLAYCHANGE, 32, 0), 0);

        assert!(events.borrow().is_empty());
        assert_eq!(
            platform.power_mode() == PowerMode::LowPower,
            !initially_low_power
        );

        let mut message = MSG::default();
        while unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
            unsafe { DispatchMessageW(&message) };
        }
        assert_eq!(
            *events.borrow(),
            ["sleep", "wake", "power mode", "displays"]
        );
        assert_eq!(
            platform.power_mode() == PowerMode::LowPower,
            !initially_low_power
        );
    }

    #[test]
    fn test_encode_restart_arguments() {
        assert_eq!(encode_restart_arguments(&[]), OsStr::new(""));
        assert_eq!(
            encode_restart_arguments(&[
                OsString::from("--user-data-dir"),
                OsString::from(r"C:\Zed Data"),
            ]),
            OsStr::new(r#""--user-data-dir" "C:\Zed Data""#)
        );
        assert_eq!(
            encode_restart_arguments(&[OsString::from(r"C:\")]),
            OsStr::new(r#""C:\\""#)
        );
    }

    #[test]
    fn test_clipboard() {
        let read_from_clipboard = || crate::clipboard::read_from_clipboard(None);
        let item = ClipboardItem::new_string("你好，我是张小白".to_string());
        write_to_clipboard(item.clone());
        assert_eq!(read_from_clipboard(), Some(item));

        let item = ClipboardItem::new_string("12345".to_string());
        write_to_clipboard(item.clone());
        assert_eq!(read_from_clipboard(), Some(item));

        let item = ClipboardItem::new_string_with_json_metadata("abcdef".to_string(), vec![3, 4]);
        write_to_clipboard(item.clone());
        assert_eq!(read_from_clipboard(), Some(item));

        let item =
            ClipboardItem::new_string_with_json_metadata("before\0after".to_string(), vec![12]);
        write_to_clipboard(item);
        assert_eq!(
            read_from_clipboard(),
            Some(ClipboardItem::new_string_with_json_metadata(
                "before after".to_string(),
                vec![12],
            )),
        );

        let item = ClipboardItem::new_string_with_json_metadata("a\nb\nc".to_string(), vec![5]);
        write_to_clipboard(item.clone());
        assert_eq!(read_raw_clipboard_text().as_deref(), Some("a\r\nb\r\nc"));
        assert_eq!(read_from_clipboard(), Some(item));

        let item =
            ClipboardItem::new_string_with_json_metadata("a\r\nb\nc\rd".to_string(), vec![6]);
        write_to_clipboard(item);
        assert_eq!(read_raw_clipboard_text().as_deref(), Some("a\r\nb\r\nc\rd"));
        assert_eq!(
            read_from_clipboard(),
            Some(ClipboardItem::new_string_with_json_metadata(
                "a\nb\nc\rd".to_string(),
                vec![6],
            )),
        );
    }

    #[test]
    #[allow(clippy::disallowed_methods)]
    fn test_winrt_factories_survive_sequential_platform_lifetimes() {
        const CHILD_ENV: &str = "GPUI_WINRT_FACTORY_CHILD";
        const COMPLETED: &str = "Both WinRT platform lifetimes completed";

        if std::env::var_os(CHILD_ENV).is_some() {
            for _ in 0..2 {
                let _platform =
                    super::WindowsPlatform::new(true).expect("WindowsPlatform::new(true)");
                // Release UISettings before teardown, leaving only the cached factory.
                super::should_auto_hide_scrollbars().expect("read scrollbar settings");
            }
            println!("{COMPLETED}");
            return;
        }

        let exe = std::env::current_exe().expect("current test executable path");
        let output = super::new_std_command(&exe)
            .args([
                "--exact",
                "platform::tests::test_winrt_factories_survive_sequential_platform_lifetimes",
                "--nocapture",
            ])
            .env(CHILD_ENV, "1")
            .output()
            .expect("failed to spawn isolated child test process");

        // libtest also exits successfully when the exact filter matches no tests.
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains(COMPLETED),
            "child test did not complete (status {:?})\nstdout:\n{stdout}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stderr),
        );
    }
}
