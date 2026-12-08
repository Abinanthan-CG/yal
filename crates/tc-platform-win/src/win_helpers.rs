//! Shared internal Win32 helpers consolidated across `tc-platform-win`.

use std::ffi::c_void;
use std::io::Write;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Mutex, MutexGuard, Once};
use std::thread::JoinHandle;

use windows::core::{BOOL, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    GetLastError, ERROR_ALREADY_EXISTS, ERROR_CLASS_ALREADY_EXISTS, ERROR_SUCCESS, HINSTANCE, HWND,
    LPARAM, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    DeleteDC, DeleteObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, HDC, HGDIOBJ,
};
use windows::Win32::Storage::FileSystem::{
    MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
};
use windows::Win32::System::Com::{
    CoIncrementMTAUsage, CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{
    RegCloseKey, RegGetValueW, RegOpenKeyExW, HKEY, REG_SAM_FLAGS, RRF_RT_REG_SZ,
};
use windows::Win32::System::Threading::{
    CreateEventW, OpenProcess, QueryFullProcessImageNameW, ResetEvent, PROCESS_NAME_FORMAT,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, DispatchMessageW, EnumWindows, GetClassNameW,
    GetForegroundWindow, GetMessageW, GetWindowTextW, GetWindowThreadProcessId, IsWindow,
    PostMessageW, RegisterClassExW, SetWindowLongPtrW, TranslateMessage, GWLP_USERDATA, MSG,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_CANCELMODE, WM_CLOSE, WNDCLASSEXW, WNDPROC,
};

use crate::handle::OwnedHandle;

/// Encode a Rust string as a NUL-terminated UTF-16 vector for Win32 `*W` APIs.
pub(crate) fn to_wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Encode an OS path as a NUL-terminated UTF-16 vector without lossy UTF-8 conversion.
pub(crate) fn path_to_wide(path: &Path) -> Vec<u16> {
    path.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// Lock a mutex, recovering the inner value if a previous holder panicked.
pub(crate) fn lock_or_recover<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Create a named or unnamed Win32 event handle wrapped in [`OwnedHandle`].
pub(crate) fn create_event(
    name: Option<&str>,
    manual_reset: bool,
    reset_if_existing: bool,
    label: &str,
) -> Result<OwnedHandle, String> {
    let wide = name.map(to_wide);
    let pcwstr = wide
        .as_ref()
        .map_or(PCWSTR::null(), |buf| PCWSTR(buf.as_ptr()));
    // SAFETY: `pcwstr` is either null or points to `wide` which stays live across `CreateEventW`.
    let raw = unsafe { CreateEventW(None, manual_reset, false, pcwstr) }
        .map_err(|error| format!("the {label} could not be created: {error}"))?;
    if raw.is_invalid() {
        return Err(format!("the {label} could not be created"));
    }
    if reset_if_existing {
        // SAFETY: `GetLastError` reads this thread's last Win32 error immediately after `CreateEventW`.
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            // SAFETY: `raw` is a valid event handle returned by `CreateEventW` above.
            unsafe {
                let _ = ResetEvent(raw);
            }
        }
    }
    Ok(OwnedHandle(raw))
}

/// Return the current Windows foreground `HWND`, or `None` if null.
pub(crate) fn foreground_hwnd() -> Option<HWND> {
    // SAFETY: `GetForegroundWindow` has no preconditions and returns null when none.
    let hwnd = unsafe { GetForegroundWindow() };
    (!hwnd.0.is_null()).then_some(hwnd)
}

/// Read a window's title text via `GetWindowTextW`.
pub(crate) fn window_title(hwnd: HWND) -> String {
    let mut buf = [0u16; 512];
    // SAFETY: `buf` is a valid mutable UTF-16 buffer for `GetWindowTextW`.
    let len = unsafe { GetWindowTextW(hwnd, &mut buf) };
    if len <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..(len as usize).min(buf.len())])
}

/// Read a window's class name via `GetClassNameW`.
pub(crate) fn window_class(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    // SAFETY: `buf` is a valid mutable UTF-16 buffer for `GetClassNameW`.
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    if len <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..(len as usize).min(buf.len())])
}

/// Resolve the full executable image path for `pid`, if accessible.
pub(crate) fn process_exe_path(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    // SAFETY: Opening a process with `PROCESS_QUERY_LIMITED_INFORMATION` has no pointer preconditions.
    let proc_handle =
        OwnedHandle(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?);
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    // SAFETY: `proc_handle` is valid and `buf` has capacity `len` UTF-16 code units.
    let ok = unsafe {
        QueryFullProcessImageNameW(
            proc_handle.raw(),
            PROCESS_NAME_FORMAT(0),
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
    }
    .is_ok();
    if !ok || len == 0 {
        return None;
    }
    let path = String::from_utf16_lossy(&buf[..(len as usize).min(buf.len())]);
    let trimmed = path.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// Build one keyboard `INPUT` event for `SendInput`.
pub(crate) fn key_input(vk: VIRTUAL_KEY, up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                dwFlags: if up {
                    KEYEVENTF_KEYUP
                } else {
                    Default::default()
                },
                ..Default::default()
            },
        },
    }
}

/// Inject a slice of keyboard `INPUT` records via `SendInput`.
pub(crate) fn send_inputs(inputs: &[INPUT]) -> u32 {
    // SAFETY: `inputs` is a contiguous slice of initialized `INPUT` structs.
    unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) }
}

/// RAII registry key handle guard ensuring `RegCloseKey` runs on every exit path.
pub(crate) struct OwnedHkey(pub(crate) HKEY);

impl Drop for OwnedHkey {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` is an open registry key handle owned exclusively by this guard.
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }
}

/// Open an existing registry key wrapped in [`OwnedHkey`].
pub(crate) fn open_reg_key(root: HKEY, path: &str, access: REG_SAM_FLAGS) -> Option<OwnedHkey> {
    let wide = to_wide(path);
    let mut raw = HKEY::default();
    // SAFETY: `wide` is NUL-terminated UTF-16 and `raw` is a valid out-slot.
    let status = unsafe { RegOpenKeyExW(root, PCWSTR(wide.as_ptr()), None, access, &mut raw) };
    (status == ERROR_SUCCESS && !raw.is_invalid()).then_some(OwnedHkey(raw))
}

/// Read a `REG_SZ` string value from an open registry key.
pub(crate) fn read_reg_sz(key: HKEY, name: &str) -> Option<String> {
    let wide_name = to_wide(name);
    let mut size: u32 = 0;
    // SAFETY: `key` is open and `wide_name` is NUL-terminated UTF-16; `None` queries byte size.
    let status = unsafe {
        RegGetValueW(
            key,
            PCWSTR::null(),
            PCWSTR(wide_name.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut size),
        )
    };
    if status != ERROR_SUCCESS || size == 0 {
        return None;
    }
    let mut buffer = vec![0u16; (size as usize) / 2 + 1];
    let mut buf_bytes = (buffer.len() * std::mem::size_of::<u16>()) as u32;
    // SAFETY: `buffer` holds `buf_bytes` writable bytes for `RegGetValueW`.
    let status = unsafe {
        RegGetValueW(
            key,
            PCWSTR::null(),
            PCWSTR(wide_name.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buffer.as_mut_ptr().cast::<c_void>()),
            Some(&mut buf_bytes),
        )
    };
    if status != ERROR_SUCCESS {
        return None;
    }
    let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    Some(String::from_utf16_lossy(&buffer[..len]))
}

/// RAII guard for single-threaded COM initialization (`COINIT_APARTMENTTHREADED`).
pub(crate) struct ComStaGuard {
    initialized: bool,
}

impl ComStaGuard {
    pub(crate) fn init() -> Self {
        // SAFETY: Initializing STA COM on the current thread has no pointer preconditions.
        let initialized = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
        Self { initialized }
    }
}

impl Drop for ComStaGuard {
    fn drop(&mut self) {
        if self.initialized {
            // SAFETY: Paired with a successful `CoInitializeEx` in `ComStaGuard::init`.
            unsafe { CoUninitialize() };
        }
    }
}

/// RAII guard for multithreaded WinRT initialization (`RO_INIT_MULTITHREADED`)
/// with process-wide MTA keepalive so `windows` crate factory caches stay valid.
pub(crate) struct RoMtaGuard {
    initialized: bool,
}

impl RoMtaGuard {
    pub(crate) fn init() -> Self {
        static MTA_KEEPALIVE: Once = Once::new();
        MTA_KEEPALIVE.call_once(|| {
            // SAFETY: Keeps the process-wide MTA alive across short-lived WinRT worker threads.
            let _ = unsafe { CoIncrementMTAUsage() };
        });
        // SAFETY: Initializes WinRT MTA on the calling worker thread before WinRT object creation.
        let initialized = unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.is_ok();
        Self { initialized }
    }
}

impl Drop for RoMtaGuard {
    fn drop(&mut self) {
        if self.initialized {
            // SAFETY: Paired with `RoInitialize` in `RoMtaGuard::init`; declared before inner
            // WinRT objects so uninitialization runs after every WinRT reference drops.
            unsafe { RoUninitialize() };
        }
    }
}

/// RAII guard that removes a temporary file on drop unless explicitly dismissed
/// after an atomic `MoveFileExW` replacement succeeds.
pub(crate) struct TempFileGuard {
    path: PathBuf,
    armed: bool,
}

impl TempFileGuard {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    pub(crate) fn dismiss(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Create/overwrite `path`, write `bytes`, and flush to disk (`sync_all`).
pub(crate) fn write_file_synced(path: &Path, bytes: &[u8]) -> Result<(), std::io::Error> {
    let mut file = std::fs::File::create(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// Atomically replace `dst` with `src` using `MoveFileExW(REPLACE_EXISTING | WRITE_THROUGH)`.
pub(crate) fn replace_file_atomic(src: &Path, dst: &Path) -> Result<(), windows::core::Error> {
    let wide_src = path_to_wide(src);
    let wide_dst = path_to_wide(dst);
    // SAFETY: `wide_src` and `wide_dst` are valid NUL-terminated UTF-16 paths live across the call.
    unsafe {
        MoveFileExW(
            PCWSTR(wide_src.as_ptr()),
            PCWSTR(wide_dst.as_ptr()),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    }
}

/// Return the current executable's `HINSTANCE`.
pub(crate) fn current_module_instance() -> Result<HINSTANCE, String> {
    // SAFETY: Passing `None` queries the handle of the current executable module.
    unsafe { GetModuleHandleW(None) }
        .map(|h| HINSTANCE(h.0))
        .map_err(|error| format!("GetModuleHandleW failed: {error}"))
}

/// Run a blocking Win32 `GetMessageW` loop until `WM_QUIT` (`<= 0`).
pub(crate) unsafe fn pump_message_loop() {
    let mut msg = MSG::default();
    while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
        let _ = TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }
}

/// Read the owning process ID of `hwnd`.
pub(crate) fn window_pid(hwnd: HWND) -> u32 {
    let mut pid = 0u32;
    // SAFETY: `GetWindowThreadProcessId` safely writes the owning PID (or 0 on failure).
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    pid
}

/// Enumerate all top-level windows with `catch_unwind` protection across the Win32 FFI boundary.
pub(crate) fn enum_top_level_windows<T, F: FnMut(HWND) -> Option<T>>(mut visit: F) -> Vec<T> {
    struct EnumCtx<'a, T, F> {
        out: &'a mut Vec<T>,
        visit: &'a mut F,
    }
    unsafe extern "system" fn collect_window<T, F: FnMut(HWND) -> Option<T>>(
        hwnd: HWND,
        lparam: LPARAM,
    ) -> BOOL {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let ctx = &mut *(lparam.0 as *mut EnumCtx<'_, T, F>);
            if let Some(item) = (ctx.visit)(hwnd) {
                ctx.out.push(item);
            }
        }));
        BOOL(1)
    }
    let mut out = Vec::new();
    let mut ctx = EnumCtx {
        out: &mut out,
        visit: &mut visit,
    };
    // SAFETY: `ctx` lives for the entire synchronous `EnumWindows` invocation.
    unsafe {
        let _ = EnumWindows(
            Some(collect_window::<T, F>),
            LPARAM(&mut ctx as *mut EnumCtx<'_, T, F> as isize),
        );
    }
    out
}

/// Configuration for a dedicated hidden Win32 message-loop window thread.
#[derive(Clone, Copy)]
pub(crate) struct MessageWindowSpec {
    pub(crate) thread_name: &'static str,
    pub(crate) label: &'static str,
    pub(crate) class_name: &'static str,
    pub(crate) window_title: Option<&'static str>,
    pub(crate) message_only: bool,
    pub(crate) cancel_mode_on_stop: bool,
    pub(crate) wnd_proc: WNDPROC,
}

/// Handle to a background Win32 thread running a hidden window message loop.
pub(crate) struct MessageWindowThread {
    hwnd: isize,
    thread: Option<JoinHandle<()>>,
    cancel_mode_on_stop: bool,
}

impl MessageWindowThread {
    /// Spawn a dedicated thread that registers a hidden Win32 window, runs `after_create`,
    /// pumps `GetMessageW`, and defensively detaches `GWLP_USERDATA` + destroys `hwnd`
    /// before freeing `state_ptr`.
    pub(crate) fn spawn_window<S>(
        spec: MessageWindowSpec,
        make_state: impl FnOnce(HINSTANCE) -> *mut S + Send + 'static,
        after_create: impl FnOnce(HWND, *mut S) -> Result<(), String> + Send + 'static,
        on_premature_cleanup: impl FnOnce(HWND) + Send + 'static,
        drop_state: impl FnOnce(*mut S) + Send + 'static,
    ) -> Result<Self, String> {
        let (ready_tx, ready_rx) = mpsc::channel::<Result<isize, String>>();
        let label = spec.label;
        let cancel_mode_on_stop = spec.cancel_mode_on_stop;
        let thread = std::thread::Builder::new()
            .name(spec.thread_name.to_string())
            .spawn(move || unsafe {
                let instance = match current_module_instance() {
                    Ok(h) => h,
                    Err(error) => {
                        let _ = ready_tx.send(Err(error));
                        return;
                    }
                };
                let class_w = to_wide(spec.class_name);
                let title_w = spec.window_title.map(to_wide);
                let class = WNDCLASSEXW {
                    cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                    lpfnWndProc: spec.wnd_proc,
                    hInstance: instance,
                    lpszClassName: PCWSTR(class_w.as_ptr()),
                    ..Default::default()
                };
                if RegisterClassExW(&class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
                    let _ = ready_tx.send(Err(format!(
                        "the {} window class could not be registered",
                        spec.label
                    )));
                    return;
                }
                let state_ptr = make_state(instance);
                let parent = spec
                    .message_only
                    .then_some(windows::Win32::UI::WindowsAndMessaging::HWND_MESSAGE);
                let title_ptr = title_w
                    .as_ref()
                    .map_or(PCWSTR::null(), |buf| PCWSTR(buf.as_ptr()));
                let hwnd = match CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    PCWSTR(class_w.as_ptr()),
                    title_ptr,
                    WINDOW_STYLE(0),
                    0,
                    0,
                    0,
                    0,
                    parent,
                    None,
                    Some(instance),
                    Some(state_ptr as *mut c_void),
                ) {
                    Ok(hwnd) => hwnd,
                    Err(error) => {
                        drop_state(state_ptr);
                        let _ = ready_tx.send(Err(format!(
                            "the {} window could not be created: {error}",
                            spec.label
                        )));
                        return;
                    }
                };
                if let Err(err) = after_create(hwnd, state_ptr) {
                    let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    let _ = DestroyWindow(hwnd);
                    drop_state(state_ptr);
                    let _ = ready_tx.send(Err(err));
                    return;
                }
                let _ = ready_tx.send(Ok(hwnd.0 as isize));
                pump_message_loop();
                if IsWindow(Some(hwnd)).as_bool() {
                    on_premature_cleanup(hwnd);
                    let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    let _ = DestroyWindow(hwnd);
                }
                drop_state(state_ptr);
            })
            .map_err(|error| format!("the {label} thread could not be started: {error}"))?;

        match ready_rx
            .recv()
            .map_err(|_| format!("the {label} thread exited before initialization"))
            .and_then(|res| res)
        {
            Ok(hwnd) => Ok(Self {
                hwnd,
                thread: Some(thread),
                cancel_mode_on_stop,
            }),
            Err(error) => {
                let _ = thread.join();
                Err(error)
            }
        }
    }

    pub(crate) fn stop(&mut self) {
        if self.hwnd != 0 {
            let hwnd = HWND(self.hwnd as *mut c_void);
            // SAFETY: `hwnd` belongs to the message-loop thread and `PostMessageW` is thread-safe.
            unsafe {
                if self.cancel_mode_on_stop {
                    let _ = PostMessageW(Some(hwnd), WM_CANCELMODE, WPARAM(0), LPARAM(0));
                }
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            self.hwnd = 0;
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for MessageWindowThread {
    fn drop(&mut self) {
        self.stop();
    }
}

/// RAII guard for a memory `HDC` created by `CreateCompatibleDC`.
pub(crate) struct OwnedMemDc(pub(crate) HDC);

impl Drop for OwnedMemDc {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` was created by `CreateCompatibleDC` and owns no selected user objects.
            unsafe {
                let _ = DeleteDC(self.0);
            }
        }
    }
}

/// RAII guard for a GDI `HGDIOBJ` (`HBITMAP`, etc.) freed with `DeleteObject`.
pub(crate) struct OwnedGdiObj(pub(crate) HGDIOBJ);

impl Drop for OwnedGdiObj {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` is an owned GDI object deselected from any DC.
            unsafe {
                let _ = DeleteObject(self.0);
            }
        }
    }
}

/// Construct a 32-bit top-down `BI_RGB` `BITMAPINFO` header for `width x height` pixels.
pub(crate) fn top_down_32bpp_bmi(width: i32, height: i32) -> BITMAPINFO {
    BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    }
}
