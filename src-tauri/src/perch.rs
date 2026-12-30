// ============================================================================
// Perching — the pet sits on the foreground window's top edge (Windows only).
//
// A background thread polls the foreground window twice a second while
// `perchOnWindow` is on and, when that window changes (switched to, moved or
// resized), places the pet near the right end of its top edge. Positioning
// only on change is deliberate: dragging or throwing the pet while perched
// must not fight the thread, so a pet the user moved stays moved until the
// foreground window itself does something. The renderer stops auto-walking
// while this is on (lite-app.ts), so the two never own the position at once.
//
// Raw Win32 FFI, like opener.rs: no new crates for a handful of user32 calls.
// Other platforms compile the thread as a no-op.
// ============================================================================

use crate::config::ConfigState;
use crate::window::DragState;
use std::time::Duration;
use tauri::{AppHandle, Manager};
#[cfg(target_os = "windows")]
use tauri::PhysicalPosition;

/// The foreground window the pet last perched on: handle + frame rectangle.
type PerchKey = (isize, i32, i32, i32, i32);

pub fn spawn_perch(app: &AppHandle) {
    let handle = app.clone();
    std::thread::spawn(move || {
        let mut last: Option<PerchKey> = None;
        loop {
            std::thread::sleep(Duration::from_millis(500));
            tick(&handle, &mut last);
        }
    });
}

fn tick(app: &AppHandle, last: &mut Option<PerchKey>) {
    let enabled = app
        .try_state::<ConfigState>()
        .and_then(|state| state.get("perchOnWindow").as_bool())
        == Some(true);
    if !enabled {
        // Forget the perch, so switching it back on places the pet at once.
        *last = None;
        return;
    }
    // A hand on the pet outranks the perch: never move the window mid-drag.
    let dragging = app
        .try_state::<DragState>()
        .map(|state| state.0.lock().unwrap().is_some())
        .unwrap_or(false);
    if dragging {
        return;
    }
    #[cfg(target_os = "windows")]
    perch_windows(app, last);
    #[cfg(not(target_os = "windows"))]
    let _ = last;
}

#[cfg(target_os = "windows")]
mod win32 {
    use std::ffi::c_void;

    pub type Hwnd = *mut c_void;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct Rect {
        pub left: i32,
        pub top: i32,
        pub right: i32,
        pub bottom: i32,
    }

    #[repr(C)]
    pub struct MonitorInfo {
        pub cb_size: u32,
        pub monitor: Rect,
        pub work: Rect,
        pub flags: u32,
    }

    #[link(name = "user32")]
    extern "system" {
        pub fn GetForegroundWindow() -> Hwnd;
        pub fn GetWindowThreadProcessId(hwnd: Hwnd, process_id: *mut u32) -> u32;
        pub fn GetClassNameW(hwnd: Hwnd, class_name: *mut u16, max_count: i32) -> i32;
        pub fn IsIconic(hwnd: Hwnd) -> i32;
        pub fn IsWindowVisible(hwnd: Hwnd) -> i32;
        pub fn GetWindowRect(hwnd: Hwnd, rect: *mut Rect) -> i32;
        pub fn MonitorFromWindow(hwnd: Hwnd, flags: u32) -> *mut c_void;
        pub fn GetMonitorInfoW(monitor: *mut c_void, info: *mut MonitorInfo) -> i32;
    }

    #[link(name = "dwmapi")]
    extern "system" {
        pub fn DwmGetWindowAttribute(
            hwnd: Hwnd,
            attribute: u32,
            value: *mut c_void,
            value_size: u32,
        ) -> i32;
    }
}

/// Window classes that are the shell itself — desktop, taskbar, Start/search,
/// menus and tooltips. Perching on any of these would strand the pet.
#[cfg(target_os = "windows")]
const SHELL_CLASSES: [&str; 11] = [
    "Progman",
    "WorkerW",
    "Shell_TrayWnd",
    "Shell_SecondaryTrayWnd",
    "DV2ControlHost",
    "Windows.UI.Core.CoreWindow",
    "XamlExplorerHostIslandWindow",
    "TaskListThumbnailWnd",
    "tooltips_class32",
    "#32768",
    "ForegroundStaging",
];

#[cfg(target_os = "windows")]
fn perch_windows(app: &AppHandle, last: &mut Option<PerchKey>) {
    use win32::*;

    // SAFETY: every call below takes the foreground handle (possibly null,
    // checked first) and plain out-parameters that outlive the call.
    let foreground = unsafe { GetForegroundWindow() };
    if foreground.is_null() {
        return;
    }
    let mut process_id: u32 = 0;
    unsafe { GetWindowThreadProcessId(foreground, &mut process_id) };
    // Our own windows (the pet, settings, the menu) are never a perch; while
    // one of them is foreground the pet simply stays where it is.
    if process_id == std::process::id() {
        return;
    }
    if unsafe { IsIconic(foreground) } != 0 || unsafe { IsWindowVisible(foreground) } == 0 {
        return;
    }
    let mut class_buffer = [0u16; 128];
    let class_len = unsafe {
        GetClassNameW(
            foreground,
            class_buffer.as_mut_ptr(),
            class_buffer.len() as i32,
        )
    };
    if class_len > 0 {
        let class = String::from_utf16_lossy(&class_buffer[..class_len as usize]);
        if SHELL_CLASSES.contains(&class.as_str()) {
            return;
        }
    }

    // The DWM frame bounds exclude the invisible resize border and shadow, so
    // the pet's feet land on the edge the user sees. Older paths fall back to
    // the plain window rectangle.
    const DWMWA_EXTENDED_FRAME_BOUNDS: u32 = 9;
    let mut rect = Rect::default();
    let dwm_ok = unsafe {
        DwmGetWindowAttribute(
            foreground,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut rect as *mut Rect as *mut std::ffi::c_void,
            std::mem::size_of::<Rect>() as u32,
        )
    } == 0;
    if !dwm_ok && unsafe { GetWindowRect(foreground, &mut rect) } == 0 {
        return;
    }
    // Dialogs and palettes are too small to sit on.
    if rect.right - rect.left < 320 || rect.bottom - rect.top < 200 {
        return;
    }

    const MONITOR_DEFAULTTONEAREST: u32 = 2;
    let monitor = unsafe { MonitorFromWindow(foreground, MONITOR_DEFAULTTONEAREST) };
    if monitor.is_null() {
        return;
    }
    let mut info = MonitorInfo {
        cb_size: std::mem::size_of::<MonitorInfo>() as u32,
        monitor: Rect::default(),
        work: Rect::default(),
        flags: 0,
    };
    if unsafe { GetMonitorInfoW(monitor, &mut info) } == 0 {
        return;
    }
    // Fullscreen (a game, a video): covering the whole monitor, taskbar and
    // all. A maximized window only covers the work area and still gets a pet.
    let screen = info.monitor;
    if rect.left <= screen.left + 2
        && rect.top <= screen.top + 2
        && rect.right >= screen.right - 2
        && rect.bottom >= screen.bottom - 2
    {
        return;
    }

    let key: PerchKey = (foreground as isize, rect.left, rect.top, rect.right, rect.bottom);
    if *last == Some(key) {
        return;
    }
    let Some(pet) = app.get_webview_window("pet") else {
        return;
    };
    let Ok(size) = pet.outer_size() else {
        return;
    };
    let (win_w, win_h) = (size.width as f64, size.height as f64);
    // The pet is drawn centred in its 300×300 window with its feet at y=293,
    // so sitting on the edge means the window hangs almost entirely above it,
    // shifted right until the pet's body ends just inside the window's corner.
    let mut x = rect.right - (win_w * 0.80).round() as i32;
    let mut y = rect.top - (win_h * 293.0 / 300.0).round() as i32 + (win_h / 50.0).round() as i32;
    // Keep the visible pet on the work area: a maximized window's top edge is
    // the screen's top, where a literal perch would hide the pet above it, so
    // there it settles into the window's top-right corner instead.
    let work = info.work;
    // max-then-min rather than clamp: a work area narrower than the pet would
    // invert the bounds, and clamp panics on inverted bounds.
    x = x
        .max(work.left - (win_w * 0.25).round() as i32)
        .min(work.right - (win_w * 0.75).round() as i32);
    y = y.max(work.top - (win_h * 0.43).round() as i32);
    if pet.set_position(PhysicalPosition::new(x, y)).is_ok() {
        *last = Some(key);
    }
}
