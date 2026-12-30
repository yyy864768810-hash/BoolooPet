// ============================================================================
// Karina's inbox — the hand-off between the pet and Muse.
//
// Dropping a file on the pet copies it into `Desktop/Karina收件箱/`, where
// Karina picks it up; messages Karina leaves in that folder's `messages.json`
// (a JSON array of `{ id, text }`) are announced by the pet once and consumed.
// The folder is the whole protocol: no network, no credentials, and the user
// can see exactly what changed hands.
// ============================================================================

use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter, Manager};

/// The inbox folder on the desktop.
const INBOX_DIR: &str = "Karina收件箱";
/// The message file Karina writes into the inbox.
const MESSAGES_FILE: &str = "messages.json";
/// The weather file Karina refreshes in the inbox (Changsha, Yunny's city).
const WEATHER_FILE: &str = "weather.json";
/// Weather older than this is stale and the seasonal guess takes over.
const WEATHER_MAX_AGE_SECS: i64 = 6 * 60 * 60;
/// One dropped file may be at most this large; bigger is skipped, not copied.
const MAX_FILE_BYTES: u64 = 100 * 1024 * 1024;
/// One drop may hand over at most this many files.
const MAX_FILES_PER_DROP: usize = 50;
/// One poll announces at most this many messages.
const MAX_MESSAGES: usize = 20;
/// A single message is a bubble, not a document.
const MAX_MESSAGE_CHARS: usize = 500;

fn inbox_dir(app: &AppHandle) -> Result<PathBuf, String> {
    let desktop = app
        .path()
        .desktop_dir()
        .or_else(|_| app.path().home_dir().map(|home| home.join("Desktop")))
        .map_err(|error| error.to_string())?;
    Ok(desktop.join(INBOX_DIR))
}

fn stamp() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis())
        .unwrap_or(0)
}

/// Where a dropped file lands: its own name, or `name-<timestamp>.ext` when
/// that name is taken (the message file's name is always taken — a dropped
/// `messages.json` must not be mistaken for a message from Karina).
fn unique_destination(dir: &Path, file_name: &str, stamp: u128) -> PathBuf {
    let plain = dir.join(file_name);
    if file_name != MESSAGES_FILE && file_name != WEATHER_FILE && !plain.exists() {
        return plain;
    }
    let path = Path::new(file_name);
    let stem = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| file_name.to_string());
    let extension = path
        .extension()
        .map(|ext| format!(".{}", ext.to_string_lossy()))
        .unwrap_or_default();
    let mut candidate = dir.join(format!("{stem}-{stamp}{extension}"));
    let mut counter = 1;
    while candidate.exists() {
        counter += 1;
        candidate = dir.join(format!("{stem}-{stamp}-{counter}{extension}"));
    }
    candidate
}

/// Copy files dropped on the pet into the inbox. Folders, oversized files and
/// unreadable paths are counted as skipped rather than failing the drop.
#[tauri::command]
pub fn karina_inbox_drop(app: AppHandle, paths: Vec<String>) -> Result<Value, String> {
    let dir = inbox_dir(&app)?;
    fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    let stamp = stamp();
    let mut names: Vec<String> = Vec::new();
    let mut skipped = 0usize;
    for path in &paths {
        if names.len() >= MAX_FILES_PER_DROP {
            skipped += 1;
            continue;
        }
        let source = Path::new(path);
        let copyable = fs::metadata(source)
            .map(|meta| meta.is_file() && meta.len() <= MAX_FILE_BYTES)
            .unwrap_or(false);
        let Some(file_name) = source.file_name().map(|name| name.to_string_lossy().into_owned())
        else {
            skipped += 1;
            continue;
        };
        if !copyable {
            skipped += 1;
            continue;
        }
        let destination = unique_destination(&dir, &file_name, stamp);
        match fs::copy(source, &destination) {
            Ok(_) => names.push(
                destination
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or(file_name),
            ),
            Err(error) => {
                crate::logfile::warn(format!("a dropped file could not reach the inbox: {error}"));
                skipped += 1;
            }
        }
    }
    Ok(json!({ "copied": names.len(), "skipped": skipped, "names": names }))
}

/// Parse the message file's contents into `{ id, text }` entries. Anything
/// malformed — not JSON, not an array, entries without text — is dropped
/// silently: a broken file must never take the pet down or nag the user.
fn parse_messages(raw: &str) -> Vec<Value> {
    let Ok(parsed) = serde_json::from_str::<Value>(raw) else {
        return Vec::new();
    };
    let items = match parsed {
        Value::Array(items) => items,
        // Tolerate a single message object written without the array.
        object @ Value::Object(_) => vec![object],
        _ => return Vec::new(),
    };
    items
        .iter()
        .filter_map(|item| {
            let text = item.get("text")?.as_str()?.trim();
            if text.is_empty() {
                return None;
            }
            let id = match item.get("id") {
                Some(Value::String(id)) if !id.is_empty() => id.clone(),
                Some(Value::Number(number)) => number.to_string(),
                _ => text.chars().take(64).collect(),
            };
            let text: String = text.chars().take(MAX_MESSAGE_CHARS).collect();
            let mut message = json!({ "id": id, "text": text });
            // Optional presentation flags Karina can set per message:
            // peek = peek over the bottom edge first, sign = hold it up as
            // a sign, cheer = hearts/stars, outfit = switch outfit poses.
            for key in ["peek", "sign", "cheer"] {
                if item.get(key).and_then(Value::as_bool) == Some(true) {
                    message[key] = json!(true);
                }
            }
            if let Some(outfit) = item
                .get("outfit")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|outfit| {
                    !outfit.is_empty()
                        && outfit.len() <= 32
                        && outfit.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
                })
            {
                message["outfit"] = json!(outfit);
            }
            Some(message)
        })
        .take(MAX_MESSAGES)
        .collect()
}

/// Take the messages Karina left in the inbox, consuming the file so each one
/// is announced exactly once. The file is renamed aside before it is read, so
/// a message written while this poll runs lands in a fresh `messages.json`
/// instead of being deleted unread. A missing or malformed file answers with
/// an empty list.
#[tauri::command]
pub fn karina_messages_poll(app: AppHandle) -> Vec<Value> {
    let Ok(dir) = inbox_dir(&app) else {
        return Vec::new();
    };
    let source = dir.join(MESSAGES_FILE);
    let claimed = dir.join(format!("messages.consumed-{}.json", stamp()));
    if fs::rename(&source, &claimed).is_err() {
        // No file (the usual case), or it vanished under us: nothing to say.
        return Vec::new();
    }
    let messages = fs::read_to_string(&claimed)
        .map(|raw| parse_messages(&raw))
        .unwrap_or_default();
    let _ = fs::remove_file(&claimed);
    messages
}

// ============================================================================
// Weather — Karina writes Changsha's weather to `weather.json` in the inbox
// (`{"condition":"rain|snow|wind|thunder|sunny|cloudy","temp_c":n,
// "updated_at":"ISO"}`); the pet reads it when a weather moment starts and
// plays a little cloud over her head. A missing, malformed or stale (>6 h)
// file falls back to a gentle seasonal guess. Never an error: weather is
// decoration, and decoration must not nag.
// ============================================================================

const WEATHER_CONDITIONS: [&str; 6] = ["rain", "snow", "wind", "thunder", "sunny", "cloudy"];

/// Days since the Unix epoch for a civil date (Howard Hinnant's algorithm),
/// so an ISO timestamp can be aged without a date crate.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Epoch seconds for `YYYY-MM-DDTHH:MM:SS` with an optional `Z` or `±HH:MM`
/// offset (a missing offset reads as UTC). Anything else is None.
fn parse_iso_epoch(raw: &str) -> Option<i64> {
    let raw = raw.trim();
    let bytes = raw.as_bytes();
    if bytes.len() < 19 {
        return None;
    }
    let num = |from: usize, to: usize| raw.get(from..to)?.parse::<i64>().ok();
    let (year, month, day) = (num(0, 4)?, num(5, 7)?, num(8, 10)?);
    let (hour, minute, second) = (num(11, 13)?, num(14, 16)?, num(17, 19)?);
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    let mut epoch =
        days_from_civil(year, month, day) * 86_400 + hour * 3600 + minute * 60 + second;
    let rest = raw.get(19..).unwrap_or("");
    // Fractional seconds ride along in some writers; skip them.
    let rest = if let Some(frac) = rest.strip_prefix('.') {
        let digits = frac.chars().take_while(|c| c.is_ascii_digit()).count();
        &frac[digits..]
    } else {
        rest
    };
    if rest.is_empty() || rest == "Z" || rest == "z" {
        return Some(epoch);
    }
    let sign = match rest.chars().next() {
        Some('+') => 1,
        Some('-') => -1,
        _ => return None,
    };
    let offset = rest.get(1..)?;
    let (oh, om) = offset.split_once(':').unwrap_or((offset, "0"));
    epoch -= sign * (oh.parse::<i64>().ok()? * 3600 + om.parse::<i64>().ok()? * 60);
    Some(epoch)
}

/// Validate the weather file's contents against `now` (epoch seconds).
/// Returns the condition/temp only when fresh; junk and stale files are None.
fn parse_weather(raw: &str, now: i64) -> Option<Value> {
    let parsed: Value = serde_json::from_str(raw).ok()?;
    let condition = parsed.get("condition")?.as_str()?.trim().to_lowercase();
    if !WEATHER_CONDITIONS.contains(&condition.as_str()) {
        return None;
    }
    let updated = parse_iso_epoch(parsed.get("updated_at")?.as_str()?)?;
    let age = now - updated;
    if !(-3600..=WEATHER_MAX_AGE_SECS).contains(&age) {
        return None;
    }
    let temp = parsed.get("temp_c").and_then(Value::as_f64);
    Some(json!({ "condition": condition, "temp_c": temp, "source": "file" }))
}

/// A gentle guess when no fresh weather file exists: snow/cloudy in winter,
/// sunny/cloudy the rest of the year, alternating by day so it varies a
/// little without ever pretending to be a forecast. Month is read in
/// China time (UTC+8), where Yunny is.
fn seasonal_weather(now: i64) -> Value {
    let local = now + 8 * 3600;
    let days = local.div_euclid(86_400);
    // Civil-from-days (Hinnant), only the month is needed.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let winter = matches!(month, 12 | 1 | 2);
    let condition = match (winter, days.rem_euclid(2) == 0) {
        (true, true) => "snow",
        (true, false) => "cloudy",
        (false, true) => "sunny",
        (false, false) => "cloudy",
    };
    json!({ "condition": condition, "temp_c": null, "source": "season" })
}

/// The weather for the next weather moment: Karina's fresh file when there
/// is one, the seasonal guess otherwise.
#[tauri::command]
pub fn karina_weather(app: AppHandle) -> Value {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0);
    if let Ok(dir) = inbox_dir(&app) {
        if let Ok(raw) = fs::read_to_string(dir.join(WEATHER_FILE)) {
            if let Some(weather) = parse_weather(&raw, now) {
                return weather;
            }
        }
    }
    seasonal_weather(now)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_free_name_is_kept_and_a_taken_one_gets_a_timestamp() {
        let dir = std::env::temp_dir().join(format!("booloo-karina-inbox-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        assert_eq!(unique_destination(&dir, "报告.pdf", 42), dir.join("报告.pdf"));
        fs::write(dir.join("报告.pdf"), b"x").unwrap();
        assert_eq!(
            unique_destination(&dir, "报告.pdf", 42),
            dir.join("报告-42.pdf")
        );
        // The message file's name is reserved even when it does not exist yet.
        assert_eq!(
            unique_destination(&dir, "messages.json", 42),
            dir.join("messages-42.json")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn messages_parse_and_junk_is_dropped() {
        let messages = parse_messages(
            r#"[{"id":"a","text":"aespa 出新视频啦"},{"text":"没有 id 也行"},{"id":"b"},42,"x"]"#,
        );
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0]["id"], "a");
        assert_eq!(messages[1]["text"], "没有 id 也行");

        assert!(parse_messages("not json").is_empty());
        assert!(parse_messages("").is_empty());
        assert!(parse_messages("[]").is_empty());
        // A lone object is read as one message.
        assert_eq!(parse_messages(r#"{"id":"x","text":"hi"}"#).len(), 1);
        // Presentation flags ride along; junk values are dropped.
        let flagged = parse_messages(
            r#"[{"id":"p","text":"上课啦","peek":true,"sign":true,"cheer":true,"outfit":"scarf"},
                {"id":"q","text":"x","peek":"yes","outfit":"../evil"}]"#,
        );
        assert_eq!(flagged[0]["peek"], true);
        assert_eq!(flagged[0]["sign"], true);
        assert_eq!(flagged[0]["cheer"], true);
        assert_eq!(flagged[0]["outfit"], "scarf");
        assert!(flagged[1].get("peek").is_none());
        assert!(flagged[1].get("outfit").is_none());
    }

    #[test]
    fn weather_parses_fresh_and_rejects_stale_or_junk() {
        // 2026-12-30T20:00:00+08:00 == 2026-12-30T12:00:00Z.
        let now = parse_iso_epoch("2026-12-30T12:00:00Z").unwrap();
        let fresh = parse_weather(
            r#"{"condition":"rain","temp_c":8.5,"updated_at":"2026-12-30T19:30:00+08:00"}"#,
            now,
        )
        .unwrap();
        assert_eq!(fresh["condition"], "rain");
        assert_eq!(fresh["temp_c"], 8.5);
        assert_eq!(fresh["source"], "file");
        // Seven hours old: stale.
        assert!(parse_weather(
            r#"{"condition":"rain","updated_at":"2026-12-30T05:00:00Z"}"#,
            now,
        )
        .is_none());
        // Unknown condition / junk / missing timestamp.
        assert!(parse_weather(
            r#"{"condition":"hail","updated_at":"2026-12-30T12:00:00Z"}"#,
            now,
        )
        .is_none());
        assert!(parse_weather("not json", now).is_none());
        assert!(parse_weather(r#"{"condition":"rain"}"#, now).is_none());
        // The seasonal guess is always a known condition.
        let guess = seasonal_weather(now);
        assert!(WEATHER_CONDITIONS.contains(&guess["condition"].as_str().unwrap()));
        assert_eq!(guess["source"], "season");
    }
}


// ============================================================================
// Typing-rate cheer + idle check (Windows only).
//
// Privacy, plainly: this thread polls GetAsyncKeyState for a fixed set of
// typing keys and keeps ONLY a rolling count of key-down transitions in
// memory. Which keys were pressed is never recorded, stored, logged or
// sent anywhere — the count is the whole signal, and it is discarded as
// the window slides. Sustained fast typing earns an occasional cheer
// (at most once per ten minutes) via a `typing-cheer` event.
//
// The same thread watches GetLastInputInfo: half an hour without mouse or
// keyboard earns one `idle-check` ("still there?"), never late at night,
// and the timer re-arms only after the user is active again.
// ============================================================================

pub fn spawn_activity_watch(app: &AppHandle) {
    #[cfg(target_os = "windows")]
    {
        let handle = app.clone();
        std::thread::spawn(move || activity_watch(&handle));
    }
    #[cfg(not(target_os = "windows"))]
    let _ = app;
}

#[cfg(target_os = "windows")]
mod activity_win32 {
    #[repr(C)]
    pub struct LastInputInfo {
        pub cb_size: u32,
        pub time: u32,
    }

    #[link(name = "kernel32")]
    extern "system" {
        pub fn GlobalLock(handle: *mut std::ffi::c_void) -> *mut std::ffi::c_void;
        pub fn GlobalUnlock(handle: *mut std::ffi::c_void) -> i32;
    }

    #[link(name = "user32")]
    extern "system" {
        pub fn GetAsyncKeyState(vkey: i32) -> i16;
        pub fn GetLastInputInfo(info: *mut LastInputInfo) -> i32;
        pub fn GetTickCount() -> u32;
        pub fn GetClipboardSequenceNumber() -> u32;
        pub fn OpenClipboard(hwnd: *mut std::ffi::c_void) -> i32;
        pub fn CloseClipboard() -> i32;
        pub fn GetClipboardData(format: u32) -> *mut std::ffi::c_void;
        pub fn lstrlenW(text: *const u16) -> i32;
    }
}

/// Keys that count as typing: letters, digits, space, enter, backspace and
/// the OEM punctuation block. Modifiers and mouse buttons do not count.
#[cfg(target_os = "windows")]
fn is_typing_key(vkey: i32) -> bool {
    matches!(vkey, 0x08 | 0x0D | 0x20 | 0x30..=0x39 | 0x41..=0x5A | 0xBA..=0xDE)
}

#[cfg(target_os = "windows")]
fn activity_watch(app: &AppHandle) {
    use activity_win32::*;
    use std::collections::VecDeque;
    use std::time::{Duration, Instant};

    let mut was_down = [false; 256];
    // Timestamps of recent key-downs; only the length of this queue is ever
    // read, and entries older than the window are dropped.
    let mut key_times: VecDeque<Instant> = VecDeque::new();
    let mut last_cheer: Option<Instant> = None;
    let mut idle_asked = false;
    let mut was_long_idle = false;
    let mut clipboard_seq = unsafe { GetClipboardSequenceNumber() };
    let mut last_clipboard_prompt: Option<Instant> = None;
    let mut tick = 0u64;

    loop {
        std::thread::sleep(Duration::from_millis(50));
        tick += 1;
        let now = Instant::now();

        // SAFETY: plain Win32 queries with no pointers but the out-param
        // below, which outlives the call.
        for vkey in 0..256i32 {
            if !is_typing_key(vkey) {
                continue;
            }
            let down = unsafe { GetAsyncKeyState(vkey) } < 0;
            if down && !was_down[vkey as usize] {
                key_times.push_back(now);
            }
            was_down[vkey as usize] = down;
        }
        while key_times
            .front()
            .map(|at| now.duration_since(*at) > Duration::from_secs(30))
            .unwrap_or(false)
        {
            key_times.pop_front();
        }
        // ~180 keys/min sustained over the last half minute.
        if key_times.len() >= 90
            && last_cheer
                .map(|at| now.duration_since(at) >= Duration::from_secs(600))
                .unwrap_or(true)
        {
            last_cheer = Some(now);
            key_times.clear();
            let _ = app.emit_to("pet", "typing-cheer", ());
        }

        // Idle check once a second is plenty.
        if tick % 20 != 0 {
            continue;
        }
        let mut info = LastInputInfo {
            cb_size: std::mem::size_of::<LastInputInfo>() as u32,
            time: 0,
        };
        if unsafe { GetLastInputInfo(&mut info) } == 0 {
            continue;
        }
        let idle_ms = unsafe { GetTickCount() }.wrapping_sub(info.time);
        if idle_ms >= 4 * 60 * 60_000 {
            was_long_idle = true;
        }
        if idle_ms < 60_000 {
            idle_asked = false;
            if was_long_idle {
                was_long_idle = false;
                let _ = app.emit_to("pet", "wake-greeting", ());
            }
        } else if idle_ms >= 30 * 60_000 && !idle_asked {
            // Never ask late at night: 23:30-07:00 she lets him be.
            let minutes = local_minutes();
            if (7 * 60..23 * 60 + 30).contains(&minutes) {
                idle_asked = true;
                let _ = app.emit_to("pet", "idle-check", ());
            }
        }

        // A fresh copy of a long text earns one offer to summarize it.
        let seq = unsafe { GetClipboardSequenceNumber() };
        if seq != clipboard_seq {
            clipboard_seq = seq;
            let cooled = last_clipboard_prompt
                .map(|at| now.duration_since(at) >= Duration::from_secs(300))
                .unwrap_or(true);
            if cooled && clipboard_text_len().map(|len| len > 500).unwrap_or(false) {
                last_clipboard_prompt = Some(now);
                let _ = app.emit_to("pet", "clipboard-long", ());
            }
        }
    }
}

/// Length of the clipboard's unicode text in characters, or None.
///
/// Privacy, plainly: the text itself is never copied, stored, logged or
/// sent. The pointer is locked only long enough for lstrlenW to count it,
/// then unlocked and forgotten — the count is the whole signal.
#[cfg(target_os = "windows")]
fn clipboard_text_len() -> Option<usize> {
    use activity_win32::*;
    const CF_UNICODETEXT: u32 = 13;
    // SAFETY: standard clipboard dance; the handle is unlocked and the
    // clipboard closed on every path, and nothing is read beyond the
    // terminating null lstrlenW stops at.
    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return None;
        }
        let handle = GetClipboardData(CF_UNICODETEXT);
        let len = if handle.is_null() {
            None
        } else {
            let ptr = GlobalLock(handle) as *const u16;
            if ptr.is_null() {
                None
            } else {
                let len = lstrlenW(ptr);
                GlobalUnlock(handle);
                if len > 0 { Some(len as usize) } else { None }
            }
        };
        CloseClipboard();
        len
    }
}

/// Local wall-clock minutes since midnight, via the C runtime the process
/// already links (no new crates for one clock read).
#[cfg(target_os = "windows")]
fn local_minutes() -> i32 {
    #[repr(C)]
    struct Tm {
        tm_sec: i32,
        tm_min: i32,
        tm_hour: i32,
        tm_mday: i32,
        tm_mon: i32,
        tm_year: i32,
        tm_wday: i32,
        tm_yday: i32,
        tm_isdst: i32,
    }
    // The unsuffixed `time` / `localtime_s` are static-inline wrappers in
    // the CRT headers, not linkable symbols; the 64-bit forms are the real
    // UCRT exports (time_t is __time64_t on x64 Windows).
    extern "C" {
        fn _time64(timer: *mut i64) -> i64;
        fn _localtime64_s(tm: *mut Tm, timer: *const i64) -> i32;
    }
    // SAFETY: both calls take plain out-parameters that outlive them.
    unsafe {
        let mut now: i64 = 0;
        _time64(&mut now);
        let mut tm = Tm {
            tm_sec: 0,
            tm_min: 0,
            tm_hour: 0,
            tm_mday: 0,
            tm_mon: 0,
            tm_year: 0,
            tm_wday: 0,
            tm_yday: 0,
            tm_isdst: 0,
        };
        if _localtime64_s(&mut tm, &now) != 0 {
            return 12 * 60;
        }
        tm.tm_hour * 60 + tm.tm_min
    }
}
