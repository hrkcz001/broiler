//! Per-user launch-at-logon registration. Only this module writes the HKCU Run value.
//!
//! Registration is explicit, never repaired at ordinary startup. A portable Scoop executable
//! resolves through its verified `current` junction so upgrades do not strand a versioned path.

use std::path::{Path, PathBuf};
use serde_json::{json, Value};
use crate::storage::{StorageContext, StorageMode};

const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const RUN_VALUE: &str = "broiler";

trait RunStore {
    fn read(&mut self) -> Result<Option<String>, String>;
    fn write(&mut self, command: Option<&str>) -> Result<(), String>;
}

struct WindowsRun { key_path: String }
impl Default for WindowsRun {
    fn default() -> Self { Self { key_path: String::from(RUN_KEY) } }
}
struct Key(windows_sys::Win32::System::Registry::HKEY);
impl Drop for Key {
    fn drop(&mut self) { unsafe { windows_sys::Win32::System::Registry::RegCloseKey(self.0); } }
}

impl WindowsRun {
    fn open(&self, write: bool) -> Result<Option<Key>, String> {
        use windows_sys::Win32::System::Registry::*;
        use windows_sys::Win32::Foundation::{ERROR_SUCCESS, ERROR_FILE_NOT_FOUND};
        let name = crate::win::wide::to_wide(&self.key_path);
        let mut handle = std::ptr::null_mut();
        let status = if write {
            unsafe { RegCreateKeyExW(HKEY_CURRENT_USER, name.as_ptr(), 0, std::ptr::null(), 0,
                KEY_QUERY_VALUE | KEY_SET_VALUE, std::ptr::null(), &mut handle, std::ptr::null_mut()) }
        } else {
            unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, name.as_ptr(), 0, KEY_QUERY_VALUE, &mut handle) }
        };
        match status {
            ERROR_SUCCESS => Ok(Some(Key(handle))),
            ERROR_FILE_NOT_FOUND => Ok(None),
            error => Err(format!("cannot open HKCU Run: Win32 error {error}")),
        }
    }
}

impl RunStore for WindowsRun {
    fn read(&mut self) -> Result<Option<String>, String> {
        use windows_sys::Win32::System::Registry::*;
        use windows_sys::Win32::Foundation::{ERROR_SUCCESS, ERROR_FILE_NOT_FOUND};
        let Some(key) = self.open(false)? else { return Ok(None); };
        let name = crate::win::wide::to_wide(RUN_VALUE);
        let mut kind = 0;
        let mut bytes = 0;
        let status = unsafe { RegQueryValueExW(key.0, name.as_ptr(), std::ptr::null(), &mut kind,
            std::ptr::null_mut(), &mut bytes) };
        if status == ERROR_FILE_NOT_FOUND { return Ok(None); }
        if status != ERROR_SUCCESS || kind != REG_SZ || bytes % 2 != 0 || bytes > 65536 {
            return Err(format!("cannot read broiler Run value: type {kind}, Win32 error {status}"));
        }
        let mut data = vec![0u16; bytes as usize / 2];
        let status = unsafe { RegQueryValueExW(key.0, name.as_ptr(), std::ptr::null(), &mut kind,
            data.as_mut_ptr().cast(), &mut bytes) };
        if status != ERROR_SUCCESS || kind != REG_SZ {
            return Err(format!("cannot read broiler Run value: Win32 error {status}"));
        }
        data.truncate(bytes as usize / 2);
        while data.last() == Some(&0) { data.pop(); }
        String::from_utf16(&data).map(Some).map_err(|error| error.to_string())
    }

    fn write(&mut self, command: Option<&str>) -> Result<(), String> {
        use windows_sys::Win32::System::Registry::*;
        use windows_sys::Win32::Foundation::{ERROR_SUCCESS, ERROR_FILE_NOT_FOUND};
        let Some(key) = self.open(command.is_some())? else { return Ok(()); };
        // A delete opens the existing key read-only above, so request the exact writable handle.
        let key = if command.is_none() {
            drop(key);
            let Some(key) = self.open(true)? else { return Ok(()); };
            key
        } else { key };
        let name = crate::win::wide::to_wide(RUN_VALUE);
        let status = if let Some(command) = command {
            let data = crate::win::wide::to_wide(command);
            unsafe { RegSetValueExW(key.0, name.as_ptr(), 0, REG_SZ, data.as_ptr().cast(), (data.len() * 2) as u32) }
        } else { unsafe { RegDeleteValueW(key.0, name.as_ptr()) } };
        if status == ERROR_SUCCESS || (command.is_none() && status == ERROR_FILE_NOT_FOUND) {
            Ok(())
        } else { Err(format!("cannot update broiler Run value: Win32 error {status}")) }
    }
}

/// The observed registration, not just the preference in settings.toml. This never creates a key.
pub fn status(storage: &StorageContext) -> Result<Value, String> {
    let configured = crate::config::settings::load(&storage.settings_file()).map_err(|error| error.render())?.launch_at_login;
    let registered = WindowsRun::default().read()?;
    let expected = crate::runtime::tray_executable().ok().and_then(|exe| command(&exe, storage).ok());
    Ok(json!({
        "configured": configured,
        "registered": registered.is_some(),
        "command": registered,
        "expected_command": expected,
        "matches": registered.is_some() && registered == expected,
        "mechanism": "HKCU Run",
    }))
}

/// Apply an explicit startup preference edit. Registry readback precedes atomic file publication;
/// a failed publication restores and verifies the old registration. Never called on normal launch.
pub fn update_setting(storage: &StorageContext, original: &str, updated: &str) -> Result<(), String> {
    let path = storage.settings_file();
    let parsed = crate::config::settings::parse(updated, &path).map_err(|error| error.render())?;
    let expected = command(&crate::runtime::tray_executable()?, storage)?;
    update_owned(&mut WindowsRun::default(), parsed.launch_at_login, &expected, || {
        crate::config::settings::replace_text(&path, original, updated).map_err(|error| error.render())
    })
}

fn update_owned(store: &mut impl RunStore, enabled: bool, expected: &str, publish: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
    if !enabled && store.read()?.as_deref() != Some(expected) {
        // Turning off this data root does not revoke launch-at-logon for another installation.
        return publish();
    }
    update_with(store, enabled.then_some(expected), publish)
}

/// Package uninstall hook: remove only this install's exact registration, and never change user
/// profiles/settings. An unrelated broiler installation keeps its registration.
pub fn remove_registration(storage: &StorageContext) -> Result<bool, String> {
    let expected = command(&crate::runtime::tray_executable()?, storage)?;
    remove_with(&mut WindowsRun::default(), &expected)
}

fn remove_with(store: &mut impl RunStore, expected: &str) -> Result<bool, String> {
    if store.read()?.as_deref() != Some(expected) { return Ok(false); }
    update_with(store, None, || Ok(()))?;
    Ok(true)
}

fn stable_executable(executable: &Path, same_target: impl Fn(&Path, &Path) -> bool) -> PathBuf {
    if let Some(app) = executable.parent().and_then(Path::parent) {
        let current = app.join("current").join("broiler-tray.exe");
        if same_target(&current, executable) { return current; }
    }
    executable.to_path_buf()
}

fn quote(value: &str) -> Result<String, String> {
    if value.contains(['\0', '"', '\r', '\n']) {
        return Err(String::from("launch-at-logon paths cannot contain quotes, NUL or newlines"));
    }
    // Windows command-line parsing consumes pairs of backslashes before a closing quote.
    let trailing = value.chars().rev().take_while(|ch| *ch == '\\').count();
    Ok(format!("\"{value}{}\"", "\\".repeat(trailing)))
}

fn command(executable: &Path, storage: &StorageContext) -> Result<String, String> {
    if !executable.is_absolute() || !executable.is_file() {
        return Err(String::from("launch-at-logon needs an existing absolute tray executable"));
    }
    let executable = stable_executable(executable, |candidate, actual| {
        match (std::fs::canonicalize(candidate), std::fs::canonicalize(actual)) {
            (Ok(candidate), Ok(actual)) => candidate == actual,
            _ => false,
        }
    });
    let mut result = quote(executable.to_str().ok_or("tray path is not valid Unicode")?)?;
    if storage.mode() == StorageMode::Explicit {
        result.push_str(" --config-dir ");
        result.push_str(&quote(storage.root().to_str().ok_or("data path is not valid Unicode")?)?);
    }
    if result.encode_utf16().count() > 260 {
        return Err(String::from("the launch-at-logon command exceeds the Windows Run limit of 260 characters"));
    }
    Ok(result)
}

fn update_with(store: &mut impl RunStore, desired: Option<&str>, publish: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
    let before = store.read()?;
    let operation = (|| {
        store.write(desired)?;
        if store.read()?.as_deref() != desired {
            return Err(String::from("launch-at-logon registration readback did not match"));
        }
        publish()
    })();
    if let Err(reason) = operation {
        let rollback = store.write(before.as_deref()).and_then(|()| {
            if store.read()? == before { Ok(()) }
            else { Err(String::from("rollback readback did not match")) }
        });
        return match rollback {
            Ok(()) => Err(reason),
            Err(rollback) => Err(format!("{reason}; registration rollback failed: {rollback}")),
        };
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct MemoryRun { value: Option<String>, writes: Vec<Option<String>>, fail: bool, ignore: bool }
    impl RunStore for MemoryRun {
        fn read(&mut self) -> Result<Option<String>, String> { Ok(self.value.clone()) }
        fn write(&mut self, value: Option<&str>) -> Result<(), String> {
            self.writes.push(value.map(str::to_string));
            if self.fail { self.fail = false; return Err(String::from("access denied")); }
            if !self.ignore { self.value = value.map(str::to_string); }
            Ok(())
        }
    }

    #[test]
    fn the_native_registry_backend_round_trips_only_in_an_isolated_non_startup_key() {
        let key_path = format!("Software\\broiler-startup-fixture-{}", std::process::id());
        assert_ne!(key_path, RUN_KEY);
        let mut store = WindowsRun { key_path: key_path.clone() };
        assert_eq!(store.read().unwrap(), None);
        update_with(&mut store, Some("\"C:\\fixture only\\broiler-tray.exe\""), || Ok(())).unwrap();
        assert_eq!(store.read().unwrap().as_deref(), Some("\"C:\\fixture only\\broiler-tray.exe\""));
        assert!(!remove_with(&mut store, "another installation").unwrap());
        assert!(remove_with(&mut store, "\"C:\\fixture only\\broiler-tray.exe\"").unwrap());
        assert_eq!(store.read().unwrap(), None);
        let wide = crate::win::wide::to_wide(&key_path);
        assert_eq!(unsafe { windows_sys::Win32::System::Registry::RegDeleteKeyW(
            windows_sys::Win32::System::Registry::HKEY_CURRENT_USER, wide.as_ptr()) }, 0);
    }

    #[test]
    fn disabling_one_installation_preserves_another_installations_registration() {
        let mut store = MemoryRun { value: Some(String::from("other install")), ..MemoryRun::default() };
        let mut saved = false;
        update_owned(&mut store, false, "this install", || { saved = true; Ok(()) }).unwrap();
        assert!(saved);
        assert_eq!(store.value.as_deref(), Some("other install"));
        assert!(store.writes.is_empty());
    }

    #[test]
    fn explicit_enable_and_disable_verify_the_registration_before_publishing_settings() {
        let mut store = MemoryRun::default();
        let mut published = false;
        update_with(&mut store, Some("\"C:\\apps\\broiler-tray.exe\""), || { published = true; Ok(()) }).unwrap();
        assert!(published);
        assert_eq!(store.value.as_deref(), Some("\"C:\\apps\\broiler-tray.exe\""));
        update_with(&mut store, None, || Ok(())).unwrap();
        assert_eq!(store.value, None);
        assert_eq!(store.writes.len(), 2);
    }

    #[test]
    fn a_failed_settings_save_restores_the_previous_registration() {
        let mut store = MemoryRun { value: Some(String::from("old command")), ..MemoryRun::default() };
        assert!(update_with(&mut store, Some("new command"), || Err(String::from("stale settings"))).is_err());
        assert_eq!(store.value.as_deref(), Some("old command"));
        assert_eq!(store.writes, vec![Some(String::from("new command")), Some(String::from("old command"))]);
    }

    #[test]
    fn a_registry_error_or_readback_mismatch_never_publishes_settings() {
        for ignore in [false, true] {
            let mut store = MemoryRun { fail: !ignore, ignore, ..MemoryRun::default() };
            let mut published = false;
            assert!(update_with(&mut store, Some("new command"), || { published = true; Ok(()) }).is_err());
            assert!(!published);
            assert_eq!(store.value, None);
        }
    }

    #[test]
    fn registration_quotes_executable_and_explicit_data_paths() {
        let root = std::env::temp_dir().join(format!("broiler-startup-command-{}", std::process::id()));
        let version = root.join("apps/broiler/0.1.0");
        let current = root.join("apps/broiler/current");
        std::fs::create_dir_all(&version).unwrap();
        std::fs::create_dir_all(&current).unwrap();
        let exe = version.join("broiler-tray.exe");
        std::fs::write(&exe, b"fixture").unwrap();
        // Alias discovery is injected: tests do not need symlink privileges or a real installation.
        let storage = StorageContext::for_test(&root.join("data with spaces"));
        let actual = command(&exe, &storage).expect("registration command");
        assert!(actual.starts_with('"'));
        assert!(actual.contains("--config-dir"));
        assert!(actual.contains("data with spaces"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn an_actual_current_junction_keeps_the_same_command_across_an_upgrade() {
        let root = std::env::temp_dir().join(format!("broiler-startup-upgrade-{}", std::process::id()));
        let app = root.join("apps/broiler");
        let old = app.join("0.1.0");
        let new = app.join("0.2.0");
        let current = app.join("current");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::create_dir_all(&new).unwrap();
        std::fs::write(old.join("broiler-tray.exe"), b"old fixture").unwrap();
        std::fs::write(new.join("broiler-tray.exe"), b"new fixture").unwrap();
        let link = |target: &Path| {
            let result = std::process::Command::new("cmd.exe").args(["/c", "mklink", "/J"])
                .arg(current.display().to_string().replace('/', "\\"))
                .arg(target.display().to_string().replace('/', "\\")).output().unwrap();
            assert!(result.status.success(), "junction: {}", String::from_utf8_lossy(&result.stderr));
        };
        let storage = StorageContext::for_test(&root.join("data"));
        link(&old);
        let before = command(&old.join("broiler-tray.exe"), &storage).unwrap();
        assert!(before.contains("current"), "{before}");
        std::fs::remove_dir(&current).unwrap();
        link(&new);
        let after = command(&new.join("broiler-tray.exe"), &storage).unwrap();
        assert_eq!(before, after);
        assert_eq!(std::fs::read(current.join("broiler-tray.exe")).unwrap(), b"new fixture");
        std::fs::remove_dir(&current).unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_scoop_registration_keeps_the_verified_current_junction() {
        let executable = PathBuf::from("C:/scoop/apps/broiler/0.1.0/broiler-tray.exe");
        let current = PathBuf::from("C:/scoop/apps/broiler/current/broiler-tray.exe");
        assert_eq!(stable_executable(&executable, |candidate, actual| candidate == current && actual == executable), current);
        assert_eq!(stable_executable(&executable, |_, _| false), executable);
        assert_eq!(quote("C:\\data\\").unwrap(), "\"C:\\data\\\\\"");
        assert!(quote("bad\0path").is_err());
    }
}
