// ============================================================================
// Perching — the pet drapes itself over the foreground window's edges
// (Windows only).
//
// A background thread polls the foreground window twice a second while
// `perchOnWindow` is on. A pack that declares `perch-top` / `perch-bottom` /
// `perch-side` animations gets the full treatment: the pet picks one of the
// window's four edges, crawls there in its walk pose, and drapes over the
// edge (belly on the top edge, head and paws over the bottom edge, half a
// body around a side edge). Every few minutes, or when the foreground
// window changes, it moves to another edge. A pack without those poses
// keeps the original behaviour: sitting on the top edge.
//
// The renderer pins the pose's declared anchor (anchorX/anchorY in the
// manifest) to the logical point (150, 210) of the 300x300 pet window, so
// positioning here is just "put that point on the chosen edge" — the art
// itself decides how much of her hangs on each side. The chosen edge is
// announced to the renderer as a `perch-edge` event ("top" / "bottom" /
// "left" / "right" / "none", plus "moving:<dir>" while crawling).
//
// A pet the user dragged away stays away: the timed edge-switch only fires
// while she is still where the perch left her, and a foreground-window
// change is what brings her back. Dragging always outranks the thread.
//
// `karina_peek` (a messages.json entry with "peek": true) asks for a
// one-off bottom-edge peek even when perching is off; she returns to where
// she was a few seconds later.
//
// Raw Win32 FFI, like opener.rs: no new crates for a handful of user32 calls.
// Other platforms compile the thread as a no-op.
// ============================================================================

use crate::config::ConfigState;
use crate::window::DragState;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager};
#[cfg(target_os = "windows")]
use tauri::PhysicalPosition;

/// A peek was requested through `karina_peek`; the thread consumes it.
static PEEK_REQUESTED: AtomicBool = AtomicBool::new(false);

/// Ask the pet to peek over the foreground window's bottom edge (the
/// renderer calls this for a "peek": true message before announcing it).
#[tauri::command]
pub fn karina_peek() {
    PEEK_REQUESTED.store(true, Ordering::SeqCst);
}

/// The foreground window the pet last perched on: handle + frame rectangle.
type PerchKey = (isize, i32, i32, i32, i32);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Edge {
    Top,
    Bottom,
    Left,
    Right,
    /// Sitting on the taskbar for a while, legs swinging.
    Taskbar,
}

impl Edge {
    fn name(self) -> &'static str {
        match self {
            Edge::Top => "top",
            Edge::Bottom => "bottom",
            Edge::Left => "left",
            Edge::Right => "right",
            Edge::Taskbar => "taskbar",
        }
    }
}

struct PerchState {
    last: Option<PerchKey>,
    edge: Option<Edge>,
    /// Where the perch last left the pet window (physical px).
    placed: Option<(i32, i32)>,
    /// When to wander to another edge; None = stay (e.g. user moved her).
    next_switch: Option<Instant>,
    /// A peek with perching off ends at this instant, restoring `pre_peek`.
    peek_until: Option<Instant>,
    pre_peek: Option<(i32, i32)>,
    /// Hidden because the foreground window is fullscreen.
    hidden_fullscreen: bool,
    /// Last eligible foreground frame + work area, for snap-after-drop
    /// checks while our own window is foreground.
    last_rect: Option<(i32, i32, i32, i32)>,
    last_work: Option<(i32, i32, i32, i32)>,
    rng: u64,
}

impl PerchState {
    fn new() -> Self {
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos() as u64)
            .unwrap_or(0x9e3779b97f4a7c15)
            ^ (std::process::id() as u64) << 32;
        Self {
            last: None,
            edge: None,
            placed: None,
            next_switch: None,
            peek_until: None,
            pre_peek: None,
            hidden_fullscreen: false,
            last_rect: None,
            last_work: None,
            rng: seed | 1,
        }
    }

    /// xorshift64*: plenty for picking an edge and a switch delay.
    fn next_rand(&mut self) -> u64 {
        let mut x = self.rng;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.rng = x;
        x.wrapping_mul(0x2545f4914f6cdd1d)
    }

    fn pick_edge(&mut self, eligible: &[Edge], avoid: Option<Edge>) -> Option<Edge> {
        let choices: Vec<Edge> = eligible
            .iter()
            .copied()
            .filter(|edge| Some(*edge) != avoid || eligible.len() == 1)
            .collect();
        if choices.is_empty() {
            return None;
        }
        Some(choices[(self.next_rand() % choices.len() as u64) as usize])
    }

    /// 3–6 minutes until the next wander to another edge.
    fn arm_switch(&mut self) {
        let secs = 180 + self.next_rand() % 181;
        self.next_switch = Some(Instant::now() + Duration::from_secs(secs));
    }
}

pub fn spawn_perch(app: &AppHandle) {
    let handle = app.clone();
    std::thread::spawn(move || {
        let mut state = PerchState::new();
        loop {
            std::thread::sleep(Duration::from_millis(500));
            tick(&handle, &mut state);
        }
    });
}

fn emit_edge(app: &AppHandle, name: &str) {
    let _ = app.emit_to("pet", "perch-edge", name);
}

fn tick(app: &AppHandle, state: &mut PerchState) {
    let enabled = app
        .try_state::<ConfigState>()
        .and_then(|state| state.get("perchOnWindow").as_bool())
        == Some(true);
    if !enabled && !PEEK_REQUESTED.load(Ordering::SeqCst) && state.peek_until.is_none()
        && state.edge.is_some()
    {
        // Forget the perch, so switching it back on places the pet at once.
        // (The thread keeps running: fullscreen hiding works regardless.)
        emit_edge(app, "none");
        state.last = None;
        state.edge = None;
        state.placed = None;
        state.next_switch = None;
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
    perch_windows(app, state, enabled);
    #[cfg(not(target_os = "windows"))]
    let _ = (state, enabled);
}

/// Does the worn pack declare all three perch poses? Read from the installed
/// manifest at placement time only (window change / switch / peek), never
/// per tick.
#[cfg(target_os = "windows")]
fn pack_has_perch_poses(app: &AppHandle) -> bool {
    let Some(config) = app.try_state::<ConfigState>() else {
        return false;
    };
    if config.get("skin").as_str() != Some("pack") {
        return false;
    }
    let Some(id) = config.get("currentPetId").as_str().map(str::to_string) else {
        return false;
    };
    if id.is_empty() || id.contains(['/', '\\']) || id.contains("..") {
        return false;
    }
    let manifest = crate::petpack::pets_dir(app).join(&id).join("petpack.json");
    let Ok(raw) = std::fs::read_to_string(manifest) else {
        return false;
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return false;
    };
    let Some(animations) = value.get("animations") else {
        return false;
    };
    ["perch-top", "perch-bottom", "perch-side"]
        .iter()
        .all(|name| animations.get(name).is_some())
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
fn perch_windows(app: &AppHandle, state: &mut PerchState, enabled: bool) {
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
        // She may have just been dropped near the last window's edge.
        if enabled {
            if let (Some(rect), Some(work)) = (state.last_rect, state.last_work) {
                snap_to_nearby_edge(app, state, rect, work);
            }
        }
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
    // the pet lands on the edge the user sees. Older paths fall back to the
    // plain window rectangle.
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
    // Dialogs and palettes are too small to drape over.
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
    let work = info.work;
    if rect.left <= screen.left + 2
        && rect.top <= screen.top + 2
        && rect.right >= screen.right - 2
        && rect.bottom >= screen.bottom - 2
    {
        // Fullscreen (game, video): get out of the way entirely, and come
        // back when it ends. Works whether perching is on or not.
        if !state.hidden_fullscreen {
            if let Some(pet) = app.get_webview_window("pet") {
                let _ = pet.hide();
            }
            state.hidden_fullscreen = true;
        }
        return;
    }
    if state.hidden_fullscreen {
        state.hidden_fullscreen = false;
        if let Some(pet) = app.get_webview_window("pet") {
            let _ = pet.show();
        }
        // Re-perch from scratch on whatever is foreground now.
        state.last = None;
    }
    state.last_rect = Some((rect.left, rect.top, rect.right, rect.bottom));
    state.last_work = Some((work.left, work.top, work.right, work.bottom));
    let key: PerchKey = (foreground as isize, rect.left, rect.top, rect.right, rect.bottom);
    let Some(pet) = app.get_webview_window("pet") else {
        return;
    };
    let Ok(size) = pet.outer_size() else {
        return;
    };
    let (win_w, win_h) = (size.width as f64, size.height as f64);
    // Physical px per logical px of the 300x300 pet window.
    let s = win_w / 300.0;

    // A peek that ran its course with perching off: go back where she was,
    // unless the user has since moved her (then she stays).
    if let Some(until) = state.peek_until {
        if Instant::now() >= until {
            state.peek_until = None;
            if !enabled {
                if let (Some(back), Some(placed)) = (state.pre_peek, state.placed) {
                    if let Ok(pos) = pet.outer_position() {
                        if (pos.x - placed.0).abs() <= 4 && (pos.y - placed.1).abs() <= 4 {
                            let _ = pet.set_position(PhysicalPosition::new(back.0, back.1));
                        }
                    }
                }
                state.pre_peek = None;
                state.edge = None;
                state.placed = None;
                state.last = None;
                emit_edge(app, "none");
                return;
            }
            state.pre_peek = None;
        }
    }

    let peek = PEEK_REQUESTED.load(Ordering::SeqCst);
    let window_changed = state.last != Some(key);
    let timer_due = state
        .next_switch
        .map(|at| Instant::now() >= at)
        .unwrap_or(false);
    if !peek && !enabled {
        return;
    }
    if enabled && !peek && !window_changed && !timer_due {
        // Dropped near an edge of this window? Snap onto it and drape.
        snap_to_nearby_edge(
            app,
            state,
            (rect.left, rect.top, rect.right, rect.bottom),
            (work.left, work.top, work.right, work.bottom),
        );
        return;
    }

    if !pack_has_perch_poses(app) {
        // No perch art: the original sit-on-the-top-edge, and a peek request
        // is simply dropped (the bubble still announces the message).
        if peek {
            PEEK_REQUESTED.store(false, Ordering::SeqCst);
            if !enabled {
                return;
            }
        }
        if !window_changed {
            return;
        }
        // The pet is drawn centred in its window with its feet at y=293, so
        // sitting on the edge means the window hangs almost entirely above
        // it, shifted right until the body ends just inside the corner.
        let mut x = rect.right - (win_w * 0.80).round() as i32;
        let mut y = rect.top - (win_h * 293.0 / 300.0).round() as i32 + (win_h / 50.0).round() as i32;
        // Keep the visible pet on the work area: a maximized window's top
        // edge is the screen's top, where a literal perch would hide her.
        x = x
            .max(work.left - (win_w * 0.25).round() as i32)
            .min(work.right - (win_w * 0.75).round() as i32);
        y = y.max(work.top - (win_h * 0.43).round() as i32);
        if crawl_to(app, &pet, x, y) {
            state.last = Some(key);
            state.placed = Some((x, y));
            if state.edge.is_some() {
                state.edge = None;
                emit_edge(app, "none");
            }
        }
        return;
    }

    // Which edges can she drape over? The top edge needs headroom above it
    // for the half of her that hangs over the outside — a maximized window
    // (top edge at the work area's top) rules it out. The other three hang
    // over the window's own interior, so they always fit.
    let pet_scale = app
        .try_state::<ConfigState>()
        .and_then(|config| config.get("petScale").as_f64())
        .unwrap_or(1.0)
        .clamp(0.65, 1.6);
    // Drawn frame height (logical) is 148 * petScale * sprite scale (~1.1);
    // the top pose's head sits about 0.56 of a frame above its anchor.
    let headroom = (148.0 * pet_scale * 1.1 * 0.56 * s).round() as i32;
    let mut eligible = vec![Edge::Bottom, Edge::Left, Edge::Right];
    if rect.top - work.top >= headroom {
        eligible.push(Edge::Top);
    }

    let edge = if peek {
        Edge::Bottom
    } else if window_changed {
        match state.pick_edge(&eligible, None) {
            Some(edge) => edge,
            None => return,
        }
    } else {
        // Timed wander: only while she is still where the perch left her.
        // Moved (dragged, thrown, reminder trip) means stay put until the
        // foreground window changes.
        let still_there = match (state.placed, pet.outer_position()) {
            (Some(placed), Ok(pos)) => {
                (pos.x - placed.0).abs() <= 4 && (pos.y - placed.1).abs() <= 4
            }
            _ => false,
        };
        if !still_there {
            state.next_switch = None;
            return;
        }
        // Now and then she sits on the taskbar instead, then comes back.
        if state.edge != Some(Edge::Taskbar) && state.next_rand() % 5 == 0 {
            Edge::Taskbar
        } else {
            match state.pick_edge(&eligible, state.edge) {
                Some(edge) => edge,
                None => return,
            }
        }
    };

    let (x, y) = edge_position(
        edge,
        (rect.left, rect.top, rect.right, rect.bottom),
        (work.left, work.top, work.right, work.bottom),
        s,
    );

    if peek && !enabled {
        if let Ok(pos) = pet.outer_position() {
            state.pre_peek = Some((pos.x, pos.y));
        }
    }
    if crawl_to(app, &pet, x, y) {
        if peek {
            PEEK_REQUESTED.store(false, Ordering::SeqCst);
            if !enabled {
                state.peek_until = Some(Instant::now() + Duration::from_secs(9));
            }
        }
        state.last = Some(key);
        state.edge = Some(edge);
        state.placed = Some((x, y));
        if enabled {
            if edge == Edge::Taskbar {
                // A short sit, then back to an edge.
                let secs = 60 + state.next_rand() % 61;
                state.next_switch = Some(Instant::now() + Duration::from_secs(secs));
            } else {
                state.arm_switch();
            }
        }
        emit_edge(app, edge.name());
    }
}

/// Move the pet window to (x, y), crawling in the walk pose instead of
/// teleporting when the trip is more than a nudge. The renderer hears
/// "moving:<dir>" for the duration. Returns false if a drag interrupted.
#[cfg(target_os = "windows")]
fn crawl_to(app: &AppHandle, pet: &tauri::WebviewWindow, x: i32, y: i32) -> bool {
    let Ok(start) = pet.outer_position() else {
        return pet.set_position(PhysicalPosition::new(x, y)).is_ok();
    };
    let (dx, dy) = (x - start.x, y - start.y);
    let distance = ((dx * dx + dy * dy) as f64).sqrt();
    if distance < 24.0 {
        return pet.set_position(PhysicalPosition::new(x, y)).is_ok();
    }
    emit_edge(app, if dx < 0 { "moving:left" } else { "moving:right" });
    // ~900 physical px/s, clamped so a cross-screen crawl stays snappy and
    // a short hop still reads as a crawl.
    let duration = Duration::from_millis(((distance / 900.0) * 1000.0).clamp(400.0, 1600.0) as u64);
    let began = Instant::now();
    loop {
        let dragging = app
            .try_state::<DragState>()
            .map(|state| state.0.lock().unwrap().is_some())
            .unwrap_or(false);
        if dragging {
            emit_edge(app, "none");
            return false;
        }
        let fraction = (began.elapsed().as_secs_f64() / duration.as_secs_f64()).min(1.0);
        let eased = 1.0 - (1.0 - fraction).powi(2);
        let px = start.x + (dx as f64 * eased).round() as i32;
        let py = start.y + (dy as f64 * eased).round() as i32;
        if pet.set_position(PhysicalPosition::new(px, py)).is_err() {
            emit_edge(app, "none");
            return false;
        }
        if fraction >= 1.0 {
            return true;
        }
        std::thread::sleep(Duration::from_millis(30));
    }
}


/// Window position that puts the pose anchor (logical 150, 210) on `edge`,
/// near a corner so she stays out of the way. The taskbar seat is near the
/// right end of the work area's bottom edge, clear of the Start button.
#[cfg(target_os = "windows")]
fn edge_position(
    edge: Edge,
    rect: (i32, i32, i32, i32),
    work: (i32, i32, i32, i32),
    s: f64,
) -> (i32, i32) {
    let (left, top, right, bottom) = rect;
    let along_x = (right - (110.0 * s).round() as i32)
        .max(left + (80.0 * s).round() as i32)
        .min(right - (80.0 * s).round() as i32);
    let along_y = (top + (170.0 * s).round() as i32)
        .max(top + (130.0 * s).round() as i32)
        .min(bottom - (90.0 * s).round() as i32);
    let (anchor_x, anchor_y) = match edge {
        Edge::Top => (along_x, top),
        Edge::Bottom => (along_x, bottom),
        Edge::Left => (left, along_y),
        Edge::Right => (right, along_y),
        Edge::Taskbar => (work.2 - (140.0 * s).round() as i32, work.3),
    };
    (
        anchor_x - (150.0 * s).round() as i32,
        anchor_y - (210.0 * s).round() as i32,
    )
}

/// Dropped near a window edge: snap onto the nearest one and drape.
/// Only for packs with perch poses, and only when she is not already
/// sitting where the perch left her.
#[cfg(target_os = "windows")]
fn snap_to_nearby_edge(
    app: &AppHandle,
    state: &mut PerchState,
    rect: (i32, i32, i32, i32),
    work: (i32, i32, i32, i32),
) {
    let Some(pet) = app.get_webview_window("pet") else {
        return;
    };
    let (Ok(size), Ok(pos)) = (pet.outer_size(), pet.outer_position()) else {
        return;
    };
    if let Some(placed) = state.placed {
        if (pos.x - placed.0).abs() <= 4 && (pos.y - placed.1).abs() <= 4 {
            return;
        }
    }
    let s = size.width as f64 / 300.0;
    let anchor_x = pos.x + (150.0 * s).round() as i32;
    let anchor_y = pos.y + (210.0 * s).round() as i32;
    let (left, top, right, bottom) = rect;
    let threshold = (52.0 * s).round() as i32;
    let pet_scale = app
        .try_state::<ConfigState>()
        .and_then(|config| config.get("petScale").as_f64())
        .unwrap_or(1.0)
        .clamp(0.65, 1.6);
    let headroom = (148.0 * pet_scale * 1.1 * 0.56 * s).round() as i32;
    let mut best: Option<(Edge, i32)> = None;
    let mut consider = |edge: Edge, distance: i32, along_ok: bool| {
        if along_ok && distance <= threshold
            && best.map(|(_, best_distance)| distance < best_distance).unwrap_or(true)
        {
            best = Some((edge, distance));
        }
    };
    if top - work.1 >= headroom {
        consider(Edge::Top, (anchor_y - top).abs(), anchor_x >= left && anchor_x <= right);
    }
    consider(Edge::Bottom, (anchor_y - bottom).abs(), anchor_x >= left && anchor_x <= right);
    consider(Edge::Left, (anchor_x - left).abs(), anchor_y >= top && anchor_y <= bottom);
    consider(Edge::Right, (anchor_x - right).abs(), anchor_y >= top && anchor_y <= bottom);
    let Some((edge, _)) = best else {
        return;
    };
    if !pack_has_perch_poses(app) {
        return;
    }
    let (x, y) = edge_position(edge, rect, work, s);
    // Keep her along-edge spot where the user dropped her, not the corner.
    let (x, y) = match edge {
        Edge::Top | Edge::Bottom => (pos.x, y),
        Edge::Left | Edge::Right => (x, pos.y),
        Edge::Taskbar => (x, y),
    };
    if crawl_to(app, &pet, x, y) {
        state.edge = Some(edge);
        state.placed = Some((x, y));
        state.arm_switch();
        emit_edge(app, edge.name());
    }
}
