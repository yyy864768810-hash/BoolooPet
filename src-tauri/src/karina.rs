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
use tauri::{AppHandle, Manager};

/// The inbox folder on the desktop.
const INBOX_DIR: &str = "Karina收件箱";
/// The message file Karina writes into the inbox.
const MESSAGES_FILE: &str = "messages.json";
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
    if file_name != MESSAGES_FILE && !plain.exists() {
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
            Some(json!({ "id": id, "text": text }))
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
    }
}
