// ============================================================================
// Karina's inbox — the hand-off between the pet and Muse.
//
// Dropping a file on the pet copies it into `Documents/Karina收件箱/`, where
// Karina picks it up; messages Karina leaves in that folder's `messages.json`
// (a JSON array of `{ id, text }`) are announced by the pet once and consumed.
// The folder is the whole protocol: no network, no credentials, and the user
// can see exactly what changed hands.
// ============================================================================

use crate::config::ConfigState;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter, Manager};

/// The inbox folder in Documents (kept off the desktop at Yunny's request).
const INBOX_DIR: &str = "Karina收件箱";
/// The message file Karina writes into the inbox.
const MESSAGES_FILE: &str = "messages.json";
/// The weather file Karina refreshes in the inbox (Changsha, Yunny's city).
const WEATHER_FILE: &str = "weather.json";
/// A batch of contextual lines Karina writes a few times a day; the pet
/// draws from it locally instead of asking per pat (token-cheap).
const SMART_LINES_FILE: &str = "smart-lines.json";
/// Weather older than this is stale and the seasonal guess takes over.
const WEATHER_MAX_AGE_SECS: i64 = 6 * 60 * 60;
/// One dropped file may be at most this large; bigger is skipped, not copied.
const MAX_FILE_BYTES: u64 = 100 * 1024 * 1024;
/// One drop may hand over at most this many files.
const MAX_FILES_PER_DROP: usize = 50;
/// One drop may hand over at most this many bytes in total (C10), so fifty
/// 100 MB files cannot fill the disk through the pet.
const MAX_TOTAL_BYTES: u64 = 500 * 1024 * 1024;
/// One poll announces at most this many messages; the rest stay queued.
const MAX_MESSAGES: usize = 20;
/// A single message is a bubble, not a document.
const MAX_MESSAGE_CHARS: usize = 500;
/// Event emitted to the pet window when an async inbox copy finishes (C10).
/// Payload is the same `{ copied, skipped, names }` shape the command used
/// to return synchronously; the command itself now returns immediately with
/// `{ copied: 0, skipped: 0, names: [], pending: true }`.
const INBOX_DONE_EVENT: &str = "karina-inbox-done";

fn inbox_dir(app: &AppHandle) -> Result<PathBuf, String> {
    let documents = app
        .path()
        .document_dir()
        .or_else(|_| app.path().home_dir().map(|home| home.join("Documents")))
        .map_err(|error| error.to_string())?;
    Ok(documents.join(INBOX_DIR))
}

fn stamp() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis())
        .unwrap_or(0)
}

/// Names the inbox protocol owns. Compared case-insensitively (C22): on
/// Windows `Messages.JSON` IS `messages.json`, so a dropped file with that
/// name in any casing must not land on the protocol file. The consumed /
/// quarantined / in-flight-temp prefixes are reserved for the same reason.
fn is_reserved_name(file_name: &str) -> bool {
    let lower = file_name.to_ascii_lowercase();
    lower == MESSAGES_FILE
        || lower == WEATHER_FILE
        || lower == SMART_LINES_FILE
        || lower.starts_with("messages.consumed-")
        || lower.starts_with("messages.bad-")
        || lower.starts_with(".karina-inbox-")
}

/// Where a dropped file lands: its own name, or `name-<timestamp>.ext` when
/// that name is taken or reserved (see `is_reserved_name`).
fn unique_destination(dir: &Path, file_name: &str, stamp: u128) -> PathBuf {
    let plain = dir.join(file_name);
    if !is_reserved_name(file_name) && !plain.exists() {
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

/// Copy the drop into the inbox (worker body; see `karina_inbox_drop`).
/// Folders, oversized files and unreadable paths are counted as skipped
/// rather than failing the drop. Each file is copied to a temp name first
/// and only appears under its final name via hard-link/rename once complete
/// (C10), so Karina never picks up a half-copied file; a failed copy's
/// partial temp is removed.
fn copy_drop_files(dir: &Path, paths: &[String]) -> Value {
    copy_drop_files_with_limits(dir, paths, MAX_FILE_BYTES, MAX_TOTAL_BYTES, MAX_FILES_PER_DROP)
}

fn copy_drop_files_with_limits(
    dir: &Path,
    paths: &[String],
    max_file_bytes: u64,
    max_total_bytes: u64,
    max_files: usize,
) -> Value {
    static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);
    let stamp = stamp();
    let mut names: Vec<String> = Vec::new();
    let mut skipped = 0usize;
    let mut total_bytes: u64 = 0;
    // Destinations claimed by this drop, so two same-named sources in one
    // drop (or a name that appears mid-copy) cannot overwrite each other.
    let mut claimed: HashSet<PathBuf> = HashSet::new();
    for path in paths {
        if names.len() >= max_files {
            skipped += 1;
            continue;
        }
        let source = Path::new(path);
        let Some(file_name) = source.file_name().map(|name| name.to_string_lossy().into_owned())
        else {
            skipped += 1;
            continue;
        };
        let size = match fs::metadata(source) {
            Ok(meta) if meta.is_file() => meta.len(),
            _ => {
                skipped += 1;
                continue;
            }
        };
        if size > max_file_bytes || total_bytes.saturating_add(size) > max_total_bytes {
            skipped += 1;
            continue;
        }
        let unique = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let temp = dir.join(format!(".karina-inbox-{}-{unique}.tmp", std::process::id()));
        let copied = fs::copy(source, &temp);
        let complete = matches!(&copied, Ok(bytes) if *bytes == size && *bytes <= max_file_bytes);
        if !complete {
            if let Err(error) = &copied {
                crate::logfile::warn(format!("a dropped file could not reach the inbox: {error}"));
            }
            let _ = fs::remove_file(&temp);
            skipped += 1;
            continue;
        }
        // Publish atomically under a free name. Hard-linking fails rather
        // than overwriting when the name was taken in the meantime, so retry
        // with the next free name; filesystems without hard links fall back
        // to a rename guarded by an existence check.
        let mut published: Option<PathBuf> = None;
        for _ in 0..100 {
            let mut destination = unique_destination(dir, &file_name, stamp);
            let mut counter = 1;
            while claimed.contains(&destination) {
                counter += 1;
                let stem = destination
                    .file_stem()
                    .map(|stem| stem.to_string_lossy().into_owned())
                    .unwrap_or_else(|| file_name.clone());
                let extension = destination
                    .extension()
                    .map(|ext| format!(".{}", ext.to_string_lossy()))
                    .unwrap_or_default();
                destination = dir.join(format!("{stem}-{counter}{extension}"));
            }
            match fs::hard_link(&temp, &destination) {
                Ok(()) => {
                    let _ = fs::remove_file(&temp);
                    published = Some(destination);
                    break;
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(_) => {
                    if !destination.exists() && fs::rename(&temp, &destination).is_ok() {
                        published = Some(destination);
                    }
                    break;
                }
            }
        }
        match published {
            Some(destination) => {
                total_bytes = total_bytes.saturating_add(size);
                claimed.insert(destination.clone());
                names.push(
                    destination
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or(file_name),
                );
            }
            None => {
                let _ = fs::remove_file(&temp);
                skipped += 1;
            }
        }
    }
    json!({ "copied": names.len(), "skipped": skipped, "names": names })
}

/// Copy files dropped on the pet into the inbox, in the background (C10):
/// a 100 MB copy must not freeze the pet window. Returns immediately with
/// `pending: true`; completion (the bubble's cue) arrives as the
/// `karina-inbox-done` event carrying `{ copied, skipped, names }`.
/// `fileDropInboxEnabled` gates the transfer itself — `fileDropReactions`
/// only controls the bubble/reaction in the renderer.
#[tauri::command]
pub fn karina_inbox_drop(app: AppHandle, paths: Vec<String>) -> Result<Value, String> {
    let enabled = app
        .try_state::<ConfigState>()
        .map(|config| config.get_bool("fileDropInboxEnabled", true))
        .unwrap_or(true);
    if !enabled {
        return Ok(json!({
            "copied": 0, "skipped": paths.len(), "names": [],
            "pending": false, "disabled": true
        }));
    }
    let dir = inbox_dir(&app)?;
    fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    let handle = app.clone();
    std::thread::spawn(move || {
        let result = copy_drop_files(&dir, &paths);
        let _ = handle.emit_to("pet", INBOX_DONE_EVENT, result);
    });
    Ok(json!({ "copied": 0, "skipped": 0, "names": [], "pending": true }))
}

/// One parsed message plus its original JSON entry, kept so a remainder
/// over the per-poll cap can be rewritten verbatim for the next poll (B7).
struct ParsedMessage {
    message: Value,
    raw: Value,
}

/// FNV-1a over the text: a stable ingredient for synthesized ids.
fn text_hash(text: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Parse the message file's contents into `{ id, text }` entries.
/// `id_seed` (the file's mtime) distinguishes synthesized ids: a message
/// without an id gets `auto-<mtime>-<index>-<hash>`, so the same text sent
/// again in a later file is a new message, not a forever-duplicate (B7).
/// Malformed entries are dropped, but a file that is not JSON / not an
/// array-or-object at all is an Err, so the caller can quarantine it
/// instead of silently deleting Karina's words.
fn parse_messages(raw: &str, id_seed: u128) -> Result<Vec<ParsedMessage>, String> {
    let parsed: Value =
        serde_json::from_str(raw).map_err(|error| format!("not valid JSON: {error}"))?;
    let items = match parsed {
        Value::Array(items) => items,
        // Tolerate a single message object written without the array.
        object @ Value::Object(_) => vec![object],
        _ => return Err("not a JSON array of messages".to_string()),
    };
    Ok(items
        .iter()
        .enumerate()
        .filter_map(|(index, item)| {
            let text = item.get("text")?.as_str()?.trim();
            if text.is_empty() {
                return None;
            }
            let id = match item.get("id") {
                Some(Value::String(id)) if !id.is_empty() => id.clone(),
                Some(Value::Number(number)) => number.to_string(),
                _ => format!("auto-{id_seed}-{index}-{:x}", text_hash(text)),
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
            Some(ParsedMessage {
                message,
                raw: item.clone(),
            })
        })
        .collect())
}

/// A free `messages.<kind>-<stamp>.json` name in the inbox.
fn free_side_name(dir: &Path, kind: &str) -> PathBuf {
    let stamp = stamp();
    let mut candidate = dir.join(format!("messages.{kind}-{stamp}.json"));
    let mut counter = 1;
    while candidate.exists() {
        counter += 1;
        candidate = dir.join(format!("messages.{kind}-{stamp}-{counter}.json"));
    }
    candidate
}

/// Rewrite `messages.json` with the over-cap remainder, atomically (temp +
/// hard-link/rename), merging ahead of any fresh file Karina wrote while
/// this poll ran so neither batch is lost (B7).
fn write_remainder(dir: &Path, remainder: &[Value]) -> Result<(), String> {
    static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);
    let destination = dir.join(MESSAGES_FILE);
    let mut items: Vec<Value> = remainder.to_vec();
    for _ in 0..10 {
        let unique = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let temp = dir.join(format!(".karina-inbox-messages-{}-{unique}.tmp", std::process::id()));
        let raw = serde_json::to_string(&Value::Array(items.clone()))
            .map_err(|error| error.to_string())?;
        fs::write(&temp, raw).map_err(|error| error.to_string())?;
        if !destination.exists() {
            // Appear atomically without overwriting a file that just landed.
            match fs::hard_link(&temp, &destination) {
                Ok(()) => {
                    let _ = fs::remove_file(&temp);
                    return Ok(());
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    let _ = fs::remove_file(&temp);
                    continue;
                }
                Err(_) => {
                    // No hard links here: rename, still guarded by the
                    // existence check above.
                    let result = fs::rename(&temp, &destination).map_err(|e| e.to_string());
                    if result.is_err() {
                        let _ = fs::remove_file(&temp);
                    }
                    return result;
                }
            }
        }
        // A fresh messages.json arrived mid-poll: queue the remainder ahead
        // of it (it is older) and replace atomically. If the fresh file is
        // unparseable, leave it alone and fail — the caller keeps the
        // claimed file rather than losing either batch.
        let _ = fs::remove_file(&temp);
        let fresh_raw = fs::read_to_string(&destination).map_err(|e| e.to_string())?;
        let fresh: Value = serde_json::from_str(&fresh_raw)
            .map_err(|error| format!("fresh messages.json is not valid JSON: {error}"))?;
        let fresh_items = match fresh {
            Value::Array(items) => items,
            object @ Value::Object(_) => vec![object],
            _ => return Err("fresh messages.json is not a message array".to_string()),
        };
        items.extend(fresh_items);
        let unique = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let temp = dir.join(format!(".karina-inbox-messages-{}-{unique}.tmp", std::process::id()));
        let raw = serde_json::to_string(&Value::Array(items.clone()))
            .map_err(|error| error.to_string())?;
        fs::write(&temp, raw).map_err(|error| error.to_string())?;
        return fs::rename(&temp, &destination).map_err(|error| {
            let _ = fs::remove_file(&temp);
            error.to_string()
        });
    }
    Err("messages.json kept changing while queueing the remainder".to_string())
}

/// Take the messages Karina left in the inbox, consuming the file so each
/// one is announced exactly once. The file is renamed aside before it is
/// read, so a message written while this poll runs lands in a fresh
/// `messages.json` instead of being deleted unread. A malformed file is
/// quarantined as `messages.bad-<timestamp>.json`, never deleted (B7);
/// over-cap messages are rewritten for the next poll instead of dropped.
fn poll_messages_in(dir: &Path) -> Vec<Value> {
    let source = dir.join(MESSAGES_FILE);
    let claimed = free_side_name(dir, "consumed");
    if fs::rename(&source, &claimed).is_err() {
        // No file (the usual case), or it vanished under us: nothing to say.
        return Vec::new();
    }
    let quarantine = |claimed: &Path, why: &str| {
        let aside = free_side_name(dir, "bad");
        match fs::rename(claimed, &aside) {
            Ok(()) => crate::logfile::warn(format!(
                "messages.json {why}; quarantined as {}",
                aside.display()
            )),
            Err(error) => crate::logfile::error(format!(
                "messages.json {why} and could not be quarantined: {error}"
            )),
        }
    };
    let raw = match fs::read_to_string(&claimed) {
        Ok(raw) => raw,
        Err(error) => {
            quarantine(&claimed, &format!("could not be read ({error})"));
            return Vec::new();
        }
    };
    // Seed synthesized ids with the file's mtime (falling back to now), so
    // re-sending the same no-id text later mints a fresh id.
    let id_seed = fs::metadata(&claimed)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
        .map(|elapsed| elapsed.as_millis())
        .unwrap_or_else(stamp);
    let parsed = match parse_messages(&raw, id_seed) {
        Ok(parsed) => parsed,
        Err(why) => {
            quarantine(&claimed, &format!("could not be parsed ({why})"));
            return Vec::new();
        }
    };
    let (now, remainder) = if parsed.len() > MAX_MESSAGES {
        let mut iter = parsed.into_iter();
        let now: Vec<ParsedMessage> = iter.by_ref().take(MAX_MESSAGES).collect();
        (now, iter.collect::<Vec<_>>())
    } else {
        (parsed, Vec::new())
    };
    if !remainder.is_empty() {
        let raw_remainder: Vec<Value> = remainder.into_iter().map(|entry| entry.raw).collect();
        if let Err(error) = write_remainder(dir, &raw_remainder) {
            // Keep the claimed file (renamed aside, reserved name) rather
            // than losing the remainder; it can be recovered by hand.
            crate::logfile::error(format!(
                "could not queue {} leftover messages ({error}); kept in {}",
                raw_remainder.len(),
                claimed.display()
            ));
            return now.into_iter().map(|entry| entry.message).collect();
        }
    }
    let _ = fs::remove_file(&claimed);
    now.into_iter().map(|entry| entry.message).collect()
}

#[tauri::command]
pub fn karina_messages_poll(app: AppHandle) -> Vec<Value> {
    let Ok(dir) = inbox_dir(&app) else {
        return Vec::new();
    };
    poll_messages_in(&dir)
}

// ============================================================================
// Smart lines — Karina writes a batch of contextual lines (his day, his
// songs) to `smart-lines.json` a few times a day; the pet draws from the
// batch locally, proactively every few minutes and on pats, instead of
// asking per gesture. Format:
// `{generated_at, lines:[{text, kind, hours?}]}` with kind one of
// proactive|pet|double|longpress|any and optional hours [start, end).
// A missing, malformed or stale (>48 h) batch reads as no lines at all:
// the fixed pool takes over and nothing ever errors at Yunny.
// ============================================================================

const SMART_LINE_KINDS: [&str; 5] = ["proactive", "pet", "double", "longpress", "any"];
/// A batch older than this is about a day that is over.
const SMART_LINES_MAX_AGE_SECS: i64 = 48 * 60 * 60;
/// One batch is a day or two of chatter, not a novel.
const MAX_SMART_LINES: usize = 200;
/// Bubble-sized: longer lines are truncated pet-side as well.
const MAX_SMART_LINE_CHARS: usize = 60;

/// Validate a smart-lines batch against `now` (epoch seconds). Returns
/// `{generated_at, lines}` with only well-formed lines, or an empty batch
/// for junk / stale input.
fn parse_smart_lines(raw: &str, now: i64) -> Value {
    let empty = json!({ "generated_at": null, "lines": [] });
    let Ok(parsed) = serde_json::from_str::<Value>(raw) else {
        return empty;
    };
    let Some(generated_at) = parsed.get("generated_at").and_then(Value::as_str) else {
        return empty;
    };
    let Some(generated) = parse_iso_epoch(generated_at) else {
        return empty;
    };
    let age = now - generated;
    if !(-3600..=SMART_LINES_MAX_AGE_SECS).contains(&age) {
        return empty;
    }
    let Some(items) = parsed.get("lines").and_then(Value::as_array) else {
        return empty;
    };
    let lines: Vec<Value> = items
        .iter()
        .filter_map(|item| {
            let text = item.get("text")?.as_str()?.trim();
            if text.is_empty() {
                return None;
            }
            let kind = item
                .get("kind")
                .and_then(Value::as_str)
                .filter(|kind| SMART_LINE_KINDS.contains(kind))
                .unwrap_or("any");
            let text: String = text.chars().take(MAX_SMART_LINE_CHARS).collect();
            let mut line = json!({ "text": text, "kind": kind });
            if let Some(hours) = item.get("hours").and_then(Value::as_array) {
                let bounds: Vec<u64> = hours.iter().filter_map(Value::as_u64).collect();
                if bounds.len() == 2 && bounds[0] < bounds[1] && bounds[1] <= 24 {
                    line["hours"] = json!([bounds[0], bounds[1]]);
                }
            }
            Some(line)
        })
        .take(MAX_SMART_LINES)
        .collect();
    json!({ "generated_at": generated_at, "lines": lines })
}

/// The current smart-lines batch, or an empty one. Never an error.
#[tauri::command]
pub fn karina_smart_lines(app: AppHandle) -> Value {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0);
    if let Ok(dir) = inbox_dir(&app) {
        if let Ok(raw) = fs::read_to_string(dir.join(SMART_LINES_FILE)) {
            return parse_smart_lines(&raw, now);
        }
    }
    json!({ "generated_at": null, "lines": [] })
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

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("booloo-karina-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_free_name_is_kept_and_a_taken_one_gets_a_timestamp() {
        let dir = temp_dir("inbox");
        assert_eq!(unique_destination(&dir, "报告.pdf", 42), dir.join("报告.pdf"));
        fs::write(dir.join("报告.pdf"), b"x").unwrap();
        assert_eq!(
            unique_destination(&dir, "报告.pdf", 42),
            dir.join("报告-42.pdf")
        );
        // Reserved names are reserved in any casing (C22), even when the
        // protocol file does not exist yet.
        for reserved in [
            "messages.json", "Messages.JSON", "WEATHER.json", "Weather.Json",
            "smart-lines.json", "Smart-Lines.JSON", "SMART-LINES.json",
        ] {
            assert!(is_reserved_name(reserved), "{reserved} is reserved");
            assert_ne!(
                unique_destination(&dir, reserved, 42),
                dir.join(reserved),
                "{reserved} must be renamed aside"
            );
        }
        assert!(!is_reserved_name("messages2.json"));
        assert!(!is_reserved_name("weather.png"));
        assert!(!is_reserved_name("smart-lines2.json"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn messages_parse_and_junk_entries_are_dropped() {
        let messages = parse_messages(
            r#"[{"id":"a","text":"aespa 出新视频啦"},{"text":"没有 id 也行"},{"id":"b"},42,"x"]"#,
            1000,
        )
        .unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].message["id"], "a");
        assert_eq!(messages[1].message["text"], "没有 id 也行");
        // No-id ids are seeded by file mtime: the same text in a later file
        // is a new message, not a forever-duplicate (B7).
        let again = parse_messages(r#"[{"text":"没有 id 也行"}]"#, 2000).unwrap();
        assert_ne!(messages[1].message["id"], again[0].message["id"]);
        assert!(messages[1].message["id"]
            .as_str()
            .unwrap()
            .starts_with("auto-1000-1-"));

        // Whole-file junk is an error (quarantined by the caller), while an
        // empty array is simply no messages.
        assert!(parse_messages("not json", 1).is_err());
        assert!(parse_messages("", 1).is_err());
        assert!(parse_messages("42", 1).is_err());
        assert!(parse_messages("[]", 1).unwrap().is_empty());
        // A lone object is read as one message.
        assert_eq!(parse_messages(r#"{"id":"x","text":"hi"}"#, 1).unwrap().len(), 1);
        // Presentation flags ride along; junk values are dropped.
        let flagged = parse_messages(
            r#"[{"id":"p","text":"上课啦","peek":true,"sign":true,"cheer":true,"outfit":"scarf"},
                {"id":"q","text":"x","peek":"yes","outfit":"../evil"}]"#,
            1,
        )
        .unwrap();
        assert_eq!(flagged[0].message["peek"], true);
        assert_eq!(flagged[0].message["sign"], true);
        assert_eq!(flagged[0].message["cheer"], true);
        assert_eq!(flagged[0].message["outfit"], "scarf");
        assert!(flagged[1].message.get("peek").is_none());
        assert!(flagged[1].message.get("outfit").is_none());
    }

    /// B7: a malformed messages.json is quarantined with its bytes intact,
    /// and an over-cap batch keeps its remainder for the next poll.
    #[test]
    fn poll_quarantines_junk_and_queues_the_remainder() {
        let dir = temp_dir("poll");
        fs::write(dir.join(MESSAGES_FILE), "{ broken").unwrap();
        assert!(poll_messages_in(&dir).is_empty());
        assert!(!dir.join(MESSAGES_FILE).exists());
        let quarantined: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("messages.bad-")
            })
            .collect();
        assert_eq!(quarantined.len(), 1);
        assert_eq!(fs::read_to_string(quarantined[0].path()).unwrap(), "{ broken");

        let batch: Vec<Value> = (0..25)
            .map(|i| json!({ "id": format!("m{i}"), "text": format!("消息{i}") }))
            .collect();
        fs::write(
            dir.join(MESSAGES_FILE),
            serde_json::to_string(&batch).unwrap(),
        )
        .unwrap();
        let first = poll_messages_in(&dir);
        assert_eq!(first.len(), MAX_MESSAGES);
        assert_eq!(first[0]["id"], "m0");
        // The remaining five were rewritten, not dropped.
        let second = poll_messages_in(&dir);
        assert_eq!(second.len(), 5);
        assert_eq!(second[0]["id"], "m20");
        assert_eq!(second[4]["id"], "m24");
        assert!(poll_messages_in(&dir).is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    /// C10: copies land complete under final names, same-named sources do
    /// not overwrite each other, reserved names are renamed aside, and the
    /// per-file / total / count caps skip instead of copying.
    #[test]
    fn inbox_copy_is_atomic_capped_and_never_overwrites() {
        let dir = temp_dir("copy");
        let source_dir = temp_dir("copy-src");
        let a = source_dir.join("报告.pdf");
        fs::write(&a, b"aaaa").unwrap();
        let other = temp_dir("copy-src2");
        let b = other.join("报告.pdf");
        fs::write(&b, b"bbbbbb").unwrap();
        let reserved = source_dir.join("Messages.JSON");
        fs::write(&reserved, b"{}").unwrap();
        let paths = vec![
            a.display().to_string(),
            b.display().to_string(),
            reserved.display().to_string(),
            source_dir.display().to_string(), // a folder: skipped
        ];
        let result = copy_drop_files(&dir, &paths);
        assert_eq!(result["copied"], 3);
        assert_eq!(result["skipped"], 1);
        let names: Vec<&str> = result["names"]
            .as_array()
            .unwrap()
            .iter()
            .map(|name| name.as_str().unwrap())
            .collect();
        assert_eq!(names[0], "报告.pdf");
        assert_ne!(names[1], "报告.pdf", "second same-named file gets its own name");
        assert_ne!(names[2].to_lowercase(), "messages.json");
        assert_eq!(fs::read(dir.join(names[0])).unwrap(), b"aaaa");
        assert_eq!(fs::read(dir.join(names[1])).unwrap(), b"bbbbbb");
        // No temp partials left behind.
        assert!(fs::read_dir(&dir).unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".karina-inbox-")
        }));

        // Caps: per-file, then total across the drop.
        let capped = copy_drop_files_with_limits(
            &dir,
            &[a.display().to_string(), b.display().to_string()],
            5,
            100,
            50,
        );
        assert_eq!(capped["copied"], 1, "6-byte file over the 5-byte per-file cap");
        let total_capped = copy_drop_files_with_limits(
            &dir,
            &[a.display().to_string(), b.display().to_string()],
            100,
            9,
            50,
        );
        assert_eq!(total_capped["copied"], 1, "4 + 6 bytes over the 9-byte total cap");
        assert_eq!(total_capped["skipped"], 1);
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&source_dir);
        let _ = fs::remove_dir_all(&other);
    }

    /// Smart lines: a fresh batch parses with kinds/hours validated and
    /// text truncated; stale, future-dated and junk batches read empty.
    #[test]
    fn smart_lines_parse_fresh_and_reject_stale_or_junk() {
        let now = parse_iso_epoch("2026-12-31T19:00:00+08:00").unwrap();
        let long = "好".repeat(80);
        let raw = format!(
            r#"{{"generated_at":"2026-12-31T18:00:00+08:00","lines":[
                {{"text":"今天一起装了桌宠","kind":"proactive"}},
                {{"text":"摸头啦","kind":"pet","hours":[8,23]}},
                {{"text":"{long}","kind":"double"}},
                {{"text":"坏 kind 读作 any","kind":"shy"}},
                {{"text":"坏 hours 丢弃","kind":"any","hours":[23,8]}},
                {{"text":"  ","kind":"pet"}},
                {{"kind":"pet"}},
                42
            ]}}"#
        );
        let batch = parse_smart_lines(&raw, now);
        let lines = batch["lines"].as_array().unwrap();
        assert_eq!(lines.len(), 5);
        assert_eq!(lines[0]["kind"], "proactive");
        assert_eq!(lines[1]["hours"], json!([8, 23]));
        assert_eq!(lines[2]["text"].as_str().unwrap().chars().count(), 60);
        assert_eq!(lines[3]["kind"], "any");
        assert!(lines[4].get("hours").is_none());

        // 49 hours old: expired. Two hours in the future: not trusted.
        for generated_at in ["2026-12-29T18:00:00+08:00", "2026-12-31T21:00:00+08:00"] {
            let stale = format!(
                r#"{{"generated_at":"{generated_at}","lines":[{{"text":"旧话","kind":"any"}}]}}"#
            );
            assert!(
                parse_smart_lines(&stale, now)["lines"].as_array().unwrap().is_empty(),
                "{generated_at} must read empty"
            );
        }
        // Junk never errors, just reads empty.
        for junk in ["not json", "{}", r#"{"generated_at":"x","lines":[]}"#,
                     r#"{"generated_at":"2026-12-31T18:00:00+08:00"}"#] {
            assert!(parse_smart_lines(junk, now)["lines"].as_array().unwrap().is_empty());
        }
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
// and the timer re-arms only after the user is active again. Each of the
// three behaviours has its own config toggle (typingCheerEnabled /
// clipboardPromptEnabled / idleKnockEnabled), re-read every second.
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
    }
}

/// Keys that count as typing: letters, digits, space, enter, backspace and
/// the OEM punctuation block. Modifiers and mouse buttons do not count.
#[cfg(target_os = "windows")]
fn is_typing_key(vkey: i32) -> bool {
    matches!(vkey, 0x08 | 0x0D | 0x20 | 0x30..=0x39 | 0x41..=0x5A | 0xBA..=0xDE)
}

/// A boolean toggle from config, defaulting on (the shipped defaults).
#[cfg(target_os = "windows")]
fn config_enabled(app: &AppHandle, key: &str) -> bool {
    app.try_state::<ConfigState>()
        .map(|config| config.get_bool(key, true))
        .unwrap_or(true)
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
    // Last-input tick recorded when an idle knock was suppressed by night
    // hours (C24). If it is unchanged at 07:00 there has been no activity
    // since, so she must not knock on an empty room; the baseline resets
    // and only a fresh active-then-idle stretch can knock again.
    let mut night_suppressed_input: Option<u32> = None;
    let mut clipboard_seq = unsafe { GetClipboardSequenceNumber() };
    let mut last_clipboard_prompt: Option<Instant> = None;
    // A long copy made during the prompt cooldown is remembered, not
    // consumed (C24): once the cooldown ends it is re-checked (same
    // clipboard sequence, still long) and only then prompted.
    let mut pending_clipboard: Option<u32> = None;
    let mut tick = 0u64;
    // Toggles are re-read once a second, so flipping one in Settings takes
    // effect without a restart.
    let mut typing_enabled = config_enabled(app, "typingCheerEnabled");

    loop {
        std::thread::sleep(Duration::from_millis(50));
        tick += 1;
        let now = Instant::now();

        if typing_enabled {
            // SAFETY: plain Win32 queries with no pointers.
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
        }

        // Idle / clipboard checks once a second are plenty.
        if tick % 20 != 0 {
            continue;
        }
        typing_enabled = config_enabled(app, "typingCheerEnabled");
        if !typing_enabled {
            // Nothing is counted while off, and re-enabling must not cheer
            // for keys pressed before the toggle flipped.
            key_times.clear();
            was_down = [false; 256];
        }
        let idle_enabled = config_enabled(app, "idleKnockEnabled");
        let clipboard_enabled = config_enabled(app, "clipboardPromptEnabled");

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
            night_suppressed_input = None;
            if was_long_idle {
                was_long_idle = false;
                let _ = app.emit_to("pet", "wake-greeting", ());
            }
        } else if idle_ms >= 30 * 60_000 && !idle_asked {
            // Never ask late at night: 23:30-07:00 she lets him be.
            let minutes = local_minutes();
            if !(7 * 60..23 * 60 + 30).contains(&minutes) {
                // Remember the last-input tick at suppression time. (It is
                // refreshed while night lasts, but last input cannot change
                // without activity, which also clears this above.)
                night_suppressed_input = Some(info.time);
            } else if night_suppressed_input == Some(info.time) {
                // Morning, but no activity since the night suppression:
                // knocking now would be knocking on an empty room. Reset
                // the baseline — re-arm only after he is active again.
                night_suppressed_input = None;
                idle_asked = true;
            } else if idle_enabled {
                idle_asked = true;
                let _ = app.emit_to("pet", "idle-check", ());
            } else {
                // Toggled off: consume this idle stretch so re-enabling
                // does not knock immediately for an hours-old idle.
                idle_asked = true;
            }
        }

        // A fresh copy of a long text earns one offer to summarize it.
        let seq = unsafe { GetClipboardSequenceNumber() };
        if seq != clipboard_seq {
            clipboard_seq = seq;
            pending_clipboard = None;
            if clipboard_enabled && clipboard_is_long() == Some(true) {
                let cooled = last_clipboard_prompt
                    .map(|at| now.duration_since(at) >= Duration::from_secs(300))
                    .unwrap_or(true);
                if cooled {
                    last_clipboard_prompt = Some(now);
                    let _ = app.emit_to("pet", "clipboard-long", ());
                } else {
                    // Cooldown must not swallow the prompt (C24).
                    pending_clipboard = Some(seq);
                }
            }
        } else if let Some(pending_seq) = pending_clipboard {
            if !clipboard_enabled {
                pending_clipboard = None;
            } else if last_clipboard_prompt
                .map(|at| now.duration_since(at) >= Duration::from_secs(300))
                .unwrap_or(true)
            {
                // Cooldown over: re-check that the same long text is still
                // on the clipboard before prompting about it.
                if pending_seq == seq && clipboard_is_long() == Some(true) {
                    last_clipboard_prompt = Some(now);
                    let _ = app.emit_to("pet", "clipboard-long", ());
                }
                pending_clipboard = None;
            }
        }
    }
}

/// Whether the clipboard's unicode text is longer than 500 characters.
///
/// Privacy, plainly: the text itself is never copied, stored, logged or
/// sent. The scan is bounded (C24) — at most 501 UTF-16 units are ever
/// looked at, stopping at the terminating null or the threshold, whichever
/// comes first — so a huge clipboard is never walked end to end, and only
/// the yes/no answer leaves this function.
#[cfg(target_os = "windows")]
fn clipboard_is_long() -> Option<bool> {
    use activity_win32::*;
    const CF_UNICODETEXT: u32 = 13;
    const THRESHOLD: usize = 500;
    // SAFETY: standard clipboard dance; the handle is unlocked and the
    // clipboard closed on every path, and the scan reads at most
    // THRESHOLD + 1 units from the locked pointer.
    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return None;
        }
        let handle = GetClipboardData(CF_UNICODETEXT);
        let result = if handle.is_null() {
            None
        } else {
            let ptr = GlobalLock(handle) as *const u16;
            if ptr.is_null() {
                None
            } else {
                let mut len = 0usize;
                while len <= THRESHOLD && *ptr.add(len) != 0 {
                    len += 1;
                }
                GlobalUnlock(handle);
                Some(len > THRESHOLD)
            }
        };
        CloseClipboard();
        result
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
