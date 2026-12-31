//! Keep an enabled login-start preference when the product name changes.

#[cfg(not(debug_assertions))]
use tauri_plugin_autostart::ManagerExt;

// Only remove the previous entry after the replacement was successfully written.
// A disabled preference must never be turned on by a brand change.
#[cfg(any(not(debug_assertions), test))]
fn transfer_enabled(
    enabled: bool,
    enable_new: impl FnOnce() -> Result<(), String>,
    disable_old: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    if enabled {
        enable_new()?;
        disable_old()?;
    }
    Ok(())
}

#[cfg(not(debug_assertions))]
pub fn migrate<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> Result<(), String> {
    let executable = std::env::current_exe().map_err(|e| e.to_string())?;
    let executable = executable.display().to_string();
    let mut builder = auto_launch::AutoLaunchBuilder::new();
    // This is the old productName, which the plugin used as its registration key.
    builder.set_app_name("Prismoo");
    builder.set_app_path(&executable);
    builder.set_args(&["--autostart"]);
    #[cfg(target_os = "macos")]
    builder.set_use_launch_agent(true);
    let legacy = builder.build().map_err(|e| e.to_string())?;
    let enabled = legacy.is_enabled().map_err(|e| e.to_string())?;
    transfer_enabled(
        enabled,
        || app.autolaunch().enable().map_err(|e| e.to_string()),
        || legacy.disable().map_err(|e| e.to_string()),
    )
}

#[cfg(test)]
mod tests {
    use super::transfer_enabled;
    use std::cell::RefCell;

    #[test]
    fn enabled_preference_creates_replacement_before_removing_old_entry() {
        let calls = RefCell::new(Vec::new());
        transfer_enabled(
            true,
            || {
                calls.borrow_mut().push("enable");
                Ok(())
            },
            || {
                calls.borrow_mut().push("disable");
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(*calls.borrow(), vec!["enable", "disable"]);
    }

    #[test]
    fn disabled_preference_is_left_disabled() {
        transfer_enabled(
            false,
            || panic!("must not enable startup"),
            || panic!("must not change a disabled legacy entry"),
        )
        .unwrap();
    }

    #[test]
    fn failed_replacement_keeps_existing_startup_entry() {
        let result = transfer_enabled(
            true,
            || Err("write failed".into()),
            || panic!("must retain the working startup entry"),
        );
        assert_eq!(result, Err("write failed".into()));
    }
}

// ============================================================================
// Verified enable/disable (C21).
//
// The plugin's `is_enabled` only proves *a* registry value exists; after the
// exe moves (reinstall, portable copy) that value can point at a path that
// no longer exists and login-start silently does nothing. So: enabling
// rewrites the value from the current exe and then verifies the stored
// command really points back at this exe, correcting a stale path by
// re-enabling; failures are returned, not swallowed.
// ============================================================================

use tauri_plugin_autostart::ManagerExt;

/// Enable or disable login-start, returning the verified resulting state.
pub fn set_enabled<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    enabled: bool,
) -> Result<bool, String> {
    let manager = app.autolaunch();
    let attempt = if enabled {
        manager.enable()
    } else {
        manager.disable()
    };
    if let Err(error) = attempt {
        // `disable` on an absent value errors on Windows even though the
        // desired state already holds; only a state mismatch is a failure.
        let now = manager.is_enabled().unwrap_or(!enabled);
        if now != enabled {
            return Err(error.to_string());
        }
    }
    if enabled {
        verify_or_correct(app)?;
    }
    let now = manager.is_enabled().map_err(|e| e.to_string())?;
    if now != enabled {
        return Err(format!(
            "auto-launch is {} after trying to turn it {}",
            if now { "still on" } else { "still off" },
            if enabled { "on" } else { "off" }
        ));
    }
    Ok(now)
}

/// `is_enabled`, correcting a stale registration path first when one is found.
pub fn is_enabled_verified<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> bool {
    let enabled = app.autolaunch().is_enabled().unwrap_or(false);
    if enabled {
        if let Err(error) = verify_or_correct(app) {
            crate::logfile::warn(format!("the auto-launch registration is stale: {error}"));
        }
    }
    enabled
}

/// On Windows, check the Run-key value points at the current exe; a stale
/// path is corrected by re-enabling (which rewrites it from this exe) and
/// re-checked. Elsewhere the plugin already registers the current exe and
/// there is no registry to inspect.
#[cfg(target_os = "windows")]
fn verify_or_correct<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let exe = exe.display().to_string();
    // The plugin registers under the package/product name; try both forms.
    let mut names = vec![app.package_info().name.clone()];
    if !names.iter().any(|name| name == "Booloo") {
        names.push("Booloo".to_string());
    }
    let stored = names.iter().find_map(|name| run_key_value(name));
    let Some(stored) = stored else {
        return Err("no auto-launch registry value found to verify".to_string());
    };
    if command_points_at(&stored, &exe) {
        return Ok(());
    }
    crate::logfile::warn(format!(
        "auto-launch pointed at a stale path ({stored}); rewriting it for {exe}"
    ));
    app.autolaunch().enable().map_err(|e| e.to_string())?;
    let stored = names
        .iter()
        .find_map(|name| run_key_value(name))
        .ok_or_else(|| "auto-launch registry value vanished while correcting it".to_string())?;
    if command_points_at(&stored, &exe) {
        Ok(())
    } else {
        Err(format!(
            "auto-launch still points at {stored} instead of {exe}"
        ))
    }
}

#[cfg(not(target_os = "windows"))]
fn verify_or_correct<R: tauri::Runtime>(_app: &tauri::AppHandle<R>) -> Result<(), String> {
    Ok(())
}

/// Does a stored Run command (`<exe> --autostart`, exe possibly quoted, and
/// possibly containing spaces) launch `exe`? Compared case-insensitively
/// with separators normalised, as Windows paths demand.
#[cfg(any(target_os = "windows", test))]
fn command_points_at(stored: &str, exe: &str) -> bool {
    let stored = stored.trim();
    let path = if let Some(rest) = stored.strip_prefix('"') {
        rest.split('"').next().unwrap_or(rest)
    } else {
        stored
            .strip_suffix("--autostart")
            .map(str::trim_end)
            .unwrap_or(stored)
    };
    let normalise = |value: &str| {
        value
            .trim()
            .trim_matches('"')
            .replace('/', "\\")
            .to_lowercase()
    };
    normalise(path) == normalise(exe)
}

/// Read one value from `HKCU\...\CurrentVersion\Run`, or None.
#[cfg(target_os = "windows")]
fn run_key_value(name: &str) -> Option<String> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;

    type Hkey = *mut std::ffi::c_void;
    #[link(name = "advapi32")]
    extern "system" {
        fn RegOpenKeyExW(
            key: Hkey,
            sub_key: *const u16,
            options: u32,
            sam: u32,
            result: *mut Hkey,
        ) -> i32;
        fn RegQueryValueExW(
            key: Hkey,
            value_name: *const u16,
            reserved: *mut u32,
            value_type: *mut u32,
            data: *mut u8,
            data_len: *mut u32,
        ) -> i32;
        fn RegCloseKey(key: Hkey) -> i32;
    }
    const HKEY_CURRENT_USER: usize = 0x8000_0001;
    const KEY_READ: u32 = 0x0002_0019;
    const REG_SZ: u32 = 1;
    const REG_EXPAND_SZ: u32 = 2;

    let wide = |text: &str| -> Vec<u16> { text.encode_utf16().chain([0]).collect() };
    let sub_key = wide("SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Run");
    let value_name = wide(name);
    // SAFETY: plain registry reads; every pointer outlives its call, the
    // buffer is sized by the first query, and the key is closed on all paths.
    unsafe {
        let mut key: Hkey = std::ptr::null_mut();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER as Hkey,
            sub_key.as_ptr(),
            0,
            KEY_READ,
            &mut key,
        ) != 0
        {
            return None;
        }
        let mut value_type = 0u32;
        let mut len = 0u32;
        let sized = RegQueryValueExW(
            key,
            value_name.as_ptr(),
            std::ptr::null_mut(),
            &mut value_type,
            std::ptr::null_mut(),
            &mut len,
        );
        let result = if sized == 0 && matches!(value_type, REG_SZ | REG_EXPAND_SZ) && len >= 2 {
            let mut buffer = vec![0u16; (len as usize).div_ceil(2)];
            let mut byte_len = (buffer.len() * 2) as u32;
            if RegQueryValueExW(
                key,
                value_name.as_ptr(),
                std::ptr::null_mut(),
                &mut value_type,
                buffer.as_mut_ptr() as *mut u8,
                &mut byte_len,
            ) == 0
            {
                let units = (byte_len as usize / 2).min(buffer.len());
                let text = OsString::from_wide(&buffer[..units])
                    .to_string_lossy()
                    .trim_end_matches('\0')
                    .to_string();
                Some(text)
            } else {
                None
            }
        } else {
            None
        };
        RegCloseKey(key);
        result
    }
}

#[cfg(test)]
mod verify_tests {
    use super::command_points_at;

    #[test]
    fn stored_command_must_point_at_current_exe() {
        let exe = r"C:\Users\Yunny\AppData\Local\Booloo\Booloo.exe";
        assert!(command_points_at(&format!("{exe} --autostart"), exe));
        assert!(command_points_at(&format!("\"{exe}\" --autostart"), exe));
        // Case and separator differences are the same Windows path.
        assert!(command_points_at(
            r"c:/users/yunny/appdata/local/booloo/booloo.exe --autostart",
            exe
        ));
        // A stale install location is not.
        assert!(!command_points_at(
            r"C:\Old\Booloo.exe --autostart",
            exe
        ));
        assert!(!command_points_at("", exe));
    }
}
