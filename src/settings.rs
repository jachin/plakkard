//! Per-user settings: the Immich server URL and the last open project live in
//! a small JSON file in the OS config directory; the API key lives in the OS
//! keychain, keyed by server.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

const KEYRING_SERVICE: &str = "plakkard";

/// What the system's password store is called, for messages.
pub const KEY_STORE: &str = if cfg!(windows) {
    "Credential Manager"
} else {
    "keychain"
};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_url: Option<String>,
    /// The project that was open when the app last quit, reopened at startup.
    /// Cleared when the user closes the project themselves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_project: Option<PathBuf>,
    /// "Don't ask again" was ticked when removing pictures.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub skip_remove_confirmation: bool,
    /// "Name files after their captions" was turned off (it's on by default).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keep_file_names: bool,
}

fn settings_path() -> Option<PathBuf> {
    directories::ProjectDirs::from("", "", "Plakkard").map(|d| d.config_dir().join("settings.json"))
}

impl Settings {
    /// Loads settings; missing or unreadable settings fall back to defaults.
    pub fn load() -> Self {
        settings_path()
            .and_then(|p| fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    /// Changes one thing in the saved settings: loads the file, applies `change`,
    /// and writes it back, so callers never overwrite each other's fields.
    pub fn update(change: impl FnOnce(&mut Settings)) -> Result<Settings, String> {
        let path = settings_path().ok_or("no config directory on this system")?;
        Self::update_at(&path, change)
    }

    fn update_at(path: &Path, change: impl FnOnce(&mut Settings)) -> Result<Settings, String> {
        let mut settings: Settings = fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        change(&mut settings);
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let json = serde_json::to_vec_pretty(&settings).map_err(|e| e.to_string())?;
        crate::project::write_atomic(path, &json).map_err(|e| e.to_string())?;
        Ok(settings)
    }
}

fn entry(server_url: &str) -> Result<keyring::Entry, String> {
    keyring::Entry::new(KEYRING_SERVICE, server_url).map_err(|e| e.to_string())
}

/// The stored API key for `server_url`, if any.
pub fn api_key(server_url: &str) -> Option<String> {
    entry(server_url).ok()?.get_password().ok()
}

pub fn set_api_key(server_url: &str, key: &str) -> Result<(), String> {
    entry(server_url)?
        .set_password(key)
        .map_err(|e| format!("couldn't store the API key in the {KEY_STORE}: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_keeps_other_fields() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config").join("settings.json");
        Settings::update_at(&path, |s| {
            s.server_url = Some("https://photos.example".into())
        })
        .unwrap();
        let saved = Settings::update_at(&path, |s| {
            s.last_project = Some(PathBuf::from("/Volumes/share/Trip.gallery"))
        })
        .unwrap();
        assert_eq!(saved.server_url.as_deref(), Some("https://photos.example"));

        let on_disk: Settings = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(on_disk, saved);
    }

    #[test]
    fn old_settings_file_still_loads() {
        let s: Settings = serde_json::from_str(r#"{"serverUrl":"https://x"}"#).unwrap();
        assert_eq!(s.last_project, None);
    }
}
