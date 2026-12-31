// ============================================================================
// Config store — the Tauri counterpart of src/shared/config.ts.
//
// The config is kept as a JSON object rather than a mirrored Rust struct: the
// renderer already owns the schema (src/shared/types.ts), so treating it as a
// patchable document avoids two definitions drifting apart.
// ============================================================================

use serde_json::{json, Map, Value};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use tauri::{AppHandle, Manager};

pub struct ConfigState {
    path: PathBuf,
    value: Mutex<Value>,
}

/// Mirrors `interface AppConfig` in src/shared/types.ts.
///
/// Every key here has a reader — `npm run verify-surface` fails the build when one
/// does not, which is how the residue of the pre-lightweight features (the AI chat
/// panel, the theme switcher, the sound / weather / greeting switches, the photo
/// eye overlay, the update bookkeeping) was found and dropped.
pub fn defaults() -> Value {
    json!({
        "skin": "bulu",
        "currentPetId": "bulu",
        "animSpeed": 1,
        "opacity": 1,
        "autoLaunch": false,
        "customImageMode": "single",
        "customImagePath": "",
        "customImageRevision": 0,
        "cutoutTolerance": 25,
        // Trace the imported picture with a white silhouette. A cutout that is not
        // pixel-perfect reads as ragged on a busy desktop; the outline makes the
        // edge look deliberate. Off by default — Bulu needs no help.
        "customOutline": false,
        "locale": "zh",
        // The wardrobe's saved equipment: slot -> accessory id (see
        // src/shared/accessory-types.ts). Older config files simply do not have
        // it; `fill_missing` adds the empty object and the manager reads that as
        // "nothing equipped".
        "equippedAccessories": {},
        // Reserved with the equipment map above: the accessory system's anchor
        // overlay switch, read by the wardrobe when it lands (docs/accessory-system.md).
        "accessoryDebug": false,
        // Pet needs (0..100) read by behavior conditions. Older config files do
        // not have this key; the defaults below are a content pet.
        "petStats": { "mood": 70, "energy": 80, "hunger": 20 },
        "affinity": 0,
        "statsFirstSeen": "",
        "statsDays": [],
        "statsClicks": 0,
        "affinityHistory": [],
        // Achievement shelf: id -> local day earned, plus the lifetime counters
        // the event badges are measured against (see lite-achievements.ts). A
        // file written before the badges existed simply gets the empty shelf.
        "achievements": { "unlocked": {}, "counters": {} },
        "hourlyChime": true,
        "autoMove": true,
        // Sit on the foreground window's top edge (Windows only, perch.rs).
        // Off by default: it takes over the pet's position, which is a choice.
        "perchOnWindow": false,
        // Ground planes (window top / taskbar top) she can stroll on,
        // umbrella float-down when dropped over blank space, and how long
        // a drag must dwell at an edge before the snap preview arms.
        "groundStroll": true,
        "umbrellaLanding": true,
        "snapDwellMs": 1000,
        "outfit": "",
        // File-drop split (Karina fork): `fileDropReactions` controls only the
        // bubble/reaction she plays; `fileDropInboxEnabled` controls whether
        // the dropped files are actually copied into Karina's inbox.
        "fileDropReactions": true,
        "fileDropInboxEnabled": true,
        // Activity-watch cheers/prompts (karina.rs), each switchable on its own.
        // Karina's batch-written contextual lines (karina.rs
        // `smart-lines.json`); off means the fixed line pool only.
        "karinaSmartReply": true,
        "typingCheerEnabled": true,
        "clipboardPromptEnabled": true,
        "idleKnockEnabled": true,
        "standReminderEnabled": true,
        "standReminderMinutes": 5,
        // Health plan. The two new items start off: the standing reminder is
        // already on by default, and stacking two more timers on a fresh install
        // would turn the pet into a metronome. They are one click away in
        // Settings → 健康计划.
        "eyeRestEnabled": false,
        "eyeRestMinutes": 20,
        "waterEnabled": false,
        "waterMinutes": 45,
        // Per local-day counters: { "YYYY-MM-DD": { clicks, stand, eye, water } }.
        // Written by the pet window (batched, see `flushDailyStats`) and read by
        // the settings panel's click heatmap. Pruned to the last ~400 days.
        "dailyStats": {},
        // Reminders the user left for the pet: [{ id, text, at }], `at` being the
        // ms epoch to announce at. Small enough to live in this file, and it has
        // to survive a restart, so there is no separate store.
        "reminders": [],
        // Whether the pet reacts to CPU / memory / battery (src-tauri/src/load.rs).
        "loadAwareness": true,
        "petScale": 1,
        "stayOnOneDisplay": true,
        "snapToEdge": false,
        // This fork carries its own features; auto-updating would replace it
        // with the upstream build and lose them, so both start off. The
        // settings panel can still check manually.
        "updateAutoCheck": false,
        "updateAutoDownload": false,
        "updateChannel": "stable",
        // The update check is the one request that has to work from behind a
        // corporate proxy, so both knobs live here rather than in a UI nobody
        // opens: "" = use the OS proxy, otherwise "http://host:port".
        "updateProxy": "",
        // Comma / newline separated mirror endpoints (a latest.json or a release
        // page). Only tried when GitHub itself cannot answer.
        "updateMirror": "",
        // Optional PEM root for a mirror behind a private CA.
        "updateCaCert": ""
    })
}

/// Keys a patch must REPLACE rather than deep-merge.
///
/// `equippedAccessories` is a slot → accessory-id map. Taking a hat off removes
/// the `head` key, and a recursive merge would simply keep the old id — the hat
/// would come back on the next launch, and a config naming a deleted accessory
/// could never be cleaned up from the UI. Everything else keeps the documented
/// merge semantics (a patch touching one field must not wipe the rest).
const REPLACE_ON_PATCH: [&str; 1] = ["equippedAccessories"];

/// Keys this build never reads, dropped from a stored file on load.
///
/// They are the residue of features the lightweight rewrite did not carry over:
/// the AI chat panel and its saved provider profiles, the theme switcher, the
/// sound / weather / proactive-greeting switches, the photo-pet eye overlay, the
/// tunables that are constants now, and the update bookkeeping the Rust updater
/// keeps in memory. Anything needed again is re-added by `fill_missing`, so
/// carrying the old values costs only confusion — and `apiKey` is worse than that:
/// it is a plaintext API key in a file the user is invited to read.
const RETIRED_KEYS: [&str; 31] = [
    "aiEnabled",
    "apiKey",
    "apiBaseUrl",
    "model",
    "aiProviders",
    "aiProviderId",
    "chatMaxTokens",
    "chatTemperature",
    "chatVerbosity",
    "chatEmoji",
    "chatUsageDate",
    "chatUsageMessages",
    "chatUsageTokens",
    "soundEnabled",
    "theme",
    "animDebug",
    "actionAutoIdle",
    "actionDebug",
    "focusMode",
    "focusInterval",
    "statsChats",
    "greetEnabled",
    "weatherEnabled",
    "photoEyes",
    "sleepTimeoutSec",
    "wanderSpeed",
    "activityFrequency",
    "updateDeferredVersion",
    "updateDeferredAt",
    "updateNextAutoCheckAt",
    "updateAutoRetry",
];

/// Recursively merge `patch` into `base` (objects merge, everything else replaces).
fn deep_merge(base: &mut Value, patch: &Value) {
    match (base, patch) {
        (Value::Object(base_map), Value::Object(patch_map)) => {
            for (key, patch_value) in patch_map {
                if REPLACE_ON_PATCH.contains(&key.as_str()) {
                    base_map.insert(key.clone(), patch_value.clone());
                    continue;
                }
                deep_merge(base_map.entry(key.clone()).or_insert(Value::Null), patch_value);
            }
        }
        (base_slot, patch_value) => *base_slot = patch_value.clone(),
    }
}

/// Recursively copy in keys the stored config does not have yet.
///
/// This must NOT be `deep_merge`: merging the defaults with the overwrite semantics
/// used for patches resets every stored value back to its default on startup — which
/// is exactly what happened before (the chosen pet, size and locale were lost
/// on every relaunch).
fn fill_missing(base: &mut Value, defaults: &Value) {
    let (Value::Object(base_map), Value::Object(default_map)) = (base, defaults) else {
        return;
    };
    for (key, default_value) in default_map {
        match base_map.get_mut(key) {
            Some(existing) => fill_missing(existing, default_value),
            None => {
                base_map.insert(key.clone(), default_value.clone());
            }
        }
    }
}

/// One-time migration marker for the fork's update defaults (A1).
///
/// Installs carried over from upstream may still have `updateAutoCheck` /
/// `updateAutoDownload` set to true, which would let the upstream build
/// replace this fork and lose its features. The first load under this build
/// forces both off and stamps this marker; once the marker is present the
/// stored values are the user's own choice (settings can re-enable them)
/// and are respected. The marker is deliberately not in `defaults()`: it is
/// bookkeeping, not a setting, and the patch allowlist keeps the renderer
/// from clearing it.
const FORK_UPDATE_MIGRATION_KEY: &str = "forkUpdateMigration";
const FORK_UPDATE_MIGRATION_VERSION: u64 = 1;

fn migrate_fork_update_defaults(value: &mut Value) {
    let done = value
        .get(FORK_UPDATE_MIGRATION_KEY)
        .and_then(Value::as_u64)
        .map(|version| version >= FORK_UPDATE_MIGRATION_VERSION)
        .unwrap_or(false);
    if done {
        return;
    }
    value["updateAutoCheck"] = Value::Bool(false);
    value["updateAutoDownload"] = Value::Bool(false);
    value[FORK_UPDATE_MIGRATION_KEY] = json!(FORK_UPDATE_MIGRATION_VERSION);
}

fn stamp_millis() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis())
        .unwrap_or(0)
}

/// Why a config file could not be used as-is.
enum LoadFailure {
    Missing,
    /// Unparseable, not a JSON object, or unreadable for a reason other than
    /// absence. The file is quarantined, never overwritten in place.
    Corrupt(String),
}

fn read_config_object(path: &Path) -> Result<Value, LoadFailure> {
    match fs::read_to_string(path) {
        Ok(raw) => match serde_json::from_str::<Value>(&raw) {
            Ok(value @ Value::Object(_)) => Ok(value),
            Ok(_) => Err(LoadFailure::Corrupt("not a JSON object".to_string())),
            Err(error) => Err(LoadFailure::Corrupt(error.to_string())),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Err(LoadFailure::Missing),
        Err(error) => Err(LoadFailure::Corrupt(error.to_string())),
    }
}

/// Move a corrupt file aside as `<name>.bad-<timestamp>` so the bytes survive
/// for inspection and the next persist cannot silently overwrite them.
fn quarantine(path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?.to_string_lossy().into_owned();
    let stamp = stamp_millis();
    let mut candidate = path.with_file_name(format!("{name}.bad-{stamp}"));
    let mut counter = 1;
    while candidate.exists() {
        counter += 1;
        candidate = path.with_file_name(format!("{name}.bad-{stamp}-{counter}"));
    }
    fs::rename(path, &candidate).ok().map(|()| candidate)
}

fn backup_path(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "config.json".to_string());
    path.with_file_name(format!("{name}.bak"))
}

/// Load the stored document: the main file, else its `.bak`, else empty
/// (defaults fill the gaps). A corrupt main (or `.bak`) is quarantined
/// rather than overwritten. The bool reports whether recovery happened, so
/// the caller rewrites a healthy main file even if nothing else changed.
fn load_value(path: &Path) -> (Value, bool) {
    match read_config_object(path) {
        Ok(value) => (value, false),
        Err(main_failure) => {
            let mut recovered = false;
            if let LoadFailure::Corrupt(error) = main_failure {
                recovered = true;
                match quarantine(path) {
                    Some(aside) => crate::logfile::error(format!(
                        "config.json could not be parsed ({error}); quarantined as {}",
                        aside.display()
                    )),
                    None => crate::logfile::error(format!(
                        "config.json could not be parsed ({error}) and could not be moved aside"
                    )),
                }
            }
            let backup = backup_path(path);
            match read_config_object(&backup) {
                Ok(value) => {
                    crate::logfile::warn("config.json recovered from config.json.bak".to_string());
                    (value, true)
                }
                Err(LoadFailure::Corrupt(error)) => {
                    if let Some(aside) = quarantine(&backup) {
                        crate::logfile::error(format!(
                            "config.json.bak could not be parsed ({error}); quarantined as {}",
                            aside.display()
                        ));
                    }
                    (Value::Object(Map::new()), true)
                }
                // No main file and no backup: a first run, expected.
                Err(LoadFailure::Missing) => (Value::Object(Map::new()), recovered),
            }
        }
    }
}

pub fn init(app: &AppHandle) -> ConfigState {
    let dir = app
        .path()
        .app_config_dir()
        .unwrap_or_else(|_| PathBuf::from("."));
    let _ = fs::create_dir_all(&dir);
    let path = dir.join("config.json");

    let (mut value, recovered) = load_value(&path);
    let before = value.clone();
    // Existing users chose a skin before PetPack existed; preserve that selection.
    if value.get("currentPetId").is_none() {
        if let Some(skin) = value.get("skin").and_then(Value::as_str).map(str::to_string) {
            value["currentPetId"] = Value::String(skin);
        }
    }
    migrate_retired_skin(&mut value);
    migrate_fork_update_defaults(&mut value);
    // Drop what this build stopped reading, then fill in whatever is missing.
    drop_retired_keys(&mut value);
    fill_missing(&mut value, &defaults());

    let state = ConfigState {
        path,
        value: Mutex::new(value),
    };
    // Write it back when the load changed anything — a migration, or a first run
    // that had no file at all. The document the user is invited to read is then
    // the one this build actually uses, and a dropped key (the old plaintext
    // `apiKey` in particular) does not sit in the file until the next edit.
    if recovered || state.snapshot() != before {
        state.persist();
    }
    state
}

/// Map a skin from an older install onto the character that still ships.
///
/// Bulu is the only built-in pet now, so a config that still says `cat` / `dog` /
/// `default` / `robot` would point the pet window at art that is no longer in the
/// bundle. Imported pictures (`custom`) and Bulu itself are left alone.
fn migrate_retired_skin(value: &mut Value) {
    if matches!(
        value.get("skin").and_then(Value::as_str),
        Some("cat" | "dog" | "default" | "robot")
    ) {
        value["skin"] = Value::String("bulu".to_string());
        value["currentPetId"] = Value::String("bulu".to_string());
    }
}

/// Remove the keys listed in `RETIRED_KEYS` from a loaded document.
///
/// A key this build reads again later comes back through `fill_missing`, so this
/// only ever deletes values nothing can use.
fn drop_retired_keys(value: &mut Value) {
    let Some(map) = value.as_object_mut() else {
        return;
    };
    for key in RETIRED_KEYS {
        map.remove(key);
    }
}

/// Write `bytes` to `path` via a unique temp sibling + rename (atomic on the
/// same volume; `fs::rename` replaces the destination on Windows too). The
/// temp file is removed again if any step fails.
fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "config.json".to_string());
    let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
    let temp = path.with_file_name(format!(".{name}.tmp-{}-{unique}", std::process::id()));
    let result = (|| {
        let mut file = fs::File::create(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

impl ConfigState {
    pub fn snapshot(&self) -> Value {
        self.value.lock().unwrap().clone()
    }

    /// Apply a partial patch and return the merged document.
    ///
    /// Only keys this build ships (the top level of `defaults()`) may be
    /// patched: anything else — a retired key, the migration marker, a typo
    /// from the renderer — is dropped instead of being persisted forever.
    /// This is the config key allowlist; new settings join it by being
    /// added to `defaults()` with their default.
    pub fn apply(&self, patch: &Value) -> Value {
        let allowed = defaults();
        let filtered;
        let patch = match patch.as_object() {
            Some(map) => {
                let kept: Map<String, Value> = map
                    .iter()
                    .filter(|(key, _)| allowed.get(key.as_str()).is_some())
                    .map(|(key, value)| (key.clone(), value.clone()))
                    .collect();
                if kept.len() != map.len() {
                    let dropped: Vec<&str> = map
                        .keys()
                        .filter(|key| allowed.get(key.as_str()).is_none())
                        .map(String::as_str)
                        .collect();
                    crate::logfile::warn(format!(
                        "config patch dropped unknown keys: {}",
                        dropped.join(", ")
                    ));
                }
                filtered = Value::Object(kept);
                &filtered
            }
            None => {
                crate::logfile::warn("config patch was not an object; ignored".to_string());
                return self.snapshot();
            }
        };
        let mut value = self.value.lock().unwrap();
        deep_merge(&mut value, patch);
        value.clone()
    }

    pub fn get(&self, key: &str) -> Value {
        self.value
            .lock()
            .unwrap()
            .get(key)
            .cloned()
            .unwrap_or(Value::Null)
    }

    /// A boolean setting with the caller's fallback for a missing/wrong-typed key.
    pub fn get_bool(&self, key: &str, fallback: bool) -> bool {
        self.get(key).as_bool().unwrap_or(fallback)
    }

    /// Persist atomically: write a temp file in the same directory, flush it
    /// to disk, then rename over `config.json`, so a crash mid-write leaves
    /// either the old or the new document, never a torn one. After a
    /// successful write the same bytes refresh `config.json.bak`, the last
    /// known-good copy `load_value` falls back to.
    pub fn persist(&self) {
        let value = self.snapshot();
        let raw = match serde_json::to_string_pretty(&value) {
            Ok(raw) => raw,
            Err(error) => {
                crate::logfile::error(format!("the config could not be serialized: {error}"));
                return;
            }
        };
        if let Err(error) = write_atomic(&self.path, raw.as_bytes()) {
            crate::logfile::error(format!("the config could not be saved: {error}"));
            return;
        }
        if let Err(error) = write_atomic(&backup_path(&self.path), raw.as_bytes()) {
            crate::logfile::warn(format!("the config backup could not be saved: {error}"));
        }
    }

    /// Swap the whole document for `restored` and return what was written.
    ///
    /// Used by the backup import. The restored file is a complete document, so it
    /// replaces the in-memory copy as a whole rather than merging into it: a merge
    /// would keep keys the backup does not carry, and a later `persist` (the pet
    /// window saves on its own) would then write those back over the restore.
    /// Retired keys are dropped and this build's defaults fill any gaps, exactly
    /// like a fresh load, so an old backup cannot reintroduce a dropped key.
    pub fn replace(&self, restored: Value) -> Value {
        let mut value = restored;
        drop_retired_keys(&mut value);
        // An old backup must not silently re-enable upstream auto-updates;
        // a backup carrying the migration marker keeps the user's choice.
        if !value.is_object() {
            value = Value::Object(Map::new());
        }
        migrate_fork_update_defaults(&mut value);
        fill_missing(&mut value, &defaults());
        {
            let mut guard = self.value.lock().unwrap();
            *guard = value;
        }
        self.persist();
        self.snapshot()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Regression: merging the defaults into a stored config must not reset the
    /// values the user already chose (that bug wiped every setting on relaunch).
    #[test]
    fn defaults_fill_gaps_without_overwriting() {
        let mut stored = json!({ "skin": "bulu", "petScale": 1.25, "opacity": 0.8 });
        fill_missing(&mut stored, &defaults());

        assert_eq!(stored.get("skin").and_then(|v| v.as_str()), Some("bulu"));
        assert_eq!(stored.get("petScale").and_then(|v| v.as_f64()), Some(1.25));
        assert_eq!(stored.get("opacity").and_then(|v| v.as_f64()), Some(0.8));
        // …while keys the file does not have yet still get their default.
        assert_eq!(
            stored.get("stayOnOneDisplay").and_then(|v| v.as_bool()),
            Some(true)
        );
    }

    /// Patches (config_set) keep the overwrite semantics.
    #[test]
    fn deep_merge_overwrites_for_patches() {
        let mut stored = json!({ "skin": "bulu", "opacity": 0.8 });
        deep_merge(&mut stored, &json!({ "skin": "cat" }));
        assert_eq!(stored.get("skin").and_then(|v| v.as_str()), Some("cat"));
        assert_eq!(stored.get("opacity").and_then(|v| v.as_f64()), Some(0.8));
    }

    /// Regression: the keys this build stopped reading are dropped from the file on
    /// load, and nothing that is still in use goes with them. `apiKey` matters most
    /// — it is the plaintext API key of a feature that no longer exists.
    #[test]
    fn retired_keys_are_dropped_on_load() {
        let mut stored = json!({
            "skin": "bulu",
            "apiKey": "sk-do-not-keep-me",
            "theme": "dark",
            "updateDeferredVersion": "0.5.0",
            "petScale": 1.25,
        });
        drop_retired_keys(&mut stored);

        assert!(stored.get("apiKey").is_none(), "the plaintext key must not survive");
        assert!(stored.get("theme").is_none());
        assert!(stored.get("updateDeferredVersion").is_none());
        assert_eq!(stored.get("petScale").and_then(|v| v.as_f64()), Some(1.25));
        assert_eq!(stored.get("skin").and_then(|v| v.as_str()), Some("bulu"));
    }

    /// A key cannot be shipped and retired at once: retiring it would delete a
    /// live setting on every launch.
    #[test]
    fn retired_keys_are_not_shipped() {
        let shipped = defaults();
        for key in RETIRED_KEYS {
            assert!(shipped.get(key).is_none(), "{key} is retired but still in defaults()");
        }
    }

    /// Regression: removing a key from the equipment map has to stick, or an
    /// unequipped hat reappears on the next launch.
    #[test]
    fn deep_merge_replaces_the_equipment_map() {
        let mut stored = json!({ "equippedAccessories": { "head": "cowboy_hat", "neck": "red_scarf" } });
        deep_merge(&mut stored, &json!({ "equippedAccessories": { "neck": "red_scarf" } }));
        let gear = stored.get("equippedAccessories").unwrap();
        assert!(gear.get("head").is_none(), "unequipping must remove the slot key");
        assert_eq!(gear.get("neck").and_then(|v| v.as_str()), Some("red_scarf"));

        deep_merge(&mut stored, &json!({ "equippedAccessories": {} }));
        assert_eq!(
            stored.get("equippedAccessories").unwrap().as_object().unwrap().len(),
            0
        );
    }

    /// Everything else still merges, so a one-field patch cannot wipe a section.
    #[test]
    fn deep_merge_still_merges_nested_objects() {
        let mut stored = json!({ "update": { "a": 1, "b": 2 } });
        deep_merge(&mut stored, &json!({ "update": { "a": 9 } }));
        assert_eq!(stored["update"]["a"], 9);
        assert_eq!(stored["update"]["b"], 2);
    }

    /// An install from before the line-up was trimmed has to come back as Bulu —
    /// otherwise the pet window asks for art that is no longer in the bundle.
    #[test]
    fn retired_skins_migrate_to_bulu() {
        for retired in ["cat", "dog", "default", "robot"] {
            let mut stored = json!({ "skin": retired, "currentPetId": retired });
            migrate_retired_skin(&mut stored);
            assert_eq!(stored["skin"], "bulu", "{retired} should migrate");
            assert_eq!(stored["currentPetId"], "bulu", "{retired} should migrate");
        }
        // The two skins that still exist are left exactly as they are.
        for kept in ["bulu", "custom"] {
            let mut stored = json!({ "skin": kept, "currentPetId": kept });
            migrate_retired_skin(&mut stored);
            assert_eq!(stored["skin"], kept);
            assert_eq!(stored["currentPetId"], kept);
        }
    }

    /// A restore replaces the document as a whole: keys the restored file does
    /// not carry are dropped (not kept from the running copy), this build's
    /// defaults still fill the gaps, and the file on disk matches the memory.
    #[test]
    fn replace_swaps_the_whole_document() {
        let dir = std::env::temp_dir().join(format!("booloo-config-replace-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        let state = ConfigState {
            path: path.clone(),
            value: Mutex::new(json!({ "skin": "bulu", "petScale": 1.25, "keepMe": true })),
        };

        let merged = state.replace(json!({ "skin": "custom", "opacity": 0.5 }));

        assert_eq!(merged.get("skin").and_then(Value::as_str), Some("custom"));
        assert_eq!(merged.get("opacity").and_then(Value::as_f64), Some(0.5));
        assert!(merged.get("keepMe").is_none(), "a key the backup lacks is dropped, not kept");
        assert!(merged.get("petScale").is_some(), "defaults still fill the gaps");
        let written: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(written, merged, "the file on disk is what the memory holds");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A1: an upstream-era config with auto-update on is forced off once;
    /// after the marker lands, the user's own re-enable is respected.
    #[test]
    fn fork_update_migration_forces_off_once_then_respects_user() {
        let mut stored = json!({ "updateAutoCheck": true, "updateAutoDownload": true });
        migrate_fork_update_defaults(&mut stored);
        assert_eq!(stored["updateAutoCheck"], false);
        assert_eq!(stored["updateAutoDownload"], false);
        assert_eq!(stored[FORK_UPDATE_MIGRATION_KEY], FORK_UPDATE_MIGRATION_VERSION);

        stored["updateAutoCheck"] = json!(true);
        migrate_fork_update_defaults(&mut stored);
        assert_eq!(stored["updateAutoCheck"], true, "marker present: user choice stands");

        // The new activity/inbox toggles ship default-on.
        let shipped = defaults();
        for key in ["typingCheerEnabled", "clipboardPromptEnabled", "idleKnockEnabled", "fileDropInboxEnabled", "karinaSmartReply"] {
            assert_eq!(shipped[key], true, "{key} defaults on");
        }
        assert_eq!(shipped["updateAutoCheck"], false);
        assert_eq!(shipped["updateAutoDownload"], false);
    }

    /// The patch allowlist is exactly the shipped keys: unknown keys and the
    /// migration marker cannot be written through `apply`.
    #[test]
    fn apply_drops_keys_outside_the_allowlist() {
        let state = ConfigState {
            path: PathBuf::from("unused-config.json"),
            value: Mutex::new(json!({ "opacity": 1.0, "forkUpdateMigration": 1 })),
        };
        let merged = state.apply(&json!({
            "opacity": 0.5, "typingCheerEnabled": false,
            "forkUpdateMigration": 0, "apiKey": "x", "nonsense": true
        }));
        assert_eq!(merged["opacity"], 0.5);
        assert_eq!(merged["typingCheerEnabled"], false);
        assert_eq!(merged["forkUpdateMigration"], 1, "marker is not patchable");
        assert!(merged.get("apiKey").is_none());
        assert!(merged.get("nonsense").is_none());
    }

    /// A9: persist is atomic with a `.bak` of the last good document; a
    /// corrupt main file is quarantined (not overwritten) and load falls
    /// back to the backup, then to empty/defaults.
    #[test]
    fn persist_backs_up_and_corrupt_main_recovers_from_bak() {
        let dir = std::env::temp_dir().join(format!("booloo-config-atomic-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        let state = ConfigState {
            path: path.clone(),
            value: Mutex::new(json!({ "opacity": 0.8 })),
        };
        state.persist();
        assert_eq!(
            serde_json::from_str::<Value>(&fs::read_to_string(&path).unwrap()).unwrap()["opacity"],
            0.8
        );
        assert_eq!(
            fs::read_to_string(backup_path(&path)).unwrap(),
            fs::read_to_string(&path).unwrap(),
            ".bak mirrors the last good write"
        );
        // No temp litter left behind.
        assert!(fs::read_dir(&dir).unwrap().all(|entry| {
            !entry.unwrap().file_name().to_string_lossy().contains(".tmp-")
        }));

        // Corrupt the main file: load quarantines it and recovers the .bak.
        fs::write(&path, "{ torn write").unwrap();
        let (value, recovered) = load_value(&path);
        assert!(recovered);
        assert_eq!(value["opacity"], 0.8, "fell back to .bak");
        assert!(!path.exists(), "corrupt main was moved aside, not overwritten");
        let quarantined: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name().to_string_lossy().starts_with("config.json.bad-"))
            .collect();
        assert_eq!(quarantined.len(), 1);
        assert_eq!(fs::read_to_string(quarantined[0].path()).unwrap(), "{ torn write");

        // Both corrupt: empty document (defaults fill in), both quarantined.
        fs::write(&path, "nope").unwrap();
        fs::write(backup_path(&path), "also nope").unwrap();
        let (value, recovered) = load_value(&path);
        assert!(recovered);
        assert_eq!(value, json!({}));
        let _ = fs::remove_dir_all(&dir);
    }
}
