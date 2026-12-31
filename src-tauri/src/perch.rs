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

/// The renderer ended a drag: the thread decides snap-perch vs umbrella
/// descent vs stay (see `handle_drop`). No more throwing.
static DROP_REQUESTED: AtomicBool = AtomicBool::new(false);
/// Right-click "come here": crawl to the cursor, then drop to its ground.
static COME_REQUESTED: AtomicBool = AtomicBool::new(false);
/// Right-click "hide for a while": unix seconds until which she stays hidden.
static HIDE_UNTIL_SECS: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

#[tauri::command]
pub fn karina_drop() {
    DROP_REQUESTED.store(true, Ordering::SeqCst);
}

#[tauri::command]
pub fn karina_come_here() {
    COME_REQUESTED.store(true, Ordering::SeqCst);
}

/// A weather moment is playing in the renderer (Yunny's rule: 天气播完她再
/// 爬过去). While the hold is up she stays where she is — no foreground-
/// window follow crawl, no timed edge change, no ground stroll — and the
/// follow she owes is remembered (`weather_deferred`) and paid the moment
/// the weather ends. Stored as a unix-ms deadline, not a bare bool, so a
/// renderer that dies or reloads mid-moment can never strand her: the hold
/// expires on its own. A moment runs 65–90 s; 120 s covers it with slack.
static WEATHER_HOLD_UNTIL_MS: std::sync::atomic::AtomicI64 =
    std::sync::atomic::AtomicI64::new(0);

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// The renderer reports a weather moment starting (`true`) and ending,
/// naturally or cancelled (`false`).
#[tauri::command]
pub fn karina_weather_active(active: bool) {
    WEATHER_HOLD_UNTIL_MS.store(
        if active { now_ms() + 120_000 } else { 0 },
        Ordering::SeqCst,
    );
}

fn weather_hold_active() -> bool {
    WEATHER_HOLD_UNTIL_MS.load(Ordering::SeqCst) > now_ms()
}

fn clear_weather_hold() {
    WEATHER_HOLD_UNTIL_MS.store(0, Ordering::SeqCst);
}

#[tauri::command]
pub fn karina_hide_temp() {
    let until = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64 + 300)
        .unwrap_or(0);
    HIDE_UNTIL_SECS.store(until, Ordering::SeqCst);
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

/// What owns the pet's position right now.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    /// Draped over a window edge (the original behaviour).
    Perch,
    /// Standing/walking on a ground plane (window top or taskbar top).
    Ground,
    /// Umbrella-floating (or hopping) down to a ground plane.
    Descend,
    /// The user placed her; nobody moves her until a window change/drop.
    Manual,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum GroundKind {
    /// Top edge of this window handle.
    Window(isize),
    /// Top of the taskbar (work-area bottom).
    Taskbar,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum GroundAct {
    Walk,
    Idle,
    Sit,
    Sleep,
    Stretch,
}

impl GroundAct {
    fn name(self) -> &'static str {
        match self {
            GroundAct::Walk => "walk",
            GroundAct::Idle => "idle",
            GroundAct::Sit => "sit",
            GroundAct::Sleep => "sleep",
            GroundAct::Stretch => "stretch",
        }
    }
}

struct Ground {
    kind: GroundKind,
    /// Ground line y (physical px); her feet stand on it.
    y: i32,
    /// Anchor-x range she may walk in (buttons / Start / tray excluded).
    min_x: i32,
    max_x: i32,
    dir: i32,
    act: GroundAct,
    until: Instant,
    /// Last seen rect of the ground window, to follow it when it moves.
    rect: Option<(i32, i32, i32, i32)>,
}

struct Descend {
    kind: GroundKind,
    target_y: i32,
    min_x: i32,
    max_x: i32,
    /// Anchor x she is descending at (sway is added around it).
    x: i32,
    started: Instant,
    /// Short drop: a hop, no umbrella pose.
    hop: bool,
    rect: Option<(i32, i32, i32, i32)>,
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
    mode: Mode,
    ground: Option<Ground>,
    descend: Option<Descend>,
    /// Drag dwell near an edge: candidate (edge, is-screen-edge) + since
    /// when + preview armed. Screen edges are left/right/bottom (the
    /// taskbar top) only — never the screen top.
    dwell_target: Option<(Edge, bool)>,
    /// Perched on a screen edge by an explicit drag-snap: she stays there
    /// until dragged away / peek / come-here, window perch never steals her.
    screen_perch: Option<Edge>,
    dwell_since: Option<Instant>,
    preview_armed: bool,
    /// Last shadow fraction emitted during a drag (throttle).
    last_shadow: f64,
    /// Hidden by the right-click menu until this instant.
    hidden_menu: bool,
    /// Last eligible foreground frame + work area, for snap-after-drop
    /// checks while our own window is foreground.
    last_rect: Option<(i32, i32, i32, i32)>,
    last_work: Option<(i32, i32, i32, i32)>,
    /// The weather hold was up on the previous tick (edge detection).
    weather_held: bool,
    /// A follow crawl / edge change came due during the weather and is
    /// owed the moment it ends.
    weather_deferred: bool,
    /// The window she is on is being moved/resized until this instant
    /// (last rect change + debounce). While it runs she rides the window
    /// glued to her spot; no edge change, crawl or stroll fires.
    window_moving_until: Option<Instant>,
    /// The move left her edge unusable (maximized top, off-screen side):
    /// re-perch once the window settles.
    reperch_after_move: bool,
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
            mode: Mode::Perch,
            ground: None,
            descend: None,
            dwell_target: None,
            screen_perch: None,
            dwell_since: None,
            preview_armed: false,
            last_shadow: -1.0,
            hidden_menu: false,
            last_rect: None,
            last_work: None,
            weather_held: false,
            weather_deferred: false,
            window_moving_until: None,
            reperch_after_move: false,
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
            // Ground walking / descending / drag dwell need a finer clock
            // than the half-second perch poll.
            let fast = state.mode == Mode::Ground
                || state.mode == Mode::Descend
                || DROP_REQUESTED.load(Ordering::SeqCst)
                || COME_REQUESTED.load(Ordering::SeqCst)
                || handle
                    .try_state::<DragState>()
                    .map(|drag| drag.0.lock().unwrap().is_some())
                    .unwrap_or(false);
            std::thread::sleep(Duration::from_millis(if fast { 50 } else { 400 }));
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
        && state.edge.is_some() && state.screen_perch.is_none()
    {
        // Forget the perch, so switching it back on places the pet at once.
        // (The thread keeps running: fullscreen hiding works regardless.)
        emit_edge(app, "none");
        state.last = None;
        state.edge = None;
        state.placed = None;
        state.next_switch = None;
        if state.mode == Mode::Perch {
            state.mode = Mode::Manual;
        }
    }
    // Right-click "hide for a while" (5 minutes, or until it expires).
    let hide_until = HIDE_UNTIL_SECS.load(Ordering::SeqCst);
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    if hide_until > now_secs {
        if !state.hidden_menu {
            if let Some(pet) = app.get_webview_window("pet") {
                let _ = pet.hide();
            }
            state.hidden_menu = true;
        }
        return;
    }
    if state.hidden_menu {
        state.hidden_menu = false;
        if let Some(pet) = app.get_webview_window("pet") {
            let _ = pet.show();
        }
        state.last = None;
        // Coming back re-perches from scratch anyway; no follow is owed.
        state.weather_deferred = false;
    }
    // A hand on the pet outranks the perch: never move the window mid-drag.
    // While dragging we only watch for an edge dwell (snap preview) and
    // report how far the landing ground is below her (shadow preview).
    let dragging = app
        .try_state::<DragState>()
        .map(|state| state.0.lock().unwrap().is_some())
        .unwrap_or(false);
    if dragging {
        // A hand on her cancels the weather (the renderer does too) and
        // with it any follow the weather had deferred: where Yunny puts
        // her is where she stays.
        clear_weather_hold();
        state.weather_held = false;
        state.weather_deferred = false;
        state.screen_perch = None;
        state.mode = Mode::Manual;
        state.ground = None;
        state.descend = None;
        #[cfg(target_os = "windows")]
        drag_watch(app, state);
        return;
    }
    #[cfg(target_os = "windows")]
    {
        if PEEK_REQUESTED.load(Ordering::SeqCst)
            && (state.mode == Mode::Ground || state.mode == Mode::Descend)
        {
            state.mode = Mode::Perch;
            state.ground = None;
            state.descend = None;
            state.last = None;
        }
        // The weather just ended (naturally, cancelled, or the hold
        // expired): if a follow came due while it played, pay it now —
        // crawl to the current foreground window instead of waiting for
        // the next timed edge change. A screen-edge perch she was dragged
        // into is never stolen, weather or not.
        let held = weather_hold_active();
        if state.weather_held && !held {
            if state.weather_deferred && state.screen_perch.is_none() {
                state.last = None;
                state.next_switch = Some(Instant::now());
                if state.mode == Mode::Ground {
                    state.mode = Mode::Perch;
                    state.ground = None;
                }
            }
            state.weather_deferred = false;
        }
        state.weather_held = held;
        if active_tick(app, state) {
            return;
        }
        perch_windows(app, state, enabled);
    }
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
    #[derive(Clone, Copy, Default)]
    pub struct Point {
        pub x: i32,
        pub y: i32,
    }

    #[repr(C)]
    pub struct LastInputInfo {
        pub cb_size: u32,
        pub time: u32,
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
        pub fn IsWindow(hwnd: Hwnd) -> i32;
        pub fn GetCursorPos(point: *mut Point) -> i32;
        pub fn GetLastInputInfo(info: *mut LastInputInfo) -> i32;
        pub fn GetTickCount() -> u32;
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
    // The same window moved/resized under her: ride it glued to the same
    // relative spot on her edge. The perch key contains the rect, so
    // without this every step of Yunny dragging a window read as a window
    // change and she kept picking a new random edge and crawling after
    // it — the 乱跑. No edge switch, no crawl, no ground stroll while the
    // window moves; timers are pushed out past the move. This runs before
    // the weather hold: riding her own window is staying put, weather or
    // not. A peek request still outranks it.
    let move_key: PerchKey = (foreground as isize, rect.left, rect.top, rect.right, rect.bottom);
    let same_window_moved = state.last.map(|key| key.0) == Some(foreground as isize)
        && state.last != Some(move_key);
    if same_window_moved
        && state.screen_perch.is_none()
        && !PEEK_REQUESTED.load(Ordering::SeqCst)
    {
        state.window_moving_until = Some(Instant::now() + Duration::from_millis(450));
        if state.mode == Mode::Perch {
            if let (Some(placed), Some(old)) = (state.placed, state.last) {
                if let Some(pet) = app.get_webview_window("pet") {
                    if let Ok(size) = pet.outer_size() {
                        let s = size.width as f64 / 300.0;
                        let (dx, dy) = (rect.left - old.1, rect.top - old.2);
                        let rect_t = (rect.left, rect.top, rect.right, rect.bottom);
                        let work_t = (work.left, work.top, work.right, work.bottom);
                        let (mut x, mut y) = match state.edge {
                            // Keep her place along the edge, pin to the
                            // edge line itself (resize-proof).
                            Some(Edge::Top) | Some(Edge::Bottom) => {
                                let (_, ey) = edge_position(state.edge.unwrap(), rect_t, work_t, s);
                                let anchor_x = (placed.0 + (150.0 * s).round() as i32 + dx)
                                    .clamp(rect.left + (80.0 * s).round() as i32, rect.right - (80.0 * s).round() as i32);
                                (anchor_x - (150.0 * s).round() as i32, ey)
                            }
                            Some(Edge::Left) | Some(Edge::Right) => {
                                let (ex, _) = edge_position(state.edge.unwrap(), rect_t, work_t, s);
                                let anchor_y = (placed.1 + (210.0 * s).round() as i32 + dy)
                                    .clamp(rect.top + (130.0 * s).round() as i32, rect.bottom - (90.0 * s).round() as i32);
                                (ex, anchor_y - (210.0 * s).round() as i32)
                            }
                            // Taskbar seat / no perch art: plain ride.
                            _ => (placed.0 + dx, placed.1 + dy),
                        };
                        // Moved partly off-screen or maximized: stay
                        // visible now, re-perch properly once it settles.
                        let headroom = (148.0 * pet_scale_of(app) * 1.1 * 0.56 * s).round() as i32;
                        let edge_unusable = match state.edge {
                            Some(Edge::Top) => rect.top - work.top < headroom,
                            Some(Edge::Left) => rect.left < work.left,
                            Some(Edge::Right) => rect.right > work.right,
                            Some(Edge::Bottom) => rect.bottom > work.bottom,
                            _ => false,
                        };
                        if edge_unusable {
                            state.reperch_after_move = true;
                        }
                        x = x.clamp(
                            work.left - (110.0 * s).round() as i32,
                            work.right - (190.0 * s).round() as i32,
                        );
                        y = y.clamp(
                            work.top - (170.0 * s).round() as i32,
                            work.bottom - (250.0 * s).round() as i32,
                        );
                        let _ = pet.set_position(PhysicalPosition::new(x, y));
                        state.placed = Some((x, y));
                    }
                }
            }
            // The timed wander must not fire mid-move or right after it.
            if let Some(at) = state.next_switch {
                let soon = Instant::now() + Duration::from_secs(10);
                if at < soon {
                    state.next_switch = Some(soon);
                }
            }
        }
        state.last = Some(move_key);
        return;
    }
    // The move settled but left her edge unusable: re-perch from scratch
    // on the same window (eligible edges only, as usual). If weather is
    // playing, the hold below turns this into a deferred follow instead.
    if state.reperch_after_move
        && state
            .window_moving_until
            .map(|until| Instant::now() >= until)
            .unwrap_or(true)
    {
        state.reperch_after_move = false;
        state.last = None;
        state.next_switch = Some(Instant::now());
    }
    // Still settling after a move: nothing fires until the debounce ends.
    if state
        .window_moving_until
        .map(|until| Instant::now() < until)
        .unwrap_or(false)
        && !PEEK_REQUESTED.load(Ordering::SeqCst)
    {
        return;
    }
    // Weather playing: she stays where she is until it finishes — no
    // follow crawl to a newly focused window, no timed edge change.
    // Remember that a follow is owed so it happens the moment the moment
    // ends. Fullscreen hiding above still applies, and a peek request
    // outranks the weather (the renderer cancels it before asking).
    if weather_hold_active() && !PEEK_REQUESTED.load(Ordering::SeqCst) {
        let key: PerchKey = (foreground as isize, rect.left, rect.top, rect.right, rect.bottom);
        let timer_due = state
            .next_switch
            .map(|at| Instant::now() >= at)
            .unwrap_or(false);
        if state.screen_perch.is_none() && (state.last != Some(key) || timer_due) {
            state.weather_deferred = true;
        }
        return;
    }
    // A screen-edge perch the user dragged her into is sticky: no window
    // perch / ground wander steals her back. A peek request overrides it.
    // (Fullscreen hiding above still applies.)
    if state.screen_perch.is_some() {
        if PEEK_REQUESTED.load(Ordering::SeqCst) {
            state.screen_perch = None;
        } else {
            return;
        }
    }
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
    if peek {
        // A peek announcement outranks the weather; the renderer already
        // cancelled the moment, this just drops any stale hold with it.
        clear_weather_hold();
        state.weather_held = false;
        state.weather_deferred = false;
    }
    let window_changed = state.last != Some(key);
    let timer_due = state
        .next_switch
        .map(|at| Instant::now() >= at)
        .unwrap_or(false);
    if !peek && !enabled {
        return;
    }
    if enabled && !peek && !window_changed && !timer_due {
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

    // Sometimes the ground plane wins over an edge: stand on the window top
    // (or the taskbar) and stroll there. Never for a peek.
    if !peek
        && cfg_bool(app, "groundStroll", true)
        && pack_has_perch_poses(app)
        && state.next_rand() % 5 < 2
    {
        let rect_t = (rect.left, rect.top, rect.right, rect.bottom);
        let work_t = (work.left, work.top, work.right, work.bottom);
        let kind = if window_is_ground(rect_t, work_t, s) && state.next_rand() % 4 != 0 {
            GroundKind::Window(foreground as isize)
        } else {
            GroundKind::Taskbar
        };
        // Timed wander only while she is still where she was left.
        let still_there = !timer_due
            || match (state.placed, pet.outer_position()) {
                (Some(placed), Ok(pos)) => {
                    (pos.x - placed.0).abs() <= 4 && (pos.y - placed.1).abs() <= 4
                }
                _ => false,
            };
        if still_there && enter_ground(app, state, kind, rect_t, work_t, s) {
            state.last = Some(key);
            return;
        }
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
        state.mode = Mode::Perch;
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

// ============================================================================
// Ground planes, umbrella descent, drag dwell — the 0.7.3 behaviour.
//
// The window's top edge and the taskbar's top are ground she can stand and
// walk on. Dragging her near a screen/window edge and dwelling there arms a
// snap preview; releasing perches her into that edge. Releasing over blank
// space floats her down with her umbrella to the nearest ground below
// (window top when she is above a usable window, else the taskbar top).
// Throwing is gone.
// ============================================================================

#[cfg(target_os = "windows")]
fn cfg_bool(app: &AppHandle, key: &str, default: bool) -> bool {
    app.try_state::<ConfigState>()
        .and_then(|state| state.get(key).as_bool())
        .unwrap_or(default)
}

#[cfg(target_os = "windows")]
fn cfg_f64(app: &AppHandle, key: &str, default: f64) -> f64 {
    app.try_state::<ConfigState>()
        .and_then(|state| state.get(key).as_f64())
        .unwrap_or(default)
}

#[cfg(target_os = "windows")]
struct FgInfo {
    hwnd: isize,
    rect: (i32, i32, i32, i32),
    work: (i32, i32, i32, i32),
    fullscreen: bool,
}

/// Foreground window frame + work area, or None for our own windows, shell
/// windows, minimized/invisible or tiny windows.
#[cfg(target_os = "windows")]
fn fg_info() -> Option<FgInfo> {
    use win32::*;
    let foreground = unsafe { GetForegroundWindow() };
    if foreground.is_null() {
        return None;
    }
    let mut process_id: u32 = 0;
    unsafe { GetWindowThreadProcessId(foreground, &mut process_id) };
    if process_id == std::process::id() {
        return None;
    }
    if unsafe { IsIconic(foreground) } != 0 || unsafe { IsWindowVisible(foreground) } == 0 {
        return None;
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
            return None;
        }
    }
    let rect = window_rect_of(foreground as isize)?;
    if rect.2 - rect.0 < 320 || rect.3 - rect.1 < 200 {
        return None;
    }
    const MONITOR_DEFAULTTONEAREST: u32 = 2;
    let monitor = unsafe { MonitorFromWindow(foreground, MONITOR_DEFAULTTONEAREST) };
    if monitor.is_null() {
        return None;
    }
    let mut info = MonitorInfo {
        cb_size: std::mem::size_of::<MonitorInfo>() as u32,
        monitor: Rect::default(),
        work: Rect::default(),
        flags: 0,
    };
    if unsafe { GetMonitorInfoW(monitor, &mut info) } == 0 {
        return None;
    }
    let screen = (info.monitor.left, info.monitor.top, info.monitor.right, info.monitor.bottom);
    let work = (info.work.left, info.work.top, info.work.right, info.work.bottom);
    let fullscreen = rect.0 <= screen.0 + 2
        && rect.1 <= screen.1 + 2
        && rect.2 >= screen.2 - 2
        && rect.3 >= screen.3 - 2;
    Some(FgInfo {
        hwnd: foreground as isize,
        rect,
        work,
        fullscreen,
    })
}

/// DWM frame bounds of any window handle; None if it is gone/hidden.
#[cfg(target_os = "windows")]
fn window_rect_of(hwnd: isize) -> Option<(i32, i32, i32, i32)> {
    use win32::*;
    let handle = hwnd as Hwnd;
    if handle.is_null() || unsafe { IsWindow(handle) } == 0 {
        return None;
    }
    if unsafe { IsIconic(handle) } != 0 || unsafe { IsWindowVisible(handle) } == 0 {
        return None;
    }
    const DWMWA_EXTENDED_FRAME_BOUNDS: u32 = 9;
    let mut rect = Rect::default();
    let dwm_ok = unsafe {
        DwmGetWindowAttribute(
            handle,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut rect as *mut Rect as *mut std::ffi::c_void,
            std::mem::size_of::<Rect>() as u32,
        )
    } == 0;
    if !dwm_ok && unsafe { GetWindowRect(handle, &mut rect) } == 0 {
        return None;
    }
    Some((rect.left, rect.top, rect.right, rect.bottom))
}

/// Seconds since the last keyboard/mouse input (rate only, never content).
#[cfg(target_os = "windows")]
fn user_idle_secs() -> u32 {
    use win32::*;
    let mut info = LastInputInfo {
        cb_size: std::mem::size_of::<LastInputInfo>() as u32,
        time: 0,
    };
    if unsafe { GetLastInputInfo(&mut info) } == 0 {
        return 0;
    }
    unsafe { GetTickCount().wrapping_sub(info.time) / 1000 }
}

/// Anchor-x range for walking on a window's top edge: clear of the
/// minimize/maximize/close buttons at the right end.
#[cfg(target_os = "windows")]
fn window_ground_range(rect: (i32, i32, i32, i32), s: f64) -> (i32, i32) {
    (
        rect.0 + (70.0 * s).round() as i32,
        rect.2 - (150.0 * s).round() as i32,
    )
}

/// Anchor-x range for the taskbar top: clear of Start/search/widgets on the
/// left and the tray/clock on the right (approximate, Win11 layout).
#[cfg(target_os = "windows")]
fn taskbar_ground_range(work: (i32, i32, i32, i32), s: f64) -> (i32, i32) {
    (
        work.0 + (230.0 * s).round() as i32,
        work.2 - (270.0 * s).round() as i32,
    )
}

/// Is this window's top edge usable ground? Wide enough, and not maximized
/// (a maximized top edge is the screen's top — nowhere to stand).
#[cfg(target_os = "windows")]
fn window_is_ground(rect: (i32, i32, i32, i32), work: (i32, i32, i32, i32), s: f64) -> bool {
    rect.2 - rect.0 >= (420.0 * s).round() as i32 && rect.1 > work.1 + (90.0 * s).round() as i32
}

#[cfg(target_os = "windows")]
fn pet_scale_of(app: &AppHandle) -> f64 {
    cfg_f64(app, "petScale", 1.0).clamp(0.65, 1.6)
}

/// Work area of the monitor the pet window is currently on, as
/// (left, top, right, bottom). Its bottom is the taskbar's top edge.
#[cfg(target_os = "windows")]
fn pet_work_area(pet: &tauri::WebviewWindow) -> Option<(i32, i32, i32, i32)> {
    let monitor = pet.current_monitor().ok().flatten()?;
    let area = monitor.work_area();
    Some((
        area.position.x,
        area.position.y,
        area.position.x + area.size.width as i32,
        area.position.y + area.size.height as i32,
    ))
}

/// While dragging: watch for an edge dwell (snap preview) and report the
/// landing-shadow distance. Never moves the window.
#[cfg(target_os = "windows")]
fn drag_watch(app: &AppHandle, state: &mut PerchState) {
    let Some(pet) = app.get_webview_window("pet") else {
        return;
    };
    let (Ok(size), Ok(pos)) = (pet.outer_size(), pet.outer_position()) else {
        return;
    };
    let s = size.width as f64 / 300.0;
    let anchor_x = pos.x + (150.0 * s).round() as i32;
    let anchor_y = pos.y + (210.0 * s).round() as i32;
    let feet_y = pos.y + (293.0 * s).round() as i32;
    // Refresh the last eligible window while we can (foreground is usually
    // still the app she was grabbed from).
    if let Some(fg) = fg_info() {
        if !fg.fullscreen {
            state.last_rect = Some(fg.rect);
            state.last_work = Some(fg.work);
            state.last = Some((fg.hwnd, fg.rect.0, fg.rect.1, fg.rect.2, fg.rect.3));
        }
    }
    // Screen edges come from the pet's own monitor so they work even with
    // no eligible foreground window (desktop, shell) and on any display.
    let screen_work = pet_work_area(&pet).or(state.last_work);
    if state.last_work.is_none() {
        state.last_work = screen_work;
    }
    let rect_work = match (state.last_rect, state.last_work) {
        (Some(rect), Some(work)) => Some((rect, work)),
        _ => None,
    };
    if rect_work.is_none() && screen_work.is_none() {
        return;
    }
    // Nearest edge within reach. Window edges measure anchor distance (the
    // anchor can cross a window edge). Screen edges must measure the
    // *body's* gap to the edge: dragging clamps her visible box inside the
    // work area, so the anchor (window centre) can never get closer than
    // roughly a half body width to a side edge, or 83 logical px (feet at
    // y=293, anchor at y=210) to the taskbar top — an anchor-distance
    // threshold would never fire there. Screen top is deliberately not a
    // snap target: releasing there is a blank-area umbrella landing.
    let threshold = (56.0 * s).round() as i32;
    let headroom = (148.0 * pet_scale_of(app) * 1.1 * 0.56 * s).round() as i32;
    let mut best: Option<((Edge, bool), i32)> = None;
    let mut consider = |edge: Edge, screen: bool, gap: i32, along_ok: bool| {
        if along_ok && gap <= threshold && best.map(|(_, d)| gap < d).unwrap_or(true) {
            best = Some(((edge, screen), gap));
        }
    };
    if let Some((rect, work)) = rect_work {
        if rect.1 - work.1 >= headroom {
            consider(Edge::Top, false, (anchor_y - rect.1).abs(), anchor_x >= rect.0 && anchor_x <= rect.2);
        }
        consider(Edge::Bottom, false, (anchor_y - rect.3).abs(), anchor_x >= rect.0 && anchor_x <= rect.2);
        consider(Edge::Left, false, (anchor_x - rect.0).abs(), anchor_y >= rect.1 && anchor_y <= rect.3);
        consider(Edge::Right, false, (anchor_x - rect.2).abs(), anchor_y >= rect.1 && anchor_y <= rect.3);
    }
    if let Some(work) = screen_work {
        // Half her drawn body width (logical), so gap ~0 when the clamp
        // has her pressed flush against the screen edge.
        let half_body = (72.0 * pet_scale_of(app) * s).round() as i32;
        let feet_gap = (83.0 * s).round() as i32;
        consider(Edge::Left, true, anchor_x - work.0 - half_body, anchor_y >= work.1 && anchor_y <= work.3);
        consider(Edge::Right, true, work.2 - anchor_x - half_body, anchor_y >= work.1 && anchor_y <= work.3);
        // Bottom screen edge = the taskbar's top edge line (work.3).
        consider(Edge::Bottom, true, work.3 - anchor_y - feet_gap, anchor_x >= work.0 && anchor_x <= work.2);
    }
    let dwell_ms = cfg_f64(app, "snapDwellMs", 1000.0).clamp(200.0, 3000.0) as u64;
    match best {
        Some((target, _)) => {
            let edge = target.0;
            if state.dwell_target != Some(target) {
                state.dwell_target = Some(target);
                state.dwell_since = Some(Instant::now());
                if state.preview_armed {
                    state.preview_armed = false;
                    emit_edge(app, "preview:none");
                }
            } else if !state.preview_armed
                && state
                    .dwell_since
                    .map(|since| since.elapsed() >= Duration::from_millis(dwell_ms))
                    .unwrap_or(false)
            {
                state.preview_armed = true;
                emit_edge(app, &format!("preview:{}", edge.name()));
            }
        }
        None => {
            state.dwell_target = None;
            state.dwell_since = None;
            if state.preview_armed {
                state.preview_armed = false;
                emit_edge(app, "preview:none");
            }
        }
    }
    // Landing shadow: how far the ground below is, as a 0..1 fraction.
    let ground_y = ground_below(state, anchor_x, feet_y, s).map(|(_, y, _, _)| y);
    if let Some(ground_y) = ground_y {
        let fraction = ((ground_y - feet_y) as f64 / (700.0 * s)).clamp(0.0, 1.0);
        if (fraction - state.last_shadow).abs() > 0.03 {
            state.last_shadow = fraction;
            let _ = app.emit_to("pet", "karina-shadow", fraction);
        }
    }
}

/// The ground directly below an anchor x: the last foreground window's top
/// when she is above a usable window, otherwise the taskbar top.
/// Returns (kind, ground_y, min_x, max_x).
#[cfg(target_os = "windows")]
fn ground_below(
    state: &PerchState,
    anchor_x: i32,
    feet_y: i32,
    s: f64,
) -> Option<(GroundKind, i32, i32, i32)> {
    let work = state.last_work?;
    if let (Some(rect), Some(key)) = (state.last_rect, state.last) {
        if window_is_ground(rect, work, s)
            && anchor_x >= rect.0
            && anchor_x <= rect.2
            && feet_y <= rect.1 + (30.0 * s).round() as i32
        {
            let (min_x, max_x) = window_ground_range(rect, s);
            return Some((GroundKind::Window(key.0), rect.1, min_x, max_x));
        }
    }
    let (min_x, max_x) = taskbar_ground_range(work, s);
    Some((GroundKind::Taskbar, work.3, min_x, max_x))
}

/// Drag released: snap-perch if the dwell preview was armed, umbrella down
/// to the ground below otherwise (or stay put when umbrella landing is off).
#[cfg(target_os = "windows")]
fn handle_drop(app: &AppHandle, state: &mut PerchState) {
    weather_outranked(state);
    let Some(pet) = app.get_webview_window("pet") else {
        return;
    };
    let (Ok(size), Ok(pos)) = (pet.outer_size(), pet.outer_position()) else {
        return;
    };
    let s = size.width as f64 / 300.0;
    let anchor_x = pos.x + (150.0 * s).round() as i32;
    let feet_y = pos.y + (293.0 * s).round() as i32;
    if let Some(fg) = fg_info() {
        if !fg.fullscreen {
            state.last_rect = Some(fg.rect);
            state.last_work = Some(fg.work);
            state.last = Some((fg.hwnd, fg.rect.0, fg.rect.1, fg.rect.2, fg.rect.3));
        }
    }
    // Screen-edge snap / blank-area landing still need a work area when no
    // eligible foreground window was ever seen (e.g. dropped on desktop).
    if state.last_work.is_none() {
        state.last_work = pet_work_area(&pet);
    }
    let preview = if state.preview_armed { state.dwell_target } else { None };
    state.dwell_target = None;
    state.dwell_since = None;
    state.preview_armed = false;
    state.last_shadow = -1.0;
    let _ = app.emit_to("pet", "karina-shadow", -1.0);
    if let Some((edge, screen)) = preview {
        // Dwell-snap: perch straight into the edge, no falling. Screen
        // edges pin the anchor to the screen edge line itself (bottom =
        // taskbar top, work.3), keeping her place along the edge; window
        // edges keep the existing rect-based placement.
        let placed = if screen {
            pet_work_area(&pet).or(state.last_work).map(|work| {
                let anchor_y = pos.y + (210.0 * s).round() as i32;
                let (ax, ay) = match edge {
                    Edge::Left => (work.0, anchor_y.clamp(work.1 + (130.0 * s).round() as i32, work.3 - (90.0 * s).round() as i32)),
                    Edge::Right => (work.2, anchor_y.clamp(work.1 + (130.0 * s).round() as i32, work.3 - (90.0 * s).round() as i32)),
                    // Head + paws over the taskbar's top edge, body below it.
                    Edge::Bottom => (anchor_x.clamp(work.0 + (80.0 * s).round() as i32, work.2 - (80.0 * s).round() as i32), work.3),
                    _ => (anchor_x, anchor_y),
                };
                (ax - (150.0 * s).round() as i32, ay - (210.0 * s).round() as i32)
            })
        } else {
            match (state.last_rect, state.last_work) {
                (Some(rect), Some(work)) => {
                    let (x, y) = edge_position(edge, rect, work, s);
                    Some(match edge {
                        Edge::Top | Edge::Bottom => (pos.x, y),
                        Edge::Left | Edge::Right => (x, pos.y),
                        Edge::Taskbar => (x, y),
                    })
                }
                _ => None,
            }
        };
        if let Some((x, y)) = placed {
            if crawl_to(app, &pet, x, y) {
                state.mode = Mode::Perch;
                state.edge = Some(edge);
                state.placed = Some((x, y));
                if screen {
                    // Sticky: no timed wander, no window-perch steal.
                    state.screen_perch = Some(edge);
                    state.next_switch = None;
                } else {
                    state.screen_perch = None;
                    state.arm_switch();
                }
                emit_edge(app, edge.name());
            }
            return;
        }
    }
    state.screen_perch = None;
    if !cfg_bool(app, "umbrellaLanding", true) {
        state.mode = Mode::Manual;
        state.placed = Some((pos.x, pos.y));
        emit_edge(app, "none");
        return;
    }
    let Some((kind, ground_y, min_x, max_x)) = ground_below(state, anchor_x, feet_y, s) else {
        state.mode = Mode::Manual;
        emit_edge(app, "none");
        return;
    };
    start_descend(app, state, kind, ground_y, min_x, max_x, anchor_x, feet_y, s);
}

/// Drop / come-here / descent all outrank the weather: the renderer
/// cancels the moment for each, and any stale hold or owed follow goes
/// with it so nothing yanks her away afterwards.
#[cfg(target_os = "windows")]
fn weather_outranked(state: &mut PerchState) {
    clear_weather_hold();
    state.weather_held = false;
    state.weather_deferred = false;
}

#[cfg(target_os = "windows")]
fn start_descend(
    app: &AppHandle,
    state: &mut PerchState,
    kind: GroundKind,
    ground_y: i32,
    min_x: i32,
    max_x: i32,
    anchor_x: i32,
    feet_y: i32,
    s: f64,
) {
    // Includes the safety exception: her ground window closing under her
    // mid-weather floats her to the taskbar, weather or not.
    weather_outranked(state);
    state.screen_perch = None;
    let hop = ground_y - feet_y < (130.0 * s).round() as i32;
    state.descend = Some(Descend {
        kind,
        target_y: ground_y,
        min_x,
        max_x,
        x: anchor_x.clamp(min_x, max_x),
        started: Instant::now(),
        hop,
        rect: state.last_rect,
    });
    state.mode = Mode::Descend;
    state.ground = None;
    emit_edge(app, if hop { "hop" } else { "descend" });
}

/// One step of ground walking / descending / drop / come-here. Returns true
/// when it consumed the tick (perch logic should not also run).
#[cfg(target_os = "windows")]
fn active_tick(app: &AppHandle, state: &mut PerchState) -> bool {
    let drop = DROP_REQUESTED.swap(false, Ordering::SeqCst);
    let come = COME_REQUESTED.swap(false, Ordering::SeqCst);
    if !drop && !come && state.mode != Mode::Ground && state.mode != Mode::Descend {
        return false;
    }
    // Fullscreen still hides her, whatever she was doing.
    if let Some(fg) = fg_info() {
        if fg.fullscreen {
            if !state.hidden_fullscreen {
                if let Some(pet) = app.get_webview_window("pet") {
                    let _ = pet.hide();
                }
                state.hidden_fullscreen = true;
            }
            return true;
        }
        state.last_rect = Some(fg.rect);
        state.last_work = Some(fg.work);
        if weather_hold_active() {
            // On the ground during weather she does not crawl over to a
            // newly focused window either; remember the follow is owed
            // (compared by handle, so her own ground window merely moving
            // does not count) and keep `last` as the pre-weather window
            // so switching back un-owes it.
            if state.mode == Mode::Ground {
                state.weather_deferred =
                    state.last.map(|key| key.0) != Some(fg.hwnd);
            }
        } else {
            state.last = Some((fg.hwnd, fg.rect.0, fg.rect.1, fg.rect.2, fg.rect.3));
        }
    }
    if state.hidden_fullscreen {
        state.hidden_fullscreen = false;
        if let Some(pet) = app.get_webview_window("pet") {
            let _ = pet.show();
        }
    }
    if come {
        come_here(app, state);
        return true;
    }
    if drop {
        handle_drop(app, state);
        return true;
    }
    match state.mode {
        Mode::Descend => descend_step(app, state),
        Mode::Ground => ground_step(app, state),
        _ => {}
    }
    true
}

#[cfg(target_os = "windows")]
fn come_here(app: &AppHandle, state: &mut PerchState) {
    use win32::*;
    weather_outranked(state);
    state.screen_perch = None;
    let Some(pet) = app.get_webview_window("pet") else {
        return;
    };
    let Ok(size) = pet.outer_size() else { return };
    let s = size.width as f64 / 300.0;
    let mut point = Point { x: 0, y: 0 };
    if unsafe { GetCursorPos(&mut point) } == 0 {
        return;
    }
    // Crawl to beside the cursor, then float down to the ground below it.
    let x = point.x - (150.0 * s).round() as i32;
    let y = point.y - (210.0 * s).round() as i32;
    if crawl_to(app, &pet, x, y) {
        let feet_y = y + (293.0 * s).round() as i32;
        if cfg_bool(app, "umbrellaLanding", true) {
            if let Some((kind, ground_y, min_x, max_x)) =
                ground_below(state, point.x, feet_y, s)
            {
                start_descend(app, state, kind, ground_y, min_x, max_x, point.x, feet_y, s);
                return;
            }
        }
        state.mode = Mode::Manual;
        state.placed = Some((x, y));
        emit_edge(app, "none");
    }
}

#[cfg(target_os = "windows")]
fn descend_step(app: &AppHandle, state: &mut PerchState) {
    let Some(pet) = app.get_webview_window("pet") else {
        return;
    };
    let (Ok(size), Ok(pos)) = (pet.outer_size(), pet.outer_position()) else {
        return;
    };
    let s = size.width as f64 / 300.0;
    let last_work = state.last_work;
    let Some(descend) = state.descend.as_mut() else {
        state.mode = Mode::Manual;
        return;
    };
    // Retarget if the ground window moved or vanished mid-descent.
    if let GroundKind::Window(hwnd) = descend.kind {
        match window_rect_of(hwnd) {
            Some(rect) => {
                if Some(rect) != descend.rect {
                    descend.rect = Some(rect);
                    descend.target_y = rect.1;
                    let (min_x, max_x) = window_ground_range(rect, s);
                    descend.min_x = min_x;
                    descend.max_x = max_x;
                    descend.x = descend.x.clamp(min_x, max_x);
                }
            }
            None => {
                if let Some(work) = last_work {
                    let (min_x, max_x) = taskbar_ground_range(work, s);
                    descend.kind = GroundKind::Taskbar;
                    descend.target_y = work.3;
                    descend.min_x = min_x;
                    descend.max_x = max_x;
                    descend.x = descend.x.clamp(min_x, max_x);
                    descend.rect = None;
                }
            }
        }
    }
    let feet_y = pos.y + (293.0 * s).round() as i32;
    let speed = if descend.hop { 340.0 } else { 150.0 } * s;
    let step = (speed * 0.05).round() as i32;
    let sway = if descend.hop {
        0.0
    } else {
        (descend.started.elapsed().as_secs_f64() * 2.4).sin() * 14.0 * s
    } as i32;
    let target_x = descend.x + sway - (150.0 * s).round() as i32;
    if feet_y + step >= descend.target_y {
        // Touch down: feet exactly on the ground line.
        let y = descend.target_y - (293.0 * s).round() as i32;
        let x = descend.x - (150.0 * s).round() as i32;
        let _ = pet.set_position(PhysicalPosition::new(x, y));
        let kind = descend.kind;
        let (min_x, max_x, ground_y, rect) =
            (descend.min_x, descend.max_x, descend.target_y, descend.rect);
        state.descend = None;
        state.mode = Mode::Ground;
        state.ground = Some(Ground {
            kind,
            y: ground_y,
            min_x,
            max_x,
            dir: if state.next_rand() % 2 == 0 { -1 } else { 1 },
            act: GroundAct::Idle,
            until: Instant::now() + Duration::from_secs(6 + state.next_rand() % 10),
            rect,
        });
        state.placed = Some((x, y));
        emit_edge(app, "landed");
        return;
    }
    let _ = pet.set_position(PhysicalPosition::new(target_x, pos.y + step.max(1)));
}

#[cfg(target_os = "windows")]
fn ground_step(app: &AppHandle, state: &mut PerchState) {
    let Some(pet) = app.get_webview_window("pet") else {
        return;
    };
    let (Ok(size), Ok(pos)) = (pet.outer_size(), pet.outer_position()) else {
        return;
    };
    let s = size.width as f64 / 300.0;
    // Randomness up front: `ground` borrows state.ground for the whole step.
    let roll = state.next_rand() % 100;
    let secs_rand = state.next_rand();
    let flip_rand = state.next_rand();
    let jump_rand = state.next_rand();
    let last_work = state.last_work;
    let Some(ground) = state.ground.as_mut() else {
        state.mode = Mode::Manual;
        return;
    };
    // Follow the ground window; if it closes/minimizes, float to the taskbar.
    if let GroundKind::Window(hwnd) = ground.kind {
        match window_rect_of(hwnd) {
            Some(rect) => {
                if Some(rect) != ground.rect {
                    // Ride the moving window at the same relative spot,
                    // clamped into the (possibly resized) walking range;
                    // walking pauses until the window settles.
                    let old = ground.rect.unwrap_or(rect);
                    let dx = rect.0 - old.0;
                    ground.rect = Some(rect);
                    ground.y = rect.1;
                    let (min_x, max_x) = window_ground_range(rect, s);
                    ground.min_x = min_x;
                    ground.max_x = max_x;
                    let anchor_x = (pos.x + (150.0 * s).round() as i32 + dx).clamp(min_x, max_x);
                    let x = anchor_x - (150.0 * s).round() as i32;
                    let y = ground.y - (293.0 * s).round() as i32;
                    let _ = pet.set_position(PhysicalPosition::new(x, y));
                    state.placed = Some((x, y));
                    state.window_moving_until =
                        Some(Instant::now() + Duration::from_millis(450));
                    return;
                }
            }
            None => {
                let anchor_x = pos.x + (150.0 * s).round() as i32;
                let feet_y = pos.y + (293.0 * s).round() as i32;
                state.ground = None;
                if let Some(work) = last_work {
                    let (min_x, max_x) = taskbar_ground_range(work, s);
                    start_descend(
                        app,
                        state,
                        GroundKind::Taskbar,
                        work.3,
                        min_x,
                        max_x,
                        anchor_x,
                        feet_y,
                        s,
                    );
                } else {
                    state.mode = Mode::Manual;
                    emit_edge(app, "none");
                }
                return;
            }
        }
    }
    // Weather playing: stay put and finish it — no strolling, no activity
    // change (sitting/sleeping would cancel the moment), no umbrella jump.
    // Following her ground window as it moves, and floating to the taskbar
    // if it closes under her, already happened above: safety over weather.
    // Same freeze while her ground window is being moved: ride it, do not
    // walk or change activity until it settles.
    if weather_hold_active()
        || state
            .window_moving_until
            .map(|until| Instant::now() < until)
            .unwrap_or(false)
    {
        return;
    }
    let anchor_x = pos.x + (150.0 * s).round() as i32;
    // Activity cycle: stroll when the user is quiet, rest while they work.
    if Instant::now() >= ground.until {
        let stroll = cfg_bool(app, "groundStroll", true);
        let quiet = user_idle_secs() >= 15;
        ground.act = if stroll && quiet && roll < 55 {
            GroundAct::Walk
        } else if roll < 70 {
            GroundAct::Idle
        } else if roll < 82 {
            GroundAct::Sit
        } else if roll < 92 {
            GroundAct::Sleep
        } else {
            GroundAct::Stretch
        };
        let secs = match ground.act {
            GroundAct::Walk => 18 + secs_rand % 30,
            GroundAct::Sleep => 40 + secs_rand % 50,
            GroundAct::Stretch => 3,
            _ => 12 + secs_rand % 25,
        };
        ground.until = Instant::now() + Duration::from_secs(secs);
        if ground.act == GroundAct::Walk && flip_rand % 2 == 0 {
            ground.dir = -ground.dir;
        }
        emit_edge(
            app,
            &format!(
                "ground:{}:{}",
                ground.act.name(),
                if ground.dir < 0 { "left" } else { "right" }
            ),
        );
    }
    if ground.act != GroundAct::Walk {
        return;
    }
    // Walk, turning at the ends of the ground. Now and then, at the end of
    // a window-top ground, she umbrella-jumps down to the taskbar herself.
    let step = ((58.0 * s * 0.05).round() as i32).max(1) * ground.dir;
    let next_x = anchor_x + step;
    if next_x <= ground.min_x || next_x >= ground.max_x {
        let at_window = matches!(ground.kind, GroundKind::Window(_));
        if at_window && jump_rand % 4 == 0 {
            if let Some(work) = last_work {
                let feet_y = pos.y + (293.0 * s).round() as i32;
                state.ground = None;
                let (min_x, max_x) = taskbar_ground_range(work, s);
                start_descend(
                    app,
                    state,
                    GroundKind::Taskbar,
                    work.3,
                    min_x,
                    max_x,
                    anchor_x,
                    feet_y,
                    s,
                );
                return;
            }
        }
        ground.dir = -ground.dir;
        emit_edge(
            app,
            &format!(
                "ground:walk:{}",
                if ground.dir < 0 { "left" } else { "right" }
            ),
        );
        return;
    }
    let y = ground.y - (293.0 * s).round() as i32;
    let _ = pet.set_position(PhysicalPosition::new(pos.x + step, y));
    state.placed = Some((pos.x + step, y));
}

/// Enter ground mode on the foreground window's top (or the taskbar),
/// crawling there first. Used by the perch wander instead of an edge.
#[cfg(target_os = "windows")]
fn enter_ground(
    app: &AppHandle,
    state: &mut PerchState,
    kind: GroundKind,
    rect: (i32, i32, i32, i32),
    work: (i32, i32, i32, i32),
    s: f64,
) -> bool {
    let Some(pet) = app.get_webview_window("pet") else {
        return false;
    };
    let (ground_y, min_x, max_x) = match kind {
        GroundKind::Window(_) => {
            let (min_x, max_x) = window_ground_range(rect, s);
            (rect.1, min_x, max_x)
        }
        GroundKind::Taskbar => {
            let (min_x, max_x) = taskbar_ground_range(work, s);
            (work.3, min_x, max_x)
        }
    };
    if max_x - min_x < (120.0 * s).round() as i32 {
        return false;
    }
    let anchor_x = (min_x + max_x) / 2;
    let x = anchor_x - (150.0 * s).round() as i32;
    let y = ground_y - (293.0 * s).round() as i32;
    if !crawl_to(app, &pet, x, y) {
        return false;
    }
    state.mode = Mode::Ground;
    state.edge = None;
    state.placed = Some((x, y));
    state.ground = Some(Ground {
        kind,
        y: ground_y,
        min_x,
        max_x,
        dir: if state.next_rand() % 2 == 0 { -1 } else { 1 },
        act: GroundAct::Idle,
        until: Instant::now() + Duration::from_secs(4 + state.next_rand() % 8),
        rect: match kind {
            GroundKind::Window(_) => Some(rect),
            GroundKind::Taskbar => None,
        },
    });
    emit_edge(app, "ground:idle:right");
    true
}
