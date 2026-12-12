//! The `gallery.json` file: the source of truth for a project's text, order
//! and Immich links. See DESIGN.md, "Project layout".

use std::collections::BTreeMap;

use chrono::{DateTime, FixedOffset, Utc};
use serde::{Deserialize, Serialize};

/// Current `formatVersion` written by this app.
pub const FORMAT_VERSION: u32 = 1;

/// File name of the gallery file inside a project directory.
pub const GALLERY_FILE: &str = "gallery.json";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GalleryFile {
    pub format_version: u32,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub immich: Option<ImmichServer>,
    /// Keyed by folder path relative to the project root, `""` for the root.
    /// Paths always use `/` as the separator.
    #[serde(default)]
    pub folders: BTreeMap<String, Folder>,
    /// Keyed by file path relative to the project root, `/`-separated.
    #[serde(default)]
    pub items: BTreeMap<String, Item>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImmichServer {
    pub server_url: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Folder {
    /// Child names (files and sub-folders) in display order.
    #[serde(default)]
    pub order: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Item {
    #[serde(default)]
    pub caption: String,
    #[serde(default)]
    pub description: String,
    /// Link back to the Immich asset this file came from. `None` for files
    /// that were dropped into the project by hand.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub immich: Option<ImmichLink>,
    /// What was done to the original on import, e.g. `"none"`, `"heic→jpeg"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversion: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub added_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub added_at: Option<DateTime<Utc>>,
    /// When the photo or video was taken, in the time zone it was taken in
    /// (from Immich, or read from the file).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub taken_at: Option<DateTime<FixedOffset>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImmichLink {
    pub asset_id: String,
    /// Checksum of the Immich original, as Immich reports it.
    pub checksum: String,
    pub original_file_name: String,
}

impl GalleryFile {
    pub fn new(title: impl Into<String>) -> Self {
        let mut folders = BTreeMap::new();
        folders.insert(String::new(), Folder::default());
        Self {
            format_version: FORMAT_VERSION,
            title: title.into(),
            description: String::new(),
            immich: None,
            folders,
            items: BTreeMap::new(),
        }
    }
}

/// Joins a parent folder key and a child name into a project-relative key.
pub fn join_key(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        name.to_string()
    } else {
        format!("{parent}/{name}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_through_json_with_camel_case_keys() {
        let mut g = GalleryFile::new("Lake Trip 2026");
        g.items.insert(
            "Day 1/IMG_0412.jpg".into(),
            Item {
                caption: "Morning on the dock".into(),
                immich: Some(ImmichLink {
                    asset_id: "6f1c".into(),
                    checksum: "abc=".into(),
                    original_file_name: "IMG_0412.HEIC".into(),
                }),
                ..Default::default()
            },
        );

        let json = serde_json::to_string_pretty(&g).unwrap();
        assert!(json.contains("\"formatVersion\": 1"));
        assert!(json.contains("\"originalFileName\""));

        let back: GalleryFile = serde_json::from_str(&json).unwrap();
        assert_eq!(back, g);
    }

    #[test]
    fn join_key_handles_root() {
        assert_eq!(join_key("", "Day 1"), "Day 1");
        assert_eq!(join_key("Day 1", "Sunset"), "Day 1/Sunset");
    }
}
