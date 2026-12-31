// ============================================================================
// Perching — the pet drapes itself over the foreground window's edges
// (Windows only).
//
// A background thread polls the foreground window while `perchOnWindow`
// is on (400 ms idle perch poll; finer while crawling / on a ground /
// dragging). While she is perched on a window edge or standing on a
// window-top ground, a dedicated glue thread additionally rides that
// window frame-by-frame — a WinEventHook on EVENT_OBJECT_LOCATIONCHANGE
// plus an 8 ms poll fallback — so dragging the window carries her in
// the same instant, visually stuck to it, instead of her catching up
// at the next perch tick (Yunny: 粘在上面，跟着一起移动). A pack that declares `perch-top` / `perch-bottom` /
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
// "left" / "right" / "none", plus "moving:<dir>" while crawling; a
// screen side edge — or a window edge flush with the screen — is
// "screen:left" / "screen:right" so the shy hide slides off-screen
// instead of behind a window).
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

/// Clamp that can never panic: `i32::clamp` panics when `lo > hi`, which a
/// small window / narrow work area produces easily (e.g. anchor margins of
/// 80+80 px inside a 120 px-wide rect). An inverted range resolves to its
/// midpoint, i.e. centred in whatever space there actually is.
#[allow(dead_code)]
fn safe_clamp_i32(value: i32, lo: i32, hi: i32) -> i32 {
    if lo <= hi {
        value.clamp(lo, hi)
    } else {
        ((lo as i64 + hi as i64) / 2) as i32
    }
}

/// Float twin of [`safe_clamp_i32`]: inverted or NaN bounds (a hand-edited
/// config value) resolve to the midpoint / the value instead of panicking.
#[allow(dead_code)]
fn safe_clamp_f64(value: f64, lo: f64, hi: f64) -> f64 {
    if lo.is_nan() || hi.is_nan() {
        return if value.is_nan() { 0.0 } else { value };
    }
    if lo > hi {
        return (lo + hi) / 2.0;
    }
    if value.is_nan() {
        return lo;
    }
    value.clamp(lo, hi)
}

/// One-shot requests (peek / come-here / drop) carry the unix-ms instant
/// they were made; the perch thread discards any that sat unconsumed for
/// more than this long (hidden, dragging, ineligible foreground, ...) so a
/// stale request never fires minutes later out of nowhere.
const REQUEST_TTL_MS: i64 = 10_000;

/// A peek was requested through `karina_peek`; the thread consumes it.
/// Unix ms of the request, 0 = none pending.
static PEEK_REQUESTED_MS: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

fn request_stamp() -> i64 {
    now_ms().max(1)
}
fn peek_pending() -> bool {
    PEEK_REQUESTED_MS.load(Ordering::SeqCst) != 0
}
fn clear_peek() {
    PEEK_REQUESTED_MS.store(0, Ordering::SeqCst);
}

/// Ask the pet to peek over the foreground window's bottom edge (the
/// renderer calls this for a "peek": true message before announcing it).
#[tauri::command]
pub fn karina_peek() {
    PEEK_REQUESTED_MS.store(request_stamp(), Ordering::SeqCst);
}

/// The renderer ended a drag: the thread decides snap-perch vs umbrella
/// descent vs stay (see `handle_drop`). No more throwing.
static DROP_REQUESTED_MS: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
/// Right-click "come here": crawl to the cursor, then drop to its ground.
static COME_REQUESTED_MS: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
/// Right-click "hide for a while": unix seconds until which she stays hidden.
static HIDE_UNTIL_SECS: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
/// Tray "reset position" recovery: consumed by the perch thread, which owns
/// `PerchState` (it lives on that thread, so no other caller can touch it
/// directly — this flag is the hand-off).
static RESET_REQUESTED: AtomicBool = AtomicBool::new(false);

fn drop_pending() -> bool {
    DROP_REQUESTED_MS.load(Ordering::SeqCst) != 0
}
fn come_pending() -> bool {
    COME_REQUESTED_MS.load(Ordering::SeqCst) != 0
}

#[tauri::command]
pub fn karina_drop() {
    DROP_REQUESTED_MS.store(request_stamp(), Ordering::SeqCst);
}

#[tauri::command]
pub fn karina_come_here() {
    COME_REQUESTED_MS.store(request_stamp(), Ordering::SeqCst);
}

/// Recovery reset for the tray menu: forget every sticky perch state
/// (menu/fullscreen hiding, ground, screen-edge perch, manual placement,
/// crawl, pending one-shot requests) and show the pet. The state itself
/// lives on the perch thread, so this only clears the shared atomics,
/// shows the window at once, and flags the thread to clear `PerchState`
/// on its next tick (<=400 ms); she then re-perches from scratch if
/// `perchOnWindow` is on, or simply stays where the tray centred her.
/// If a fullscreen window is still foreground on her monitor the thread
/// hides her again — reset does not fight fullscreen.
///
/// Tray wiring: `crate::perch::reset_state(app);` (alongside the existing
/// `center_pet(app)`), where `app: &AppHandle`.
pub fn reset_state(app: &AppHandle) {
    HIDE_UNTIL_SECS.store(0, Ordering::SeqCst);
    clear_peek();
    DROP_REQUESTED_MS.store(0, Ordering::SeqCst);
    COME_REQUESTED_MS.store(0, Ordering::SeqCst);
    RESET_REQUESTED.store(true, Ordering::SeqCst);
    if let Some(pet) = app.get_webview_window("pet") {
        let _ = pet.show();
    }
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
    /// Crawling to a target as cancellable state-machine steps (never a
    /// blocking loop): drag / fullscreen / hide / a newer one-shot request
    /// interrupts her mid-crawl and the user's placement wins.
    Crawl,
    /// The user placed her; nobody moves her until a window change/drop.
    Manual,
}

/// How she arrived on a ground plane. `Auto` ground (the perch wander chose
/// it) follows config changes back to a perch; `Placed` ground (umbrella
/// landing after a drop / come-here) stays where the user put her when a
/// setting is switched off instead of crawling away from the placement.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum GroundOrigin {
    Auto,
    Placed,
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
    origin: GroundOrigin,
    /// Ground is not a terminal state: when this passes (and perching is
    /// on) she leaves the ground and wanders back to a window edge.
    exit_at: Instant,
    /// Her ground window became ineligible (maximized / moved off-screen)
    /// at this instant; if it stays ineligible past a short grace (the
    /// user may be dragging it back), she umbrella-descends to the taskbar.
    ineligible_since: Option<Instant>,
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
    origin: GroundOrigin,
}

/// What a finished crawl should settle into.
#[derive(Clone, Copy, Debug)]
enum CrawlDone {
    /// Drape over a window edge (or the taskbar seat).
    Perch {
        key: PerchKey,
        edge: Edge,
        peek: bool,
        enabled: bool,
    },
    /// No perch poses in the pack: sit on the top edge, original behaviour.
    SitTop { key: PerchKey },
    /// Arrive on a ground plane and start strolling there.
    Ground {
        key: PerchKey,
        kind: GroundKind,
        rect: Option<(i32, i32, i32, i32)>,
        ground_y: i32,
        min_x: i32,
        max_x: i32,
    },
    /// Drag dwell-snap into an edge (screen edges are sticky).
    Snap {
        edge: Edge,
        screen: bool,
        /// Window-edge snap target handle (None for screen edges), so a
        /// window that closed during the crawl is detected at arrival.
        hwnd: Option<isize>,
    },
    /// Come-here: arrive beside the cursor, then drop to its ground.
    Come { point: (i32, i32) },
}

impl CrawlDone {
    /// The foreground window this crawl is heading for, when it is a
    /// window-follow crawl (user-initiated snap/come crawls have none and
    /// are never cancelled by a foreground change).
    fn follow_key(self) -> Option<PerchKey> {
        match self {
            CrawlDone::Perch { key, .. }
            | CrawlDone::SitTop { key }
            | CrawlDone::Ground { key, .. } => Some(key),
            CrawlDone::Snap { .. } | CrawlDone::Come { .. } => None,
        }
    }
    fn is_peek(self) -> bool {
        matches!(self, CrawlDone::Perch { peek: true, .. })
    }
}

/// One in-flight crawl, advanced a step per tick at ~900 physical px/s.
struct Crawl {
    from: (i32, i32),
    to: (i32, i32),
    started: Instant,
    duration: Duration,
    done: CrawlDone,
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
    crawl: Option<Crawl>,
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
    /// checks while our own window is foreground. The rect is only trusted
    /// with its handle + timestamp: a closed/minimized window's rect is a
    /// ghost border she must never snap or land on, so it is revalidated
    /// against the live window (and expires) before every use.
    last_rect: Option<(i32, i32, i32, i32)>,
    last_rect_hwnd: Option<isize>,
    last_rect_at: Option<Instant>,
    last_work: Option<(i32, i32, i32, i32)>,
    /// Foreground candidate for follow decisions: a newly focused window
    /// must stay foreground for 600 ms before she follows it, so Alt-Tab
    /// cycling never thrashes her across windows.
    fg_candidate: Option<(isize, Instant)>,
    /// The one hidden-state reconciliation's last applied decision:
    /// `Some(true)` = we hid her, `Some(false)` = she should be visible,
    /// `None` = not yet decided (startup: the window starts hidden and is
    /// revealed by the renderer path, so a visible decision must not
    /// force-show her before that).
    hidden_applied: Option<bool>,
    /// A ground-exit-timer wander must land on an edge, not re-enter the
    /// ground it just left; consumed by the next perch decision.
    suppress_ground_once: bool,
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
    /// The window she is physically perched on (set when a perch/snap
    /// crawl settles), for the glue thread. Distinct from `last`: a
    /// window-edge snap may perch her on a window that is not the
    /// foreground one `last` tracks, and she must still ride it.
    perch_hwnd: Option<isize>,
    /// Glue-thread move counter last adopted by `sync_glue`.
    glue_seen_moves: u64,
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
            crawl: None,
            dwell_target: None,
            screen_perch: None,
            dwell_since: None,
            preview_armed: false,
            last_shadow: -1.0,
            hidden_menu: false,
            last_rect: None,
            last_rect_hwnd: None,
            last_rect_at: None,
            last_work: None,
            fg_candidate: None,
            hidden_applied: None,
            suppress_ground_once: false,
            weather_held: false,
            weather_deferred: false,
            window_moving_until: None,
            reperch_after_move: false,
            perch_hwnd: None,
            glue_seen_moves: 0,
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

    /// 3–6 minutes on a ground plane before she wanders back to an edge.
    fn ground_exit_at(&mut self) -> Instant {
        Instant::now() + Duration::from_secs(180 + self.next_rand() % 181)
    }
}

/// Is a hand on the pet right now? A poisoned drag lock must not kill the
/// perch thread, so recover the guard instead of unwrapping.
fn is_dragging(app: &AppHandle) -> bool {
    app.try_state::<DragState>()
        .map(|drag| {
            drag.0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .is_some()
        })
        .unwrap_or(false)
}

/// Clear the drag snap preview + landing shadow in the renderer. Used when
/// a one-shot request is discarded, a crawl is cancelled, or on reset, so
/// no ghost preview/shadow is left painted under her.
fn clear_preview_shadow(app: &AppHandle, state: &mut PerchState) {
    if state.preview_armed {
        emit_edge(app, "preview:none");
    }
    state.preview_armed = false;
    state.dwell_target = None;
    state.dwell_since = None;
    if state.last_shadow != -1.0 {
        state.last_shadow = -1.0;
        let _ = app.emit_to("pet", "karina-shadow", -1.0);
    }
}

pub fn spawn_perch(app: &AppHandle) {
    #[cfg(target_os = "windows")]
    spawn_glue_threads(app);
    let handle = app.clone();
    std::thread::spawn(move || {
        let mut state = PerchState::new();
        loop {
            // Crawling / ground walking / descending / drag dwell need a
            // finer clock than the half-second perch poll; a pending
            // foreground-follow candidate needs one too, so the 600 ms
            // stability window is honoured promptly instead of at the
            // next 400 ms poll.
            let dragging = is_dragging(&handle);
            let delay_ms = if state.mode == Mode::Crawl {
                30
            } else if state.mode == Mode::Ground
                || state.mode == Mode::Descend
                || drop_pending()
                || come_pending()
                || dragging
            {
                50
            } else if state
                .fg_candidate
                .map(|(hwnd, _)| Some(hwnd) != state.last.map(|key| key.0))
                .unwrap_or(false)
                || peek_pending()
            {
                100
            } else {
                400
            };
            std::thread::sleep(Duration::from_millis(delay_ms));
            // A panic in one tick (a clamp, a poisoned lock, FFI-adjacent
            // arithmetic) must never kill the thread and strand her
            // hidden or mid-pose forever: catch it, drop to a fresh
            // state, and let the next tick's hidden-state reconciliation
            // show or hide her according to the reasons that still hold.
            // `hidden_applied = Some(true)` forces that reconciliation to
            // actively show her if no hide reason remains.
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                tick(&handle, &mut state);
            }));
            if result.is_err() {
                eprintln!("perch tick panicked; resetting perch state");
                state = PerchState::new();
                state.hidden_applied = Some(true);
                emit_edge(&handle, "none");
            }
        }
    });
}

fn emit_edge(app: &AppHandle, name: &str) {
    let _ = app.emit_to("pet", "perch-edge", name);
}

/// Announce a settled perch edge. A screen side edge is announced as
/// `screen:left` / `screen:right`: the pose is the same as a window side
/// edge, but the renderer's shy hide must slide off-screen there instead
/// of behind a window (behind a screen edge there is no desktop to peek
/// from). Bottom needs no distinction — screen bottom is the taskbar top
/// and hides the same way either way.
fn emit_perch_edge(app: &AppHandle, edge: Edge, screen: bool) {
    if screen && matches!(edge, Edge::Left | Edge::Right) {
        emit_edge(app, &format!("screen:{}", edge.name()));
    } else {
        emit_edge(app, edge.name());
    }
}

/// Is this window side edge effectively the screen edge — flush with the
/// work area (a maximized window) or so close that peeking from behind
/// it would be off-screen? Then the shy hide must use the screen-edge
/// geometry even though she perched on a window.
fn edge_flush_with_screen(
    edge: Edge,
    rect: (i32, i32, i32, i32),
    work: Option<(i32, i32, i32, i32)>,
) -> bool {
    // Physical px of desktop needed outside the edge for the peek (half a
    // face) to be visible; below that she would hide off-screen.
    const PEEK_ROOM_PX: i32 = 40;
    let Some(work) = work else { return false };
    match edge {
        Edge::Left => rect.0 - work.0 < PEEK_ROOM_PX,
        Edge::Right => work.2 - rect.2 < PEEK_ROOM_PX,
        _ => false,
    }
}

/// Discard one-shot requests that sat unconsumed past their TTL (she was
/// hidden, being dragged, or no eligible window ever appeared). Discarding
/// clears any snap preview / landing shadow so nothing ghostly stays
/// painted — unless a drag is in progress, whose preview/shadow the drag
/// itself owns and will keep updating.
fn expire_requests(app: &AppHandle, state: &mut PerchState, dragging: bool) {
    let now = now_ms();
    let mut discarded = false;
    for slot in [&PEEK_REQUESTED_MS, &COME_REQUESTED_MS, &DROP_REQUESTED_MS] {
        let at = slot.load(Ordering::SeqCst);
        if at != 0 && now - at > REQUEST_TTL_MS {
            slot.store(0, Ordering::SeqCst);
            discarded = true;
        }
    }
    if discarded && !dragging {
        clear_preview_shadow(app, state);
    }
}

/// Cancel an in-flight crawl. `next_mode` is what owns her afterwards
/// (Manual when the user/hide/reset wins, Perch when a newer follow or
/// one-shot request will immediately re-decide). A cancelled peek crawl
/// consumes the peek request: the interrupter outranked it.
fn cancel_crawl(app: &AppHandle, state: &mut PerchState, next_mode: Mode) {
    if let Some(crawl) = state.crawl.take() {
        if crawl.done.is_peek() {
            clear_peek();
            state.pre_peek = None;
            state.peek_until = None;
        }
        clear_preview_shadow(app, state);
        emit_edge(app, "none");
    }
    if state.mode == Mode::Crawl {
        state.mode = next_mode;
    }
    if next_mode == Mode::Manual {
        state.next_switch = None;
    }
}

/// Apply a tray reset (see `reset_state`): clear every sticky state and
/// let normal perch logic place her from scratch.
fn apply_reset(app: &AppHandle, state: &mut PerchState) {
    cancel_crawl(app, state, Mode::Perch);
    clear_preview_shadow(app, state);
    state.last = None;
    state.edge = None;
    state.placed = None;
    state.next_switch = None;
    state.peek_until = None;
    state.pre_peek = None;
    state.hidden_fullscreen = false;
    state.hidden_menu = false;
    // Force the reconciliation below to show her if no hide reason (a
    // still-fullscreen foreground) immediately re-hides her.
    state.hidden_applied = Some(true);
    state.mode = Mode::Perch;
    state.ground = None;
    state.descend = None;
    state.screen_perch = None;
    state.last_rect = None;
    state.last_rect_hwnd = None;
    state.last_rect_at = None;
    state.fg_candidate = None;
    state.suppress_ground_once = false;
    state.weather_held = weather_hold_active();
    state.weather_deferred = false;
    state.window_moving_until = None;
    state.reperch_after_move = false;
    state.perch_hwnd = None;
    emit_edge(app, "none");
}

/// The single hidden-state reconciliation, run every tick before any
/// eligibility early-return can skip it. Two independent reasons can hide
/// her — the menu's hide-for-a-while and a fullscreen foreground on her
/// monitor — and only their union decides visibility, so one reason
/// expiring can never show her over the other (the old hide-temp expiry
/// unconditionally showed her over a fullscreen game), and a reason
/// clearing while the foreground is a shell/desktop/small/own window
/// still brings her back (the old restore sat behind those early
/// returns, so she could stay hidden forever). Returns true while she
/// should be hidden; the caller then does no perch work this tick.
fn reconcile_hidden(
    app: &AppHandle,
    state: &mut PerchState,
    menu_hidden: bool,
    fullscreen_hidden: bool,
) -> bool {
    let was_fullscreen = state.hidden_fullscreen;
    let was_menu = state.hidden_menu;
    state.hidden_menu = menu_hidden;
    state.hidden_fullscreen = fullscreen_hidden;
    if (was_fullscreen && !fullscreen_hidden) || (was_menu && !menu_hidden) {
        // Coming back re-perches from scratch on whatever is foreground
        // now; no weather follow is owed for the hidden interval. A crawl
        // interrupted by hiding was already cancelled when she hid.
        state.last = None;
        state.weather_deferred = false;
        if state.mode == Mode::Crawl {
            cancel_crawl(app, state, Mode::Perch);
        }
    }
    let desired_hidden = menu_hidden || fullscreen_hidden;
    if let Some(pet) = app.get_webview_window("pet") {
        match state.hidden_applied {
            // Startup: she starts hidden and the renderer path reveals
            // her; only a hide decision is applied from here.
            None => {
                if desired_hidden {
                    let _ = pet.hide();
                    emit_edge(app, "hidden");
                }
                state.hidden_applied = Some(desired_hidden);
            }
            Some(applied) if applied != desired_hidden => {
                if desired_hidden {
                    let _ = pet.hide();
                } else {
                    let _ = pet.show();
                }
                state.hidden_applied = Some(desired_hidden);
                // Tell the renderer so its announce gate defers messages
                // and timers instead of firing them unseen.
                emit_edge(app, if desired_hidden { "hidden" } else { "visible" });
            }
            Some(true) => {
                // Should be hidden: re-hide if anything else (watchdog,
                // single-instance relaunch) showed her meanwhile.
                if pet.is_visible().unwrap_or(false) {
                    let _ = pet.hide();
                }
            }
            Some(false) => {}
        }
    }
    desired_hidden
}

fn tick(app: &AppHandle, state: &mut PerchState) {
    let enabled = app
        .try_state::<ConfigState>()
        .and_then(|state| state.get("perchOnWindow").as_bool())
        == Some(true);
    let dragging = is_dragging(app);
    expire_requests(app, state, dragging);
    if RESET_REQUESTED.swap(false, Ordering::SeqCst) {
        apply_reset(app, state);
    }
    // Fullscreen is judged on the raw foreground before any perch
    // eligibility rule (shell class, tiny dialog, our own window, ...)
    // can early-return past the restore logic. A hand on her outranks
    // fullscreen hiding: she stays visible in the user's grip and the
    // reconciliation hides her after the drop if it still applies.
    #[cfg(target_os = "windows")]
    let fullscreen_hidden = !dragging && foreground_fullscreen(app);
    #[cfg(not(target_os = "windows"))]
    let fullscreen_hidden = false;
    let hide_until = HIDE_UNTIL_SECS.load(Ordering::SeqCst);
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    // Adopt any frame-by-frame glue moves before deciding anything, so
    // `placed` / rects / move debounce reflect where she actually is.
    #[cfg(target_os = "windows")]
    sync_glue(app, state, dragging);
    if reconcile_hidden(app, state, hide_until > now_secs, fullscreen_hidden) {
        // Hiding interrupts a crawl; ground/descend simply pause and are
        // revalidated when she comes back.
        cancel_crawl(app, state, Mode::Perch);
        #[cfg(target_os = "windows")]
        publish_glue(app, state);
        return;
    }
    if !enabled && !peek_pending() && state.peek_until.is_none()
        && state.edge.is_some() && state.screen_perch.is_none()
        && state.mode == Mode::Perch
    {
        // Forget the perch, so switching it back on places the pet at once.
        // (The thread keeps running: fullscreen hiding works regardless.
        // Ground/crawl exits on config-off are handled where they live.)
        emit_edge(app, "none");
        state.last = None;
        state.edge = None;
        state.placed = None;
        state.next_switch = None;
        state.mode = Mode::Manual;
    }
    // A hand on the pet outranks the perch: never move the window mid-drag.
    // While dragging we only watch for an edge dwell (snap preview) and
    // report how far the landing ground is below her (shadow preview).
    if dragging {
        // A hand on her cancels the weather (the renderer does too) and
        // with it any follow the weather had deferred: where Yunny puts
        // her is where she stays. It also cancels any crawl, ground or
        // descent — the user's placement wins over all of them.
        clear_weather_hold();
        state.weather_held = false;
        state.weather_deferred = false;
        state.screen_perch = None;
        cancel_crawl(app, state, Mode::Manual);
        state.mode = Mode::Manual;
        state.next_switch = None;
        state.ground = None;
        state.descend = None;
        state.perch_hwnd = None;
        // A hand on her detaches the glue at once: it must never fight
        // the drag, even if the window she was on also moves.
        #[cfg(target_os = "windows")]
        publish_glue(app, state);
        #[cfg(target_os = "windows")]
        drag_watch(app, state);
        return;
    }
    #[cfg(target_os = "windows")]
    {
        // Her perch window closed/minimized under her: umbrella down to
        // the taskbar at once (see perch_window_gone_descend). A pending
        // drop / come-here still outranks it — those place her anyway.
        // Dragging, fullscreen and menu-hide already returned above, so
        // this never moves her out of a hand or out of hiding; the
        // descent itself outranks the weather hold.
        if !drop_pending() && !come_pending() && perch_window_gone_descend(app, state) {
            publish_glue(app, state);
            return;
        }
        // A newer one-shot request supersedes an in-flight crawl (a peek
        // crawl carrying its own still-pending peek request is exempt).
        if state.crawl.is_some()
            && (come_pending()
                || drop_pending()
                || (peek_pending()
                    && !state.crawl.as_ref().map(|c| c.done.is_peek()).unwrap_or(false)))
        {
            cancel_crawl(app, state, Mode::Perch);
        }
        // Config switched off mid-crawl: a follow/ground-entry crawl is
        // abandoned where she is; user-initiated snap/come crawls and a
        // peek crawl still finish.
        if let Some(crawl) = &state.crawl {
            let abandon = match crawl.done {
                CrawlDone::Perch { peek, .. } => !enabled && !peek,
                CrawlDone::SitTop { .. } => !enabled,
                CrawlDone::Ground { .. } => {
                    !enabled || !cfg_bool(app, "groundStroll", true)
                }
                CrawlDone::Snap { .. } | CrawlDone::Come { .. } => false,
            };
            if abandon {
                cancel_crawl(app, state, Mode::Manual);
                state.edge = None;
                emit_edge(app, "none");
            }
        }
        if peek_pending() && (state.mode == Mode::Ground || state.mode == Mode::Descend) {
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
        if !active_tick(app, state, enabled) {
            perch_windows(app, state, enabled);
        }
        // Publish the attachment she settled into this tick (perch edge /
        // window ground / nothing) for the glue thread.
        publish_glue(app, state);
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
    #[derive(Clone, Copy, Default)]
    pub struct Msg {
        pub hwnd: Hwnd,
        pub message: u32,
        pub w_param: usize,
        pub l_param: isize,
        pub time: u32,
        pub pt: Point,
        pub private: u32,
    }

    pub type WinEventProc = unsafe extern "system" fn(
        hook: Hwnd,
        event: u32,
        hwnd: Hwnd,
        id_object: i32,
        id_child: i32,
        event_thread: u32,
        event_time_ms: u32,
    );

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
        pub fn IsZoomed(hwnd: Hwnd) -> i32;
        pub fn GetWindowLongPtrW(hwnd: Hwnd, index: i32) -> isize;
        pub fn SetWindowPos(
            hwnd: Hwnd,
            insert_after: Hwnd,
            x: i32,
            y: i32,
            cx: i32,
            cy: i32,
            flags: u32,
        ) -> i32;
        pub fn SetWinEventHook(
            event_min: u32,
            event_max: u32,
            module: Hwnd,
            proc: Option<WinEventProc>,
            process_id: u32,
            thread_id: u32,
            flags: u32,
        ) -> Hwnd;
        pub fn UnhookWinEvent(hook: Hwnd) -> i32;
        pub fn GetMessageW(msg: *mut Msg, hwnd: Hwnd, min: u32, max: u32) -> i32;
        pub fn TranslateMessage(msg: *const Msg) -> i32;
        pub fn DispatchMessageW(msg: *const Msg) -> isize;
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


// ============================================================================
// Glue thread — frame-by-frame window riding.
//
// The perch tick polls at 400 ms (50 ms on a ground), so riding a dragged
// window from the tick alone meant she caught up in visible jumps after
// the window moved. Yunny wants her stuck to the window, moving in the
// same instant. While she is perched on a window edge or standing on a
// window-top ground, the perch thread publishes that attachment here and
// a dedicated thread applies the window's rect delta the moment it
// changes: a WinEventHook on EVENT_OBJECT_LOCATIONCHANGE for instant
// notification, plus an 8 ms poll as a safety net for windows whose
// location events are unreliable. Screen-edge perch and the taskbar seat
// publish no attachment and are unaffected; dragging her detaches at
// once. The perch tick adopts the glue's placed/rect each tick
// (`sync_glue`) and re-publishes the attachment (`publish_glue`), so the
// state machine and the glue never disagree about where she is.
// ============================================================================

#[cfg(target_os = "windows")]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum GlueKind {
    /// Draped over a window edge (None = sit-on-top, no perch art).
    Perch(Option<Edge>),
    /// Standing/walking on a window's top edge.
    Ground,
}

#[cfg(target_os = "windows")]
struct GlueState {
    pet_hwnd: isize,
    /// Attached window handle; 0 = detached.
    hwnd: isize,
    kind: Option<GlueKind>,
    /// Last rect of the attached window the glue has accounted for.
    rect: Option<(i32, i32, i32, i32)>,
    placed: Option<(i32, i32)>,
    /// Physical px per logical px of the pet window.
    s: f64,
    pet_scale: f64,
    /// Bumped on every glue-accounted rect change; the perch tick adopts
    /// placed/rect whenever this moves past `PerchState::glue_seen_moves`.
    moves: u64,
    /// A perch move left her edge unusable; adopted as
    /// `reperch_after_move` by the tick.
    reperch: bool,
    /// Ground window stopped being eligible ground: baseline tracked,
    /// pet not ridden (the ground tick clamps/descends her instead).
    suspended: bool,
    moving_until: Option<Instant>,
}

#[cfg(target_os = "windows")]
impl GlueState {
    const fn new() -> Self {
        Self {
            pet_hwnd: 0,
            hwnd: 0,
            kind: None,
            rect: None,
            placed: None,
            s: 1.0,
            pet_scale: 1.0,
            moves: 0,
            reperch: false,
            suspended: false,
            moving_until: None,
        }
    }
}

#[cfg(target_os = "windows")]
static GLUE: std::sync::Mutex<GlueState> = std::sync::Mutex::new(GlueState::new());
/// Lock-free mirror of the attached handle for the WinEvent callback,
/// which fires for every window in the system and must filter cheaply.
#[cfg(target_os = "windows")]
static GLUE_HWND: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
#[cfg(target_os = "windows")]
static GLUE_APP: std::sync::OnceLock<AppHandle> = std::sync::OnceLock::new();

#[cfg(target_os = "windows")]
fn glue_lock() -> std::sync::MutexGuard<'static, GlueState> {
    GLUE.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Publish (or clear) the glue attachment from the perch state. Called
/// at the end of every tick and the moment a crawl/descent settles, so
/// attachment never lags a tick behind where she actually is.
#[cfg(target_os = "windows")]
fn publish_glue(app: &AppHandle, state: &PerchState) {
    let pet = app.get_webview_window("pet");
    let (pet_hwnd, s) = match &pet {
        Some(pet) => (
            pet.hwnd().map(|hwnd| hwnd.0 as isize).unwrap_or(0),
            pet.outer_size()
                .map(|size| size.width as f64 / 300.0)
                .unwrap_or(1.0),
        ),
        None => (0, 1.0),
    };
    let attach: Option<(isize, GlueKind, Option<(i32, i32, i32, i32)>)> =
        if state.hidden_applied == Some(true) || is_dragging(app) {
            None
        } else {
            match state.mode {
                Mode::Perch
                    if state.screen_perch.is_none()
                        && state.edge != Some(Edge::Taskbar) =>
                {
                    state
                        .perch_hwnd
                        .or_else(|| state.last.map(|key| key.0))
                        .map(|hwnd| {
                            // Baseline rect: the perch key's rect when it
                            // is this window (a window that moved during
                            // the crawl then delta-corrects her on the
                            // first glue apply), else the live rect.
                            let rect = if state.last.map(|key| key.0) == Some(hwnd) {
                                state.last.map(|key| (key.1, key.2, key.3, key.4))
                            } else {
                                window_rect_of(hwnd)
                            };
                            (hwnd, GlueKind::Perch(state.edge), rect)
                        })
                }
                Mode::Ground => state.ground.as_ref().and_then(|ground| match ground.kind {
                    GroundKind::Window(hwnd) => Some((
                        hwnd,
                        GlueKind::Ground,
                        ground.rect.or_else(|| window_rect_of(hwnd)),
                    )),
                    GroundKind::Taskbar => None,
                }),
                _ => None,
            }
        };
    let mut glue = glue_lock();
    glue.pet_hwnd = pet_hwnd;
    glue.s = s;
    glue.pet_scale = pet_scale_of(app);
    match attach {
        Some((hwnd, kind, rect)) if pet_hwnd != 0 && state.placed.is_some() => {
            if glue.hwnd != hwnd || glue.kind != Some(kind) {
                glue.hwnd = hwnd;
                glue.kind = Some(kind);
                glue.rect = rect;
                glue.placed = state.placed;
                glue.reperch = false;
                glue.suspended = false;
            } else if glue.moves == state.glue_seen_moves {
                // No glue move since the tick adopted: the state is the
                // fresher side (ground walking, tick-side riding).
                glue.placed = state.placed;
                if !glue.suspended && rect.is_some() {
                    glue.rect = rect;
                }
            }
            // Glue moved since the tick adopted: its placed/rect are
            // newer than the state's; leave them for `sync_glue`.
        }
        _ => {
            glue.hwnd = 0;
            glue.kind = None;
            glue.rect = None;
            glue.placed = None;
            glue.reperch = false;
            glue.suspended = false;
        }
    }
    GLUE_HWND.store(glue.hwnd, Ordering::SeqCst);
}

/// Adopt glue moves into the perch state at the start of a tick:
/// `placed`, the attached window's rect (perch key / ground rect), the
/// move debounce and any re-perch flag. Also a correction backstop: if
/// something (a ground walk step computed from a stale position) left
/// her off the glued spot, put her back — never while a hand or a drop
/// request owns her placement.
#[cfg(target_os = "windows")]
fn sync_glue(app: &AppHandle, state: &mut PerchState, dragging: bool) {
    let (moves, hwnd, kind, rect, placed, reperch, suspended, moving_until) = {
        let glue = glue_lock();
        if glue.moves == state.glue_seen_moves {
            return;
        }
        (
            glue.moves,
            glue.hwnd,
            glue.kind,
            glue.rect,
            glue.placed,
            glue.reperch,
            glue.suspended,
            glue.moving_until,
        )
    };
    state.glue_seen_moves = moves;
    if dragging || drop_pending() {
        return;
    }
    let still_attached = match (state.mode, kind) {
        (Mode::Perch, Some(GlueKind::Perch(_))) => {
            state.placed.is_some()
                && (state.perch_hwnd == Some(hwnd)
                    || state.last.map(|key| key.0) == Some(hwnd))
        }
        (Mode::Ground, Some(GlueKind::Ground)) => state
            .ground
            .as_ref()
            .map(|ground| ground.kind == GroundKind::Window(hwnd))
            .unwrap_or(false),
        _ => false,
    };
    if !still_attached {
        return;
    }
    if let Some(placed) = placed {
        state.placed = Some(placed);
        if !come_pending() {
            if let Some(pet) = app.get_webview_window("pet") {
                if let Ok(pos) = pet.outer_position() {
                    if (pos.x, pos.y) != placed {
                        let _ = pet.set_position(PhysicalPosition::new(placed.0, placed.1));
                    }
                }
            }
        }
    }
    if let (Some(rect), Some(kind)) = (rect, kind) {
        match kind {
            GlueKind::Perch(_) => {
                if state.last.map(|key| key.0) == Some(hwnd) {
                    state.last = Some((hwnd, rect.0, rect.1, rect.2, rect.3));
                }
            }
            GlueKind::Ground if !suspended => {
                if let Some(ground) = state.ground.as_mut() {
                    ground.rect = Some(rect);
                    ground.y = rect.1;
                    let (min_x, max_x) = window_ground_range(rect, pet_s(app));
                    ground.min_x = min_x;
                    ground.max_x = max_x;
                }
            }
            // Suspended ground: the ground tick owns the rect/grace
            // bookkeeping while the window is not eligible ground.
            GlueKind::Ground => {}
        }
    }
    if reperch {
        state.reperch_after_move = true;
        glue_lock().reperch = false;
    }
    if let Some(until) = moving_until {
        if state
            .window_moving_until
            .map(|current| current < until)
            .unwrap_or(true)
        {
            state.window_moving_until = Some(until);
        }
    }
}

/// Apply the attached window's rect change, if any, right now: translate
/// her by the same delta, pinned to her edge line / ground line with her
/// along-edge spot preserved (resize-proof, same formulas as the tick's
/// ride). Called from the WinEvent callback and the 8 ms poll; the lock
/// plus rect comparison make double delivery a no-op.
#[cfg(target_os = "windows")]
fn glue_apply() {
    // A hand on her outranks the glue (publishing detaches on the next
    // tick; this covers the gap before that tick runs).
    if let Some(app) = GLUE_APP.get() {
        if is_dragging(app) {
            return;
        }
    }
    let mut glue = glue_lock();
    let (hwnd, kind, placed, old) = match (glue.hwnd, glue.kind, glue.placed, glue.rect) {
        (hwnd, Some(kind), Some(placed), Some(old)) if hwnd != 0 => {
            (hwnd, kind, placed, old)
        }
        _ => return,
    };
    let Some(rect) = window_rect_of(hwnd) else {
        // Closed/minimized: leave her; perch/ground logic revalidates.
        return;
    };
    if rect == old {
        return;
    }
    let s = glue.s;
    let work = monitor_rects_of(hwnd).map(|(_, work)| work);
    glue.moving_until = Some(Instant::now() + Duration::from_millis(450));
    let new_placed = match kind {
        GlueKind::Ground => {
            let eligible = work
                .map(|work| ground_window_eligible(rect, work, s))
                .unwrap_or(false);
            if !eligible {
                // Maximized / dragged off-screen: track the baseline,
                // do not ride her into invisibility. The ground tick
                // clamps her visible and descends her if it settles so.
                glue.rect = Some(rect);
                glue.suspended = true;
                glue.moves += 1;
                return;
            }
            glue.suspended = false;
            let dx = rect.0 - old.0;
            let (min_x, max_x) = window_ground_range(rect, s);
            let anchor_x = safe_clamp_i32(
                placed.0 + (150.0 * s).round() as i32 + dx,
                min_x,
                max_x,
            );
            (
                anchor_x - (150.0 * s).round() as i32,
                rect.1 - (293.0 * s).round() as i32,
            )
        }
        GlueKind::Perch(edge) => {
            let (dx, dy) = (rect.0 - old.0, rect.1 - old.1);
            let (mut x, mut y) = match edge {
                Some(edge @ (Edge::Top | Edge::Bottom)) => {
                    let (_, ey) = edge_position(edge, rect, work.unwrap_or(rect), s);
                    let anchor_x = safe_clamp_i32(
                        placed.0 + (150.0 * s).round() as i32 + dx,
                        rect.0 + (80.0 * s).round() as i32,
                        rect.2 - (80.0 * s).round() as i32,
                    );
                    (anchor_x - (150.0 * s).round() as i32, ey)
                }
                Some(edge @ (Edge::Left | Edge::Right)) => {
                    let (ex, _) = edge_position(edge, rect, work.unwrap_or(rect), s);
                    let anchor_y = safe_clamp_i32(
                        placed.1 + (210.0 * s).round() as i32 + dy,
                        rect.1 + (130.0 * s).round() as i32,
                        rect.3 - (90.0 * s).round() as i32,
                    );
                    (ex, anchor_y - (210.0 * s).round() as i32)
                }
                _ => (placed.0 + dx, placed.1 + dy),
            };
            if let Some(work) = work {
                let headroom =
                    (148.0 * glue.pet_scale * 1.1 * 0.56 * s).round() as i32;
                let edge_unusable = match edge {
                    Some(Edge::Top) => rect.1 - work.1 < headroom,
                    Some(Edge::Left) => rect.0 < work.0,
                    Some(Edge::Right) => rect.2 > work.2,
                    Some(Edge::Bottom) => rect.3 > work.3,
                    _ => false,
                };
                if edge_unusable {
                    glue.reperch = true;
                }
                // Anchor may sit exactly on a work-area edge (maximized
                // window's side/bottom), as in the tick's ride.
                x = safe_clamp_i32(
                    x,
                    work.0 - (150.0 * s).round() as i32,
                    work.2 - (150.0 * s).round() as i32,
                );
                y = safe_clamp_i32(
                    y,
                    work.1 - (210.0 * s).round() as i32,
                    work.3 - (210.0 * s).round() as i32,
                );
            }
            (x, y)
        }
    };
    glue.rect = Some(rect);
    glue.placed = Some(new_placed);
    glue.moves += 1;
    if new_placed != placed && glue.pet_hwnd != 0 {
        // Direct SetWindowPos, no Tauri round-trip: same-frame carry.
        // SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER.
        const FLAGS: u32 = 0x0001 | 0x0004 | 0x0010 | 0x0200;
        // SAFETY: plain values; the pet handle is published by the perch
        // thread and the call is a no-op failure if it ever went stale.
        unsafe {
            win32::SetWindowPos(
                glue.pet_hwnd as win32::Hwnd,
                std::ptr::null_mut(),
                new_placed.0,
                new_placed.1,
                0,
                0,
                FLAGS,
            );
        }
    }
}

/// WinEvent callback (out-of-context: runs on the hook thread's message
/// loop). Fires for every window system-wide, so filter on the atomic
/// attached handle before doing any work.
#[cfg(target_os = "windows")]
unsafe extern "system" fn glue_win_event(
    _hook: win32::Hwnd,
    event: u32,
    hwnd: win32::Hwnd,
    id_object: i32,
    id_child: i32,
    _event_thread: u32,
    _event_time_ms: u32,
) {
    const EVENT_OBJECT_LOCATIONCHANGE: u32 = 0x800B;
    // OBJID_WINDOW = 0, CHILDID_SELF = 0: the top-level window itself,
    // not a child control or caret inside it.
    if event == EVENT_OBJECT_LOCATIONCHANGE
        && id_object == 0
        && id_child == 0
        && !hwnd.is_null()
        && hwnd as isize == GLUE_HWND.load(Ordering::SeqCst)
    {
        glue_apply();
    }
}

#[cfg(target_os = "windows")]
fn spawn_glue_threads(app: &AppHandle) {
    let _ = GLUE_APP.set(app.clone());
    // Poll fallback: 8 ms while attached (covers location events some
    // apps never fire), idle-cheap while detached.
    std::thread::spawn(|| loop {
        if GLUE_HWND.load(Ordering::SeqCst) != 0 {
            glue_apply();
            std::thread::sleep(Duration::from_millis(8));
        } else {
            std::thread::sleep(Duration::from_millis(100));
        }
    });
    // WinEvent hook: instant notification, delivered through this
    // thread's message loop. If the hook cannot be set, the poll above
    // still carries her at 8 ms granularity.
    std::thread::spawn(|| {
        const EVENT_OBJECT_LOCATIONCHANGE: u32 = 0x800B;
        const WINEVENT_OUTOFCONTEXT: u32 = 0x0000;
        const WINEVENT_SKIPOWNPROCESS: u32 = 0x0002;
        // SAFETY: the callback is a plain fn pointer with no captured
        // state; out-of-context delivery needs only this message loop.
        let hook = unsafe {
            win32::SetWinEventHook(
                EVENT_OBJECT_LOCATIONCHANGE,
                EVENT_OBJECT_LOCATIONCHANGE,
                std::ptr::null_mut(),
                Some(glue_win_event),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            )
        };
        if hook.is_null() {
            return;
        }
        let mut msg = win32::Msg::default();
        loop {
            // SAFETY: `msg` outlives each call.
            let result =
                unsafe { win32::GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) };
            if result <= 0 {
                break;
            }
            unsafe {
                win32::TranslateMessage(&msg);
                win32::DispatchMessageW(&msg);
            }
        }
        unsafe { win32::UnhookWinEvent(hook) };
    });
}

#[cfg(target_os = "windows")]
fn perch_windows(app: &AppHandle, state: &mut PerchState, enabled: bool) {
    // Eligibility (own/shell/minimized/tiny windows) and fullscreen were
    // already judged by `fg_info` / the tick's reconciliation; an
    // ineligible foreground simply means she stays where she is, and the
    // remembered rect is revalidated so a closed window's ghost border
    // expires instead of lingering for a later snap.
    let Some(fg) = fg_info(app) else {
        state.fg_candidate = None;
        let _ = validated_last_rect(state);
        return;
    };
    if fg.fullscreen {
        return;
    }
    set_last_rect(state, fg.hwnd, fg.rect, fg.work);
    let fg_stable = note_fg_candidate(state, fg.hwnd);
    let (rect, work) = (fg.rect, fg.work);
    let key: PerchKey = (fg.hwnd, rect.0, rect.1, rect.2, rect.3);
    let peek = peek_pending();
    let timer_due = state
        .next_switch
        .map(|at| Instant::now() >= at)
        .unwrap_or(false);

    // The same window moved/resized under her: ride it glued to the same
    // relative spot on her edge. The perch key contains the rect, so
    // without this every step of Yunny dragging a window read as a window
    // change and she kept picking a new random edge and crawling after
    // it — the 乱跑. No edge switch, no crawl, no ground stroll while the
    // window moves; timers are pushed out past the move. This runs before
    // the weather hold: riding her own window is staying put, weather or
    // not. A peek request still outranks it. The taskbar seat is excluded
    // from window-follow entirely: a window moving (or changing) under a
    // seated pet never drags her along; she sits until her seat timer.
    let same_window_moved = state.last.map(|last| last.0) == Some(fg.hwnd)
        && state.last != Some(key);
    if same_window_moved && state.edge == Some(Edge::Taskbar) && state.mode == Mode::Perch
        && !peek && !timer_due
    {
        state.last = Some(key);
        return;
    }
    if same_window_moved && state.screen_perch.is_none() && !peek {
        state.window_moving_until = Some(Instant::now() + Duration::from_millis(450));
        if state.mode == Mode::Perch {
            if let (Some(placed), Some(old)) = (state.placed, state.last) {
                if let Some(pet) = app.get_webview_window("pet") {
                    if let Ok(size) = pet.outer_size() {
                        let s = size.width as f64 / 300.0;
                        let (dx, dy) = (rect.0 - old.1, rect.1 - old.2);
                        let (mut x, mut y) = match state.edge {
                            // Keep her place along the edge, pin to the
                            // edge line itself (resize-proof).
                            Some(edge @ (Edge::Top | Edge::Bottom)) => {
                                let (_, ey) = edge_position(edge, rect, work, s);
                                let anchor_x = safe_clamp_i32(
                                    placed.0 + (150.0 * s).round() as i32 + dx,
                                    rect.0 + (80.0 * s).round() as i32,
                                    rect.2 - (80.0 * s).round() as i32,
                                );
                                (anchor_x - (150.0 * s).round() as i32, ey)
                            }
                            Some(edge @ (Edge::Left | Edge::Right)) => {
                                let (ex, _) = edge_position(edge, rect, work, s);
                                let anchor_y = safe_clamp_i32(
                                    placed.1 + (210.0 * s).round() as i32 + dy,
                                    rect.1 + (130.0 * s).round() as i32,
                                    rect.3 - (90.0 * s).round() as i32,
                                );
                                (ex, anchor_y - (210.0 * s).round() as i32)
                            }
                            // No perch art: plain ride. (Taskbar seat was
                            // excluded above.)
                            _ => (placed.0 + dx, placed.1 + dy),
                        };
                        // Moved partly off-screen or maximized: stay
                        // visible now, re-perch properly once it settles.
                        let headroom = (148.0 * pet_scale_of(app) * 1.1 * 0.56 * s).round() as i32;
                        let edge_unusable = match state.edge {
                            Some(Edge::Top) => rect.1 - work.1 < headroom,
                            Some(Edge::Left) => rect.0 < work.0,
                            Some(Edge::Right) => rect.2 > work.2,
                            Some(Edge::Bottom) => rect.3 > work.3,
                            _ => false,
                        };
                        if edge_unusable {
                            state.reperch_after_move = true;
                        }
                        // The anchor may sit exactly on a work-area edge:
                        // a maximized window's side/bottom edge *is* the
                        // work-area edge, and clamping her 40 px inside
                        // it left her floating off the border she perches.
                        x = safe_clamp_i32(
                            x,
                            work.0 - (150.0 * s).round() as i32,
                            work.2 - (150.0 * s).round() as i32,
                        );
                        y = safe_clamp_i32(
                            y,
                            work.1 - (210.0 * s).round() as i32,
                            work.3 - (210.0 * s).round() as i32,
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
        state.last = Some(key);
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
        && !peek
    {
        return;
    }
    // Weather playing: she stays where she is until it finishes — no
    // follow crawl to a newly focused window, no timed edge change.
    // Remember that a follow is owed so it happens the moment the moment
    // ends. Fullscreen hiding above still applies, and a peek request
    // outranks the weather (the renderer cancels it before asking). A
    // taskbar seat owes no follow for a mere window change.
    if weather_hold_active() && !peek {
        let seated = state.edge == Some(Edge::Taskbar) && state.mode == Mode::Perch;
        if state.screen_perch.is_none()
            && ((state.last != Some(key) && !seated) || timer_due)
        {
            state.weather_deferred = true;
        }
        return;
    }
    // A screen-edge perch the user dragged her into is sticky: no window
    // perch / ground wander steals her back. A peek request overrides it.
    // (Fullscreen hiding above still applies.)
    if state.screen_perch.is_some() {
        if peek {
            state.screen_perch = None;
        } else {
            state.fg_candidate = None;
            return;
        }
    }
    // Taskbar seat: excluded from window-follow. A foreground change does
    // not steal her off the seat; only the seat timer (or a peek) moves
    // her. `last` tracks the foreground so no follow is owed afterwards.
    if state.edge == Some(Edge::Taskbar) && state.mode == Mode::Perch && !peek && !timer_due {
        state.last = Some(key);
        state.fg_candidate = None;
        return;
    }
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
                state.next_switch = None;
                state.mode = Mode::Manual;
                emit_edge(app, "none");
                return;
            }
            state.pre_peek = None;
        }
    }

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
        state.fg_candidate = None;
        return;
    }
    if enabled && !peek && !window_changed && !timer_due {
        return;
    }
    // A newly focused app must hold the foreground for 600 ms before she
    // follows it: Alt-Tab cycling through windows never thrashes her.
    // (First placement, a peek, a same-window timer wander, and a follow
    // already paid for by weather/ground-exit — all with `last` cleared
    // or unchanged — are not delayed.)
    if !peek
        && window_changed
        && state.last.map(|last| last.0) != Some(fg.hwnd)
        && state.last.is_some()
        && !fg_stable
    {
        return;
    }

    if !pack_has_perch_poses(app) {
        // No perch art: the original sit-on-the-top-edge, and a peek request
        // is simply dropped (the bubble still announces the message).
        if peek {
            clear_peek();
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
        let mut x = rect.2 - (win_w * 0.80).round() as i32;
        let mut y = rect.1 - (win_h * 293.0 / 300.0).round() as i32 + (win_h / 50.0).round() as i32;
        // Keep the visible pet on the work area: a maximized window's top
        // edge is the screen's top, where a literal perch would hide her.
        x = safe_clamp_i32(
            x,
            work.0 - (win_w * 0.25).round() as i32,
            work.2 - (win_w * 0.75).round() as i32,
        );
        y = y.max(work.1 - (win_h * 0.43).round() as i32);
        start_crawl(app, state, &pet, (x, y), CrawlDone::SitTop { key });
        return;
    }

    // Which edges can she drape over? The top edge needs headroom above it
    // for the half of her that hangs over the outside — a maximized window
    // (top edge at the work area's top) rules it out. The other three hang
    // over the window's own interior, so they always fit, and on a
    // maximized window their anchor sits exactly on the work-area edge.
    let pet_scale = safe_clamp_f64(pet_scale_of(app), 0.65, 1.6);
    // Drawn frame height (logical) is 148 * petScale * sprite scale (~1.1);
    // the top pose's head sits about 0.56 of a frame above its anchor.
    let headroom = (148.0 * pet_scale * 1.1 * 0.56 * s).round() as i32;
    let mut eligible = vec![Edge::Bottom, Edge::Left, Edge::Right];
    if rect.1 - work.1 >= headroom {
        eligible.push(Edge::Top);
    }

    // Sometimes the ground plane wins over an edge: stand on the window top
    // (or the taskbar) and stroll there. Never for a peek, and never as
    // the wander that just exited a ground on its timer.
    let suppress_ground = state.suppress_ground_once;
    if window_changed || timer_due {
        state.suppress_ground_once = false;
    }
    if !peek
        && !suppress_ground
        && cfg_bool(app, "groundStroll", true)
        && state.next_rand() % 5 < 2
    {
        let kind = if window_is_ground(rect, work, s) && state.next_rand() % 4 != 0 {
            GroundKind::Window(fg.hwnd)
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
        if still_there && enter_ground(app, state, key, kind, rect, work, s) {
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
        // foreground window changes — and that manual placement clears
        // the wander timer so it cannot fire late.
        let still_there = match (state.placed, pet.outer_position()) {
            (Some(placed), Ok(pos)) => {
                (pos.x - placed.0).abs() <= 4 && (pos.y - placed.1).abs() <= 4
            }
            _ => false,
        };
        if !still_there {
            state.next_switch = None;
            state.mode = Mode::Manual;
            state.edge = None;
            emit_edge(app, "none");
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

    let (x, y) = edge_position(edge, rect, work, s);
    if peek && !enabled {
        if let Ok(pos) = pet.outer_position() {
            state.pre_peek = Some((pos.x, pos.y));
        }
    }
    start_crawl(
        app,
        state,
        &pet,
        (x, y),
        CrawlDone::Perch {
            key,
            edge,
            peek,
            enabled,
        },
    );
}

/// Physical px per logical px of the 300x300 pet window (1.0 if unknown).
#[cfg(target_os = "windows")]
fn pet_s(app: &AppHandle) -> f64 {
    app.get_webview_window("pet")
        .and_then(|pet| pet.outer_size().ok())
        .map(|size| size.width as f64 / 300.0)
        .unwrap_or(1.0)
}

/// Begin a crawl to (x, y) as state-machine steps instead of a blocking
/// loop, so drag / fullscreen / hide / a newer request can interrupt it
/// (see `cancel_crawl` and the tick). The renderer hears "moving:<dir>"
/// for the duration. A trip under 24 px settles immediately. Returns
/// false only when the pet window cannot be moved at all.
#[cfg(target_os = "windows")]
fn start_crawl(
    app: &AppHandle,
    state: &mut PerchState,
    pet: &tauri::WebviewWindow,
    to: (i32, i32),
    done: CrawlDone,
) -> bool {
    let Ok(start) = pet.outer_position() else {
        if pet.set_position(PhysicalPosition::new(to.0, to.1)).is_ok() {
            finish_crawl(app, state, to, done);
            return true;
        }
        return false;
    };
    let (dx, dy) = (to.0 as i64 - start.x as i64, to.1 as i64 - start.y as i64);
    let distance = ((dx * dx + dy * dy) as f64).sqrt();
    if distance < 24.0 {
        if pet.set_position(PhysicalPosition::new(to.0, to.1)).is_ok() {
            finish_crawl(app, state, to, done);
            return true;
        }
        return false;
    }
    emit_edge(app, if dx < 0 { "moving:left" } else { "moving:right" });
    // ~900 physical px/s, clamped so a cross-screen crawl stays snappy and
    // a short hop still reads as a crawl.
    let duration = Duration::from_millis(
        safe_clamp_f64((distance / 900.0) * 1000.0, 400.0, 1600.0) as u64,
    );
    state.crawl = Some(Crawl {
        from: (start.x, start.y),
        to,
        started: Instant::now(),
        duration,
        done,
    });
    state.mode = Mode::Crawl;
    // Crawling is her own motion: detach the glue from the old window
    // until she settles (finish_crawl re-attaches).
    publish_glue(app, state);
    true
}

/// Advance an in-flight crawl one tick. A window-follow crawl whose target
/// window lost the foreground is cancelled and the (600 ms-stable) follow
/// logic re-decides; user-initiated snap/come crawls are never cancelled
/// by a foreground change. Drag/fullscreen/hide/config interrupts are
/// handled in the tick before this runs.
#[cfg(target_os = "windows")]
fn crawl_step(app: &AppHandle, state: &mut PerchState) {
    let Some(crawl) = &state.crawl else {
        state.mode = Mode::Manual;
        state.next_switch = None;
        return;
    };
    let (from, to, started, duration, done) =
        (crawl.from, crawl.to, crawl.started, crawl.duration, crawl.done);
    if let Some(key) = done.follow_key() {
        if window_rect_of(key.0).is_none() {
            // Target window closed/minimized mid-crawl: never arrive on
            // its ghost border; follow logic re-decides from scratch.
            state.last = None;
            cancel_crawl(app, state, Mode::Perch);
            return;
        }
        if let Some(fg) = fg_info(app) {
            if !fg.fullscreen {
                set_last_rect(state, fg.hwnd, fg.rect, fg.work);
                note_fg_candidate(state, fg.hwnd);
                if fg.hwnd != key.0 {
                    cancel_crawl(app, state, Mode::Perch);
                    return;
                }
            }
        }
    }
    let Some(pet) = app.get_webview_window("pet") else {
        cancel_crawl(app, state, Mode::Manual);
        return;
    };
    let fraction = safe_clamp_f64(
        started.elapsed().as_secs_f64() / duration.as_secs_f64(),
        0.0,
        1.0,
    );
    let eased = 1.0 - (1.0 - fraction).powi(2);
    let px = from.0 + ((to.0 - from.0) as f64 * eased).round() as i32;
    let py = from.1 + ((to.1 - from.1) as f64 * eased).round() as i32;
    if pet.set_position(PhysicalPosition::new(px, py)).is_err() {
        cancel_crawl(app, state, Mode::Manual);
        state.edge = None;
        return;
    }
    if fraction >= 1.0 {
        state.crawl = None;
        finish_crawl(app, state, to, done);
    }
}

/// Settle a finished crawl into the state it was heading for.
#[cfg(target_os = "windows")]
fn finish_crawl(app: &AppHandle, state: &mut PerchState, to: (i32, i32), done: CrawlDone) {
    state.crawl = None;
    // No stale ground/descent may outlive a crawl settlement (the Come
    // and ghost-snap paths below start a fresh descent where needed).
    state.ground = None;
    state.descend = None;
    match done {
        CrawlDone::Perch {
            key,
            edge,
            peek,
            enabled,
        } => {
            if peek {
                clear_peek();
                if !enabled {
                    state.peek_until = Some(Instant::now() + Duration::from_secs(9));
                }
            }
            state.last = Some(key);
            state.perch_hwnd = Some(key.0);
            state.edge = Some(edge);
            state.mode = Mode::Perch;
            state.placed = Some(to);
            state.screen_perch = None;
            if enabled {
                if edge == Edge::Taskbar {
                    // A short sit, then back to an edge.
                    let secs = 60 + state.next_rand() % 61;
                    state.next_switch = Some(Instant::now() + Duration::from_secs(secs));
                } else {
                    state.arm_switch();
                }
            } else {
                state.next_switch = None;
            }
            // A maximized (or near-flush) window's side edge is the screen
            // edge for shy-hide purposes: behind it is off-screen.
            let flush = edge_flush_with_screen(edge, (key.1, key.2, key.3, key.4), state.last_work);
            emit_perch_edge(app, edge, flush);
        }
        CrawlDone::SitTop { key } => {
            state.last = Some(key);
            state.perch_hwnd = Some(key.0);
            state.placed = Some(to);
            state.mode = Mode::Perch;
            state.next_switch = None;
            if state.edge.is_some() {
                state.edge = None;
                emit_edge(app, "none");
            }
        }
        CrawlDone::Ground {
            key,
            kind,
            rect,
            ground_y,
            min_x,
            max_x,
        } => {
            let dir = if state.next_rand() % 2 == 0 { -1 } else { 1 };
            let until = Instant::now() + Duration::from_secs(4 + state.next_rand() % 8);
            let exit_at = state.ground_exit_at();
            state.mode = Mode::Ground;
            state.edge = None;
            state.placed = Some(to);
            state.last = Some(key);
            state.next_switch = None;
            state.ground = Some(Ground {
                kind,
                y: ground_y,
                min_x,
                max_x,
                dir,
                act: GroundAct::Idle,
                until,
                rect,
                origin: GroundOrigin::Auto,
                exit_at,
                ineligible_since: None,
            });
            emit_edge(app, "ground:idle:right");
        }
        CrawlDone::Snap { edge, screen, hwnd } => {
            // A window-edge snap whose window closed during the crawl is a
            // ghost border: land on the taskbar instead of empty air.
            if !screen
                && hwnd
                    .and_then(window_rect_of)
                    .map(|rect| rect.2 - rect.0 >= 320 && rect.3 - rect.1 >= 200)
                    != Some(true)
            {
                let s = pet_s(app);
                if let Some(work) = state.last_work {
                    let (min_x, max_x) = taskbar_ground_range(work, s);
                    start_descend(
                        app,
                        state,
                        GroundKind::Taskbar,
                        work.3,
                        min_x,
                        max_x,
                        to.0 + (150.0 * s).round() as i32,
                        to.1 + (293.0 * s).round() as i32,
                        s,
                        GroundOrigin::Placed,
                    );
                } else {
                    state.mode = Mode::Manual;
                    state.next_switch = None;
                    state.placed = Some(to);
                    emit_edge(app, "none");
                }
                return;
            }
            state.mode = Mode::Perch;
            state.edge = Some(edge);
            state.placed = Some(to);
            // Window-edge snap: ride that window even if it is not the
            // foreground one. Screen-edge snap: no window to ride.
            state.perch_hwnd = if screen { None } else { hwnd };
            if screen {
                // Sticky: no timed wander, no window-perch steal.
                state.screen_perch = Some(edge);
                state.next_switch = None;
            } else {
                state.screen_perch = None;
                state.arm_switch();
            }
            // A window edge flush with the screen hides like a screen
            // edge (see edge_flush_with_screen).
            let flush = !screen
                && hwnd
                    .and_then(window_rect_of)
                    .map(|rect| edge_flush_with_screen(edge, rect, state.last_work))
                    .unwrap_or(false);
            emit_perch_edge(app, edge, screen || flush);
        }
        CrawlDone::Come { point } => {
            let s = pet_s(app);
            let feet_y = to.1 + (293.0 * s).round() as i32;
            if cfg_bool(app, "umbrellaLanding", true) {
                if let Some((kind, ground_y, min_x, max_x)) =
                    ground_below(state, point.0, feet_y, s)
                {
                    start_descend(
                        app,
                        state,
                        kind,
                        ground_y,
                        min_x,
                        max_x,
                        point.0,
                        feet_y,
                        s,
                        GroundOrigin::Placed,
                    );
                    return;
                }
            }
            // Manual placement: no wander timer may fire late from here.
            state.mode = Mode::Manual;
            state.next_switch = None;
            state.placed = Some(to);
            emit_edge(app, "none");
        }
    }
    // Attach the glue the moment she settles, not at the next tick:
    // a window dragged within that gap must already carry her.
    publish_glue(app, state);
}

/// Window position that puts the pose anchor (logical 150, 210) on `edge`,
/// near a corner so she stays out of the way. The taskbar seat is near the
/// right end of the work area's bottom edge, clear of the Start button.
/// On a maximized window the side/bottom anchor sits exactly on the
/// work-area edge line — no inset float off the border.
#[cfg(target_os = "windows")]
fn edge_position(
    edge: Edge,
    rect: (i32, i32, i32, i32),
    work: (i32, i32, i32, i32),
    s: f64,
) -> (i32, i32) {
    let (left, top, right, bottom) = rect;
    let along_x = safe_clamp_i32(
        right - (110.0 * s).round() as i32,
        left + (80.0 * s).round() as i32,
        right - (80.0 * s).round() as i32,
    );
    let along_y = safe_clamp_i32(
        top + (170.0 * s).round() as i32,
        top + (130.0 * s).round() as i32,
        bottom - (90.0 * s).round() as i32,
    );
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

/// Raw foreground facts, judged before perch eligibility: fullscreen must
/// be decided even when the foreground is a tiny dialog, and must be
/// decided *false* for the shell/desktop/our own windows so the hidden
/// reconciliation can always bring her back.
#[cfg(target_os = "windows")]
struct FgRaw {
    hwnd: isize,
    rect: (i32, i32, i32, i32),
    work: (i32, i32, i32, i32),
    fullscreen: bool,
    eligible: bool,
}

#[cfg(target_os = "windows")]
fn fg_raw(app: &AppHandle) -> Option<FgRaw> {
    use win32::*;
    // SAFETY: plain out-parameters that outlive each call; the foreground
    // handle is null-checked first.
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
    let (screen, work) = monitor_rects_of(foreground as isize)?;
    let fullscreen = is_fullscreen(app, foreground as isize, rect, screen, work);
    Some(FgRaw {
        hwnd: foreground as isize,
        rect,
        work,
        fullscreen,
        eligible: rect.2 - rect.0 >= 320 && rect.3 - rect.1 >= 200,
    })
}

/// Foreground window frame + work area, or None for our own windows, shell
/// windows, minimized/invisible or tiny windows.
#[cfg(target_os = "windows")]
fn fg_info(app: &AppHandle) -> Option<FgInfo> {
    let raw = fg_raw(app)?;
    if !raw.eligible {
        return None;
    }
    Some(FgInfo {
        hwnd: raw.hwnd,
        rect: raw.rect,
        work: raw.work,
        fullscreen: raw.fullscreen,
    })
}

/// Is the raw foreground a fullscreen window on the pet's own monitor?
/// Judged independently of perch eligibility so the hidden-state
/// reconciliation in the tick can never be skipped by an early return.
#[cfg(target_os = "windows")]
fn foreground_fullscreen(app: &AppHandle) -> bool {
    fg_raw(app).map(|raw| raw.fullscreen).unwrap_or(false)
}

/// Fullscreen (a game, a video) vs merely maximized. Covering the whole
/// monitor is necessary but not sufficient:
/// - Only a fullscreen window on *her* monitor hides her; one on another
///   display leaves her alone.
/// - If the work area reserves a taskbar strip on that monitor
///   (work != monitor), a window covering the strip has hidden the
///   taskbar — that is fullscreen; a maximized window stops at the work
///   edge and never covers it.
/// - If no strip is reserved (auto-hide taskbar, or the taskbar lives on
///   another monitor), a maximized or manually full-sized *captioned*
///   window also covers the monitor and must not hide her. There,
///   fullscreen requires a borderless popup style (games, F11 video,
///   slideshows); a zoomed captioned window is just maximized.
#[cfg(target_os = "windows")]
fn is_fullscreen(
    app: &AppHandle,
    hwnd: isize,
    rect: (i32, i32, i32, i32),
    screen: (i32, i32, i32, i32),
    work: (i32, i32, i32, i32),
) -> bool {
    use win32::*;
    let covers_monitor = rect.0 <= screen.0 + 2
        && rect.1 <= screen.1 + 2
        && rect.2 >= screen.2 - 2
        && rect.3 >= screen.3 - 2;
    if !covers_monitor {
        return false;
    }
    // Her monitor only: her window centre must lie on this display.
    if let Some(pet) = app.get_webview_window("pet") {
        if let (Ok(pos), Ok(size)) = (pet.outer_position(), pet.outer_size()) {
            let (cx, cy) = (
                pos.x + size.width as i32 / 2,
                pos.y + size.height as i32 / 2,
            );
            if cx < screen.0 || cx >= screen.2 || cy < screen.1 || cy >= screen.3 {
                return false;
            }
        }
    }
    let taskbar_reserved = (work.0 - screen.0).abs() > 2
        || (work.1 - screen.1).abs() > 2
        || (screen.2 - work.2).abs() > 2
        || (screen.3 - work.3).abs() > 2;
    if taskbar_reserved {
        return true;
    }
    // No taskbar strip on this monitor: distinguish borderless fullscreen
    // from a maximized captioned app (auto-hide taskbar case).
    const GWL_STYLE: i32 = -16;
    const WS_POPUP: u32 = 0x8000_0000;
    const WS_CAPTION: u32 = 0x00C0_0000;
    const WS_THICKFRAME: u32 = 0x0004_0000;
    const WS_SYSMENU: u32 = 0x0008_0000;
    let style = unsafe { GetWindowLongPtrW(hwnd as Hwnd, GWL_STYLE) } as u32;
    // A zoomed borderless window is windowed-fullscreen; a zoomed
    // captioned window is maximized and keeps her visible, so the
    // caption check is what separates them here.
    let _zoomed = unsafe { IsZoomed(hwnd as Hwnd) } != 0;
    style & WS_CAPTION == 0
        && (style & WS_POPUP != 0 || style & (WS_THICKFRAME | WS_SYSMENU) == 0)
}

/// (monitor, work area) of the display a window is on.
#[cfg(target_os = "windows")]
fn monitor_rects_of(hwnd: isize) -> Option<((i32, i32, i32, i32), (i32, i32, i32, i32))> {
    use win32::*;
    const MONITOR_DEFAULTTONEAREST: u32 = 2;
    let monitor = unsafe { MonitorFromWindow(hwnd as Hwnd, MONITOR_DEFAULTTONEAREST) };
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
    Some((
        (info.monitor.left, info.monitor.top, info.monitor.right, info.monitor.bottom),
        (info.work.left, info.work.top, info.work.right, info.work.bottom),
    ))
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

/// Remember the last eligible foreground rect with its handle + timestamp.
#[cfg(target_os = "windows")]
fn set_last_rect(
    state: &mut PerchState,
    hwnd: isize,
    rect: (i32, i32, i32, i32),
    work: (i32, i32, i32, i32),
) {
    state.last_rect = Some(rect);
    state.last_rect_hwnd = Some(hwnd);
    state.last_rect_at = Some(Instant::now());
    state.last_work = Some(work);
}

/// The remembered foreground rect, revalidated against the live window:
/// a closed/minimized/shrunk window's rect is a ghost border and expires
/// here instead of being snapped or landed on. A still-live window
/// refreshes the rect + timestamp. Unrefreshed for 45 s (hidden, asleep)
/// also expires, so a reused handle is never trusted blindly.
#[cfg(target_os = "windows")]
fn validated_last_rect(
    state: &mut PerchState,
) -> Option<((i32, i32, i32, i32), (i32, i32, i32, i32), isize)> {
    let (work, hwnd, at) = match (state.last_work, state.last_rect_hwnd, state.last_rect_at) {
        (Some(work), Some(hwnd), Some(at)) if state.last_rect.is_some() => (work, hwnd, at),
        _ => {
            state.last_rect = None;
            state.last_rect_hwnd = None;
            state.last_rect_at = None;
            return None;
        }
    };
    if at.elapsed() > Duration::from_secs(45) {
        state.last_rect = None;
        state.last_rect_hwnd = None;
        state.last_rect_at = None;
        return None;
    }
    match window_rect_of(hwnd) {
        Some(rect) if rect.2 - rect.0 >= 320 && rect.3 - rect.1 >= 200 => {
            state.last_rect = Some(rect);
            state.last_rect_at = Some(Instant::now());
            Some((rect, work, hwnd))
        }
        _ => {
            state.last_rect = None;
            state.last_rect_hwnd = None;
            state.last_rect_at = None;
            None
        }
    }
}

/// Note the current foreground as a follow candidate; returns true once
/// the same window has held the foreground for 600 ms (Alt-Tab guard).
#[cfg(target_os = "windows")]
fn note_fg_candidate(state: &mut PerchState, hwnd: isize) -> bool {
    match state.fg_candidate {
        Some((candidate, since)) if candidate == hwnd => {
            since.elapsed() >= Duration::from_millis(600)
        }
        _ => {
            state.fg_candidate = Some((hwnd, Instant::now()));
            false
        }
    }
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

/// Full ground recheck for a window she is standing on / descending to:
/// still wide and un-maximized (`window_is_ground`), still on-screen
/// enough that its top edge is a real ground line above the taskbar, and
/// with a non-empty walking range. A maximized or off-screen ground
/// window fails this and she descends to the taskbar instead.
#[cfg(target_os = "windows")]
fn ground_window_eligible(rect: (i32, i32, i32, i32), work: (i32, i32, i32, i32), s: f64) -> bool {
    if !window_is_ground(rect, work, s) {
        return false;
    }
    let (min_x, max_x) = window_ground_range(rect, s);
    // Top edge visible above the taskbar, walking range overlapping the
    // work area (not dragged off either side).
    rect.1 < work.3 - (30.0 * s).round() as i32
        && max_x > work.0 + (40.0 * s).round() as i32
        && min_x < work.2 - (40.0 * s).round() as i32
        && max_x - min_x >= (120.0 * s).round() as i32
}

#[cfg(target_os = "windows")]
fn pet_scale_of(app: &AppHandle) -> f64 {
    safe_clamp_f64(cfg_f64(app, "petScale", 1.0), 0.65, 1.6)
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
    if let Some(fg) = fg_info(app) {
        if !fg.fullscreen {
            set_last_rect(state, fg.hwnd, fg.rect, fg.work);
            state.last = Some((fg.hwnd, fg.rect.0, fg.rect.1, fg.rect.2, fg.rect.3));
        }
    }
    // Screen edges come from the pet's own monitor so they work even with
    // no eligible foreground window (desktop, shell) and on any display.
    let screen_work = pet_work_area(&pet).or(state.last_work);
    if state.last_work.is_none() {
        state.last_work = screen_work;
    }
    // Only a revalidated live window offers window edges: a closed or
    // minimized window's remembered rect is a ghost border, never a snap
    // target. Screen edges below remain available regardless.
    let rect_work = validated_last_rect(state).map(|(rect, work, _)| (rect, work));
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
    let dwell_ms = safe_clamp_f64(cfg_f64(app, "snapDwellMs", 1000.0), 200.0, 3000.0) as u64;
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
        let fraction = safe_clamp_f64((ground_y - feet_y) as f64 / (700.0 * s), 0.0, 1.0);
        if (fraction - state.last_shadow).abs() > 0.03 {
            state.last_shadow = fraction;
            let _ = app.emit_to("pet", "karina-shadow", fraction);
        }
    }
}

/// The ground directly below an anchor x: the last foreground window's top
/// when she is above a usable window, otherwise the taskbar top. The
/// remembered window is revalidated first — a closed/minimized/maximized
/// window is never landed on; the taskbar is the fallback ground.
/// Returns (kind, ground_y, min_x, max_x).
#[cfg(target_os = "windows")]
fn ground_below(
    state: &mut PerchState,
    anchor_x: i32,
    feet_y: i32,
    s: f64,
) -> Option<(GroundKind, i32, i32, i32)> {
    let work = state.last_work?;
    if let Some((rect, rect_work, hwnd)) = validated_last_rect(state) {
        if ground_window_eligible(rect, rect_work, s)
            && anchor_x >= rect.0
            && anchor_x <= rect.2
            && feet_y <= rect.1 + (30.0 * s).round() as i32
        {
            let (min_x, max_x) = window_ground_range(rect, s);
            return Some((GroundKind::Window(hwnd), rect.1, min_x, max_x));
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
    if let Some(fg) = fg_info(app) {
        if !fg.fullscreen {
            set_last_rect(state, fg.hwnd, fg.rect, fg.work);
            state.last = Some((fg.hwnd, fg.rect.0, fg.rect.1, fg.rect.2, fg.rect.3));
        }
    }
    // Screen-edge snap / blank-area landing still need a work area when no
    // eligible foreground window was ever seen (e.g. dropped on desktop).
    if state.last_work.is_none() {
        state.last_work = pet_work_area(&pet);
    }
    let preview = if state.preview_armed { state.dwell_target } else { None };
    clear_preview_shadow(app, state);
    if let Some((edge, screen)) = preview {
        // Dwell-snap: perch straight into the edge, no falling. Screen
        // edges pin the anchor to the screen edge line itself (bottom =
        // taskbar top, work.3), keeping her place along the edge; window
        // edges keep the existing rect-based placement.
        let placed = if screen {
            pet_work_area(&pet).or(state.last_work).map(|work| {
                let anchor_y = pos.y + (210.0 * s).round() as i32;
                let (ax, ay) = match edge {
                    Edge::Left => (
                        work.0,
                        safe_clamp_i32(
                            anchor_y,
                            work.1 + (130.0 * s).round() as i32,
                            work.3 - (90.0 * s).round() as i32,
                        ),
                    ),
                    Edge::Right => (
                        work.2,
                        safe_clamp_i32(
                            anchor_y,
                            work.1 + (130.0 * s).round() as i32,
                            work.3 - (90.0 * s).round() as i32,
                        ),
                    ),
                    // Head + paws over the taskbar's top edge, body below it.
                    Edge::Bottom => (
                        safe_clamp_i32(
                            anchor_x,
                            work.0 + (80.0 * s).round() as i32,
                            work.2 - (80.0 * s).round() as i32,
                        ),
                        work.3,
                    ),
                    _ => (anchor_x, anchor_y),
                };
                (ax - (150.0 * s).round() as i32, ay - (210.0 * s).round() as i32)
            })
        } else {
            // Window-edge snap only onto a revalidated live window; a
            // ghost rect falls through to the umbrella landing below.
            validated_last_rect(state).map(|(rect, work, _)| {
                let (x, y) = edge_position(edge, rect, work, s);
                match edge {
                    Edge::Top | Edge::Bottom => (pos.x, y),
                    Edge::Left | Edge::Right => (x, pos.y),
                    Edge::Taskbar => (x, y),
                }
            })
        };
        if let Some((x, y)) = placed {
            let hwnd = if screen {
                None
            } else {
                validated_last_rect(state).map(|(_, _, hwnd)| hwnd)
            };
            start_crawl(
                app,
                state,
                &pet,
                (x, y),
                CrawlDone::Snap { edge, screen, hwnd },
            );
            return;
        }
    }
    state.screen_perch = None;
    if !cfg_bool(app, "umbrellaLanding", true) {
        // Manual placement clears the wander timer (it must not fire
        // late and yank her away from where Yunny put her).
        state.mode = Mode::Manual;
        state.next_switch = None;
        state.placed = Some((pos.x, pos.y));
        emit_edge(app, "none");
        return;
    }
    let Some((kind, ground_y, min_x, max_x)) = ground_below(state, anchor_x, feet_y, s) else {
        state.mode = Mode::Manual;
        state.next_switch = None;
        state.placed = Some((pos.x, pos.y));
        emit_edge(app, "none");
        return;
    };
    start_descend(
        app,
        state,
        kind,
        ground_y,
        min_x,
        max_x,
        anchor_x,
        feet_y,
        s,
        GroundOrigin::Placed,
    );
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
#[allow(clippy::too_many_arguments)]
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
    origin: GroundOrigin,
) {
    // Includes the safety exception: her ground window closing under her
    // mid-weather floats her to the taskbar, weather or not.
    weather_outranked(state);
    state.screen_perch = None;
    state.next_switch = None;
    let hop = ground_y - feet_y < (130.0 * s).round() as i32;
    // The tracked rect belongs to the descent's own ground window only;
    // a taskbar descent (or a different window's rect) must not retarget
    // her onto a stale border mid-fall.
    let rect = match kind {
        GroundKind::Window(hwnd) => window_rect_of(hwnd),
        GroundKind::Taskbar => None,
    };
    state.descend = Some(Descend {
        kind,
        target_y: ground_y,
        min_x,
        max_x,
        x: safe_clamp_i32(anchor_x, min_x, max_x),
        started: Instant::now(),
        hop,
        rect,
        origin,
    });
    state.mode = Mode::Descend;
    state.ground = None;
    state.crawl = None;
    // Descending is her own motion: detach the glue from the old window.
    publish_glue(app, state);
    emit_edge(app, if hop { "hop" } else { "descend" });
}

/// One step of crawl / ground walking / descending / drop / come-here.
/// Returns true when it consumed the tick; false lets perch logic run the
/// same tick (ground exiting to follow a new foreground window, or a
/// ground-exit-timer wander to an edge).
#[cfg(target_os = "windows")]
fn active_tick(app: &AppHandle, state: &mut PerchState, enabled: bool) -> bool {
    let drop = DROP_REQUESTED_MS.swap(0, Ordering::SeqCst) != 0;
    let come = COME_REQUESTED_MS.swap(0, Ordering::SeqCst) != 0;
    if !drop
        && !come
        && state.mode != Mode::Ground
        && state.mode != Mode::Descend
        && state.mode != Mode::Crawl
    {
        return false;
    }
    // Fullscreen hiding is the tick reconciliation's job and has already
    // run; this is only a safety net so no step moves her over a game.
    let fg = fg_info(app);
    let fg_stable = match &fg {
        Some(fg) if !fg.fullscreen => {
            set_last_rect(state, fg.hwnd, fg.rect, fg.work);
            note_fg_candidate(state, fg.hwnd)
        }
        Some(_) => return true,
        None => false,
    };
    if come {
        come_here(app, state);
        return true;
    }
    if drop {
        handle_drop(app, state);
        return true;
    }
    match state.mode {
        Mode::Crawl => {
            crawl_step(app, state);
            true
        }
        Mode::Descend => {
            // `last` is deliberately not updated to a new foreground
            // during descent: after touchdown the ground logic compares
            // against it and follows the new window (candidate already
            // noted above, so the 600 ms stability clock is running).
            descend_step(app, state);
            true
        }
        Mode::Ground => ground_active(app, state, enabled, fg.as_ref(), fg_stable),
        _ => false,
    }
}

/// Ground mode's tick: ground is never terminal. It exits to follow a
/// newly focused app (600 ms-stable, weather-deferred while a moment
/// plays), exits on its timer back to an edge wander, and exits when
/// `perchOnWindow` / `groundStroll` is switched off — a placed ground
/// then simply becomes manual where she stands, an auto ground with
/// perching still on wanders back to an edge. Returns false when perch
/// logic should run this same tick to carry out the exit.
#[cfg(target_os = "windows")]
fn ground_active(
    app: &AppHandle,
    state: &mut PerchState,
    enabled: bool,
    fg: Option<&FgInfo>,
    fg_stable: bool,
) -> bool {
    let Some(ground) = &state.ground else {
        state.mode = Mode::Manual;
        state.next_switch = None;
        return true;
    };
    let (origin, exit_at) = (ground.origin, ground.exit_at);
    let stroll_enabled = cfg_bool(app, "groundStroll", true);
    if !enabled || !stroll_enabled {
        state.ground = None;
        state.next_switch = None;
        if enabled && origin == GroundOrigin::Auto {
            // groundStroll off, perching on: wander back to an edge
            // (deferred while weather plays, like any other follow).
            state.mode = Mode::Perch;
            state.suppress_ground_once = true;
            if weather_hold_active() {
                state.weather_deferred = true;
                state.next_switch = Some(Instant::now());
                return true;
            }
            state.next_switch = Some(Instant::now());
            return false;
        }
        // Perching off, or a ground the user placed her on: stay put.
        state.mode = Mode::Manual;
        state.edge = None;
        emit_edge(app, "none");
        return true;
    }
    if weather_hold_active() {
        // On the ground during weather she does not crawl over to a newly
        // focused window, and the exit timer does not fire either;
        // remember the follow is owed (compared by handle, so her own
        // ground window merely moving does not count) and keep `last` as
        // the pre-weather window so switching back un-owes it. The
        // weather-end edge in the tick pays it.
        let fg_changed = fg
            .map(|fg| state.last.map(|key| key.0) != Some(fg.hwnd))
            .unwrap_or(false);
        if Instant::now() >= exit_at {
            state.suppress_ground_once = true;
        }
        state.weather_deferred = fg_changed || Instant::now() >= exit_at;
        ground_step(app, state);
        return true;
    }
    if let Some(fg) = fg {
        if state.last.map(|key| key.0) != Some(fg.hwnd) {
            // A different app took the foreground: follow it once it has
            // held focus for 600 ms (Alt-Tab guard). `last` cleared by a
            // hide/fullscreen restore follows at once, as before.
            if state.last.is_none() || fg_stable {
                state.ground = None;
                state.mode = Mode::Perch;
                state.last = None;
                state.next_switch = None;
                return false;
            }
            ground_step(app, state);
            return true;
        }
        state.last = Some((fg.hwnd, fg.rect.0, fg.rect.1, fg.rect.2, fg.rect.3));
    }
    if Instant::now() >= exit_at {
        // Ground exit timer: wander back to a window edge (not straight
        // back onto a ground) via the timed-wander path, which still
        // checks she is where the ground left her.
        state.ground = None;
        state.mode = Mode::Perch;
        state.next_switch = Some(Instant::now());
        state.suppress_ground_once = true;
        return false;
    }
    ground_step(app, state);
    true
}

#[cfg(target_os = "windows")]
fn come_here(app: &AppHandle, state: &mut PerchState) {
    use win32::*;
    weather_outranked(state);
    state.screen_perch = None;
    state.ground = None;
    state.descend = None;
    let Some(pet) = app.get_webview_window("pet") else {
        return;
    };
    let Ok(size) = pet.outer_size() else { return };
    let s = size.width as f64 / 300.0;
    let mut point = Point { x: 0, y: 0 };
    if unsafe { GetCursorPos(&mut point) } == 0 {
        return;
    }
    // Crawl to beside the cursor (cancellable steps), then float down to
    // the ground below it — revalidated at arrival in `finish_crawl`.
    let x = point.x - (150.0 * s).round() as i32;
    let y = point.y - (210.0 * s).round() as i32;
    if !start_crawl(
        app,
        state,
        &pet,
        (x, y),
        CrawlDone::Come {
            point: (point.x, point.y),
        },
    ) {
        state.mode = Mode::Manual;
        state.next_switch = None;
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
    let feet_y = pos.y + (293.0 * s).round() as i32;
    let work = pet_work_area(&pet).or(state.last_work);
    let Some(descend) = &state.descend else {
        state.mode = Mode::Manual;
        state.next_switch = None;
        return;
    };
    let (kind, origin) = (descend.kind, descend.origin);
    // Retarget revalidation: the ground window must still exist *and*
    // still be eligible ground (not maximized, not moved off-screen, its
    // top edge still below her feet). Anything else retargets the
    // descent to the taskbar rather than landing on a ghost border.
    match kind {
        GroundKind::Window(hwnd) => {
            let window_work = monitor_rects_of(hwnd).map(|(_, work)| work).or(work);
            let eligible_rect = window_rect_of(hwnd).filter(|rect| {
                window_work
                    .map(|work| ground_window_eligible(*rect, work, s))
                    .unwrap_or(false)
                    && rect.1 >= feet_y - (30.0 * s).round() as i32
            });
            match eligible_rect {
                Some(rect) => {
                    if let Some(descend) = state.descend.as_mut() {
                        if Some(rect) != descend.rect {
                            descend.rect = Some(rect);
                            descend.target_y = rect.1;
                            let (min_x, max_x) = window_ground_range(rect, s);
                            descend.min_x = min_x;
                            descend.max_x = max_x;
                            descend.x = safe_clamp_i32(descend.x, min_x, max_x);
                        }
                    }
                }
                None => {
                    let Some(work) = work else {
                        state.descend = None;
                        state.mode = Mode::Manual;
                        state.next_switch = None;
                        emit_edge(app, "none");
                        return;
                    };
                    if let Some(descend) = state.descend.as_mut() {
                        let (min_x, max_x) = taskbar_ground_range(work, s);
                        descend.kind = GroundKind::Taskbar;
                        descend.target_y = work.3;
                        descend.min_x = min_x;
                        descend.max_x = max_x;
                        descend.x = safe_clamp_i32(descend.x, min_x, max_x);
                        descend.rect = None;
                    }
                }
            }
        }
        GroundKind::Taskbar => {
            // Track the current work area (taskbar moved/resized, or she
            // crossed to another monitor mid-descent).
            if let (Some(work), Some(descend)) = (work, state.descend.as_mut()) {
                let (min_x, max_x) = taskbar_ground_range(work, s);
                descend.target_y = work.3;
                descend.min_x = min_x;
                descend.max_x = max_x;
                descend.x = safe_clamp_i32(descend.x, min_x, max_x);
            }
        }
    }
    let Some(descend) = &state.descend else {
        return;
    };
    let (target_y, descend_x, hop, started) =
        (descend.target_y, descend.x, descend.hop, descend.started);
    let speed = if hop { 340.0 } else { 150.0 } * s;
    let step = ((speed * 0.05).round() as i32).max(1);
    let sway = if hop {
        0.0
    } else {
        (started.elapsed().as_secs_f64() * 2.4).sin() * 14.0 * s
    } as i32;
    let target_x = descend_x + sway - (150.0 * s).round() as i32;
    if feet_y + step >= target_y {
        // Touch down: feet exactly on the ground line.
        let y = target_y - (293.0 * s).round() as i32;
        let x = descend_x - (150.0 * s).round() as i32;
        let _ = pet.set_position(PhysicalPosition::new(x, y));
        let Some(descend) = state.descend.take() else {
            return;
        };
        let dir = if state.next_rand() % 2 == 0 { -1 } else { 1 };
        let until = Instant::now() + Duration::from_secs(6 + state.next_rand() % 10);
        let exit_at = state.ground_exit_at();
        state.mode = Mode::Ground;
        state.next_switch = None;
        state.ground = Some(Ground {
            kind: descend.kind,
            y: descend.target_y,
            min_x: descend.min_x,
            max_x: descend.max_x,
            dir,
            act: GroundAct::Idle,
            until,
            rect: descend.rect,
            origin,
            exit_at,
            ineligible_since: None,
        });
        state.placed = Some((x, y));
        // Establish the follow baseline if none exists (dropped on the
        // desktop), so she does not instantly exit the ground she just
        // landed on; a pre-existing baseline is kept so a foreground
        // change during descent is still followed from the ground.
        if state.last.is_none() {
            if let Some(fg) = fg_info(app) {
                if !fg.fullscreen {
                    state.last = Some((fg.hwnd, fg.rect.0, fg.rect.1, fg.rect.2, fg.rect.3));
                }
            }
        }
        state.perch_hwnd = None;
        emit_edge(app, "landed");
        publish_glue(app, state);
        return;
    }
    let _ = pet.set_position(PhysicalPosition::new(target_x, pos.y + step));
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
    let pet_work = pet_work_area(&pet);
    let last_work = state.last_work;
    let Some(ground) = &state.ground else {
        state.mode = Mode::Manual;
        state.next_switch = None;
        return;
    };
    let (kind, origin, old_rect, ineligible_since) = (
        ground.kind,
        ground.origin,
        ground.rect,
        ground.ineligible_since,
    );
    // Follow the ground window; if it closes/minimizes, float to the
    // taskbar. If it is maximized or moved off-screen its top edge is no
    // longer ground: after a short grace (the user may be dragging it
    // back into place) she umbrella-descends to the taskbar instead of
    // standing on a border that is no longer there.
    match kind {
        GroundKind::Window(hwnd) => {
            let window_work = monitor_rects_of(hwnd)
                .map(|(_, work)| work)
                .or(pet_work)
                .or(last_work);
            match window_rect_of(hwnd) {
                Some(rect)
                    if window_work
                        .map(|work| ground_window_eligible(rect, work, s))
                        .unwrap_or(false) =>
                {
                    if let Some(ground) = state.ground.as_mut() {
                        ground.ineligible_since = None;
                    }
                    if Some(rect) != old_rect {
                        // Ride the moving window at the same relative
                        // spot, clamped into the (possibly resized)
                        // walking range; walking pauses until it settles.
                        let old = old_rect.unwrap_or(rect);
                        let dx = rect.0 - old.0;
                        let (min_x, max_x) = window_ground_range(rect, s);
                        let anchor_x = safe_clamp_i32(
                            pos.x + (150.0 * s).round() as i32 + dx,
                            min_x,
                            max_x,
                        );
                        let x = anchor_x - (150.0 * s).round() as i32;
                        let y = rect.1 - (293.0 * s).round() as i32;
                        let _ = pet.set_position(PhysicalPosition::new(x, y));
                        state.placed = Some((x, y));
                        state.window_moving_until =
                            Some(Instant::now() + Duration::from_millis(450));
                        if let Some(ground) = state.ground.as_mut() {
                            ground.rect = Some(rect);
                            ground.y = rect.1;
                            ground.min_x = min_x;
                            ground.max_x = max_x;
                        }
                        return;
                    }
                }
                Some(rect) => {
                    // Grace runs from when the ineligible rect settles:
                    // a window still being dragged (rect changing) may
                    // be dragged back into eligible ground.
                    let still_moving = old_rect != Some(rect);
                    let since = if still_moving {
                        Instant::now()
                    } else {
                        ineligible_since.unwrap_or_else(Instant::now)
                    };
                    if let Some(ground) = state.ground.as_mut() {
                        ground.rect = Some(rect);
                        ground.ineligible_since = Some(since);
                    }
                    if since.elapsed() >= Duration::from_millis(600) {
                        descend_to_taskbar(app, state, &pet, pos, s, origin);
                    } else if let Some(work) = window_work {
                        // Stay visible, clamped to the work area, while
                        // the grace runs — never ride the window off the
                        // screen or up into a maximized top edge.
                        let anchor_x = safe_clamp_i32(
                            pos.x + (150.0 * s).round() as i32,
                            work.0 + (40.0 * s).round() as i32,
                            work.2 - (40.0 * s).round() as i32,
                        );
                        let feet_y = safe_clamp_i32(
                            pos.y + (293.0 * s).round() as i32,
                            work.1 + (90.0 * s).round() as i32,
                            work.3,
                        );
                        let x = anchor_x - (150.0 * s).round() as i32;
                        let y = feet_y - (293.0 * s).round() as i32;
                        let _ = pet.set_position(PhysicalPosition::new(x, y));
                        state.placed = Some((x, y));
                    }
                    return;
                }
                None => {
                    descend_to_taskbar(app, state, &pet, pos, s, origin);
                    return;
                }
            }
        }
        GroundKind::Taskbar => {
            // Track the current work area so a taskbar move/resize or a
            // monitor change keeps her feet on its top edge.
            if let Some(work) = pet_work {
                let (min_x, max_x) = taskbar_ground_range(work, s);
                let mut moved = None;
                if let Some(ground) = state.ground.as_mut() {
                    if ground.y != work.3 || ground.min_x != min_x || ground.max_x != max_x {
                        ground.y = work.3;
                        ground.min_x = min_x;
                        ground.max_x = max_x;
                        let anchor_x = safe_clamp_i32(
                            pos.x + (150.0 * s).round() as i32,
                            min_x,
                            max_x,
                        );
                        moved = Some((
                            anchor_x - (150.0 * s).round() as i32,
                            work.3 - (293.0 * s).round() as i32,
                        ));
                    }
                }
                if let Some((x, y)) = moved {
                    let _ = pet.set_position(PhysicalPosition::new(x, y));
                    state.placed = Some((x, y));
                }
            }
        }
    }
    // Weather playing: stay put and finish it — no strolling, no activity
    // change (sitting/sleeping would cancel the moment), no umbrella jump.
    // Following her ground window as it moves, and floating to the taskbar
    // if it closes or stops being ground under her, already happened
    // above: safety over weather. Same freeze while her ground window is
    // being moved: ride it, do not walk or change activity until it settles.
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
    let Some(ground) = state.ground.as_mut() else {
        state.mode = Mode::Manual;
        state.next_switch = None;
        return;
    };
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
    let (min_x, max_x, ground_y, dir) = (ground.min_x, ground.max_x, ground.y, ground.dir);
    if max_x - min_x < (40.0 * s).round() as i32 {
        return;
    }
    // Walk, turning at the ends of the ground. Now and then, at the end of
    // a window-top ground, she umbrella-jumps down to the taskbar herself.
    let step = ((58.0 * s * 0.05).round() as i32).max(1) * dir;
    let next_x = anchor_x + step;
    if next_x <= min_x || next_x >= max_x {
        let at_window = matches!(kind, GroundKind::Window(_));
        if at_window && jump_rand % 4 == 0 {
            descend_to_taskbar(app, state, &pet, pos, s, origin);
            return;
        }
        if let Some(ground) = state.ground.as_mut() {
            ground.dir = -ground.dir;
            emit_edge(
                app,
                &format!(
                    "ground:walk:{}",
                    if ground.dir < 0 { "left" } else { "right" }
                ),
            );
        }
        return;
    }
    let y = ground_y - (293.0 * s).round() as i32;
    let _ = pet.set_position(PhysicalPosition::new(pos.x + step, y));
    state.placed = Some((pos.x + step, y));
}

/// Does a vanished perch window mean she must float down? Only a real
/// window-edge perch (or the no-poses sit-on-top, edge None) qualifies:
/// a screen-edge perch has no window to lose, the taskbar seat sits on
/// the taskbar itself, and manual placement / ground / crawl / descent
/// own their own close handling.
fn perch_gone_applies(
    mode: Mode,
    screen_perch: Option<Edge>,
    edge: Option<Edge>,
    has_perch_hwnd: bool,
    window_still_usable: bool,
) -> bool {
    mode == Mode::Perch
        && screen_perch.is_none()
        && edge != Some(Edge::Taskbar)
        && has_perch_hwnd
        && !window_still_usable
}

/// The window she is perched on closed / minimized / shrank to a sliver:
/// umbrella-descend to the taskbar top, matching ground mode's close
/// behaviour. Without this she froze mid-air: perch logic only ever
/// reacts to an eligible foreground window, so closing her window onto
/// the desktop (or a shell/tiny/own window) early-returned every tick,
/// and a non-foreground snap target closing changed nothing at all.
/// The perch poll is 400 ms, so she starts floating within ~0.4 s.
/// Returns true when it consumed the tick.
#[cfg(target_os = "windows")]
fn perch_window_gone_descend(app: &AppHandle, state: &mut PerchState) -> bool {
    let usable = state
        .perch_hwnd
        .and_then(window_rect_of)
        .map(|rect| rect.2 - rect.0 >= 320 && rect.3 - rect.1 >= 200)
        .unwrap_or(false);
    if !perch_gone_applies(
        state.mode,
        state.screen_perch,
        state.edge,
        state.perch_hwnd.is_some(),
        usable,
    ) {
        return false;
    }
    let Some(pet) = app.get_webview_window("pet") else {
        return false;
    };
    let (Ok(size), Ok(pos)) = (pet.outer_size(), pet.outer_position()) else {
        return false;
    };
    let s = size.width as f64 / 300.0;
    // A peek perch whose window vanished is over; the bubble still
    // announces the message from wherever she lands.
    clear_peek();
    state.peek_until = None;
    state.pre_peek = None;
    state.edge = None;
    state.perch_hwnd = None;
    state.last = None;
    state.fg_candidate = None;
    state.reperch_after_move = false;
    state.window_moving_until = None;
    descend_to_taskbar(app, state, &pet, pos, s, GroundOrigin::Auto);
    true
}

/// Float from a ground that vanished / stopped being ground (or an
/// umbrella jump off its end) down to the taskbar top.
#[cfg(target_os = "windows")]
fn descend_to_taskbar(
    app: &AppHandle,
    state: &mut PerchState,
    pet: &tauri::WebviewWindow,
    pos: tauri::PhysicalPosition<i32>,
    s: f64,
    origin: GroundOrigin,
) {
    let anchor_x = pos.x + (150.0 * s).round() as i32;
    let feet_y = pos.y + (293.0 * s).round() as i32;
    state.ground = None;
    match pet_work_area(pet).or(state.last_work) {
        Some(work) => {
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
                origin,
            );
        }
        None => {
            state.mode = Mode::Manual;
            state.next_switch = None;
            emit_edge(app, "none");
        }
    }
}

/// Enter ground mode on the foreground window's top (or the taskbar),
/// crawling there first. Used by the perch wander instead of an edge.
#[cfg(target_os = "windows")]
fn enter_ground(
    app: &AppHandle,
    state: &mut PerchState,
    key: PerchKey,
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
    start_crawl(
        app,
        state,
        &pet,
        (x, y),
        CrawlDone::Ground {
            key,
            kind,
            rect: match kind {
                GroundKind::Window(_) => Some(rect),
                GroundKind::Taskbar => None,
            },
            ground_y,
            min_x,
            max_x,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn perch_window_gone_descends() {
        // Window-edge perch, window closed/minimized/shrunk: float down.
        assert!(perch_gone_applies(
            Mode::Perch,
            None,
            Some(Edge::Right),
            true,
            false
        ));
        // No-poses sit-on-top (edge None) likewise.
        assert!(perch_gone_applies(Mode::Perch, None, None, true, false));
        // Window still usable: stay perched.
        assert!(!perch_gone_applies(
            Mode::Perch,
            None,
            Some(Edge::Right),
            true,
            true
        ));
        // Screen-edge perch and taskbar seat have no window to lose.
        assert!(!perch_gone_applies(
            Mode::Perch,
            Some(Edge::Left),
            Some(Edge::Left),
            false,
            false
        ));
        assert!(!perch_gone_applies(
            Mode::Perch,
            None,
            Some(Edge::Taskbar),
            true,
            false
        ));
        // Manual placement and other modes are untouched.
        for mode in [Mode::Manual, Mode::Ground, Mode::Crawl, Mode::Descend] {
            assert!(!perch_gone_applies(
                mode,
                None,
                Some(Edge::Top),
                true,
                false
            ));
        }
        // No perch window recorded (startup): nothing to descend from.
        assert!(!perch_gone_applies(
            Mode::Perch,
            None,
            Some(Edge::Top),
            false,
            false
        ));
    }
}
