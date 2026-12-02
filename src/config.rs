//! Persistent settings, stored as JSON in %APPDATA%\Handwritten File Loader\config.json.

use crate::catalog::Media;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct SourceFolder {
    pub path: String,
    pub enabled: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Config {
    /// Folders scanned (recursively) for .bin files.
    pub sources: Vec<SourceFolder>,
    /// Show files that live inside a "Used ..." folder.
    pub include_used: bool,
    /// Show files whose name ends in " - Copy".
    pub include_copies: bool,
    /// SD card (.bin) or USB drive (.saf), as picked last time.
    pub media: Media,
    /// Start loading as soon as a card is detected (no button click).
    pub auto_load: bool,
    /// After a successful load, move the source file into a "Used" folder next to it.
    pub move_to_used: bool,
    /// Name of the folder created when `move_to_used` is on and no "Used ..." folder exists yet.
    pub used_folder_name: String,
    /// Drive letters that are never treated as SD cards.
    pub excluded_drives: String,
    /// Drive letter picked for the last batch (pre-highlighted on the choose-drive screen).
    pub card_drive: String,
    /// UI zoom.
    pub zoom: f32,
    /// Shared folder for the error log (one file per computer per month). Empty = local only.
    pub error_log_folder: String,
    /// Which default folders have been added to `sources` (so new defaults reach old configs once).
    /// Missing from older settings files, which must read as 0.
    #[serde(default)]
    pub defaults_version: u32,
}

const WHITE_GLOVE: &str = r"G:\Shared drives\Scribe Workspace\Scribe Master Folder\Mailing Files\White Glove Service";
/// Bump when a new default source folder is added.
/// (3: v0.3.0 wrote 2 without adding White Glove, so check again.)
const DEFAULTS_VERSION: u32 = 3;

impl Default for Config {
    fn default() -> Self {
        let base = r"G:\Shared drives\Scribe Workspace\Scribe Master Folder";
        Self {
            sources: vec![
                SourceFolder { path: format!(r"{base}\Scribe Nurture"), enabled: true },
                SourceFolder { path: format!(r"{base}\Scribe Bulk Nurture"), enabled: true },
                SourceFolder { path: WHITE_GLOVE.into(), enabled: true },
            ],
            include_used: false,
            include_copies: false,
            media: Media::SdCard,
            auto_load: false,
            move_to_used: false,
            used_folder_name: "Used".into(),
            excluded_drives: String::new(),
            card_drive: String::new(),
            zoom: 1.2,
            error_log_folder: crate::errorlog::DEFAULT_FOLDER.into(),
            defaults_version: DEFAULTS_VERSION,
        }
    }
}

pub fn app_dir() -> PathBuf {
    let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    base.join("Handwritten File Loader")
}

fn config_path() -> PathBuf {
    app_dir().join("config.json")
}

impl Config {
    pub fn load() -> Self {
        // One-time move of settings + load log from the app's old name.
        let new_dir = app_dir();
        if !new_dir.exists()
            && let Some(old_dir) = new_dir.parent().map(|p| p.join("SD Card Loader"))
            && old_dir.is_dir()
        {
            let _ = std::fs::rename(&old_dir, &new_dir);
        }
        let Ok(json) = std::fs::read_to_string(config_path()) else { return Config::default() };
        let Some(cfg) = Config::upgraded(&json) else { return Config::default() };
        if !json.contains(&format!("\"defaults_version\": {DEFAULTS_VERSION}")) {
            let _ = cfg.save();
        }
        cfg
    }

    pub fn save(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(app_dir())?;
        let json = serde_json::to_string_pretty(self).expect("config serializes");
        std::fs::write(config_path(), json)
    }

    /// Apply the "new default folders" upgrade to settings read from disk.
    fn upgraded(json: &str) -> Option<Config> {
        let mut cfg: Config = serde_json::from_str(json).ok()?;
        if cfg.defaults_version < 3 && !cfg.sources.iter().any(|s| s.path.eq_ignore_ascii_case(WHITE_GLOVE)) {
            cfg.sources.push(SourceFolder { path: WHITE_GLOVE.into(), enabled: true });
        }
        cfg.defaults_version = cfg.defaults_version.max(DEFAULTS_VERSION);
        Some(cfg)
    }

    pub fn excluded_letters(&self) -> Vec<char> {
        self.excluded_drives
            .chars()
            .filter(|c| c.is_ascii_alphabetic())
            .map(|c| c.to_ascii_uppercase())
            .collect()
    }

    /// The single drive letter to watch, if one is set.
    pub fn card_letter(&self) -> Option<char> {
        self.card_drive.chars().find(|c| c.is_ascii_alphabetic()).map(|c| c.to_ascii_uppercase())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn white_glove_count(c: &Config) -> usize {
        c.sources.iter().filter(|s| s.path == WHITE_GLOVE).count()
    }

    #[test]
    fn old_settings_get_white_glove_once() {
        // Saved by v0.2.x: no defaults_version.
        let old = r#"{"sources":[{"path":"G:\\a","enabled":true}],"auto_load":true,"zoom":1.2}"#;
        let c = Config::upgraded(old).unwrap();
        assert_eq!(white_glove_count(&c), 1);
        assert!(c.auto_load, "other settings are kept");
        assert_eq!(c.defaults_version, DEFAULTS_VERSION);

        // Saved by v0.3.0 with the bug: version 2, folder missing.
        let buggy = r#"{"sources":[{"path":"G:\\a","enabled":true}],"defaults_version":2}"#;
        assert_eq!(white_glove_count(&Config::upgraded(buggy).unwrap()), 1);

        // Already upgraded, and the user removed the folder: leave it removed.
        let removed = r#"{"sources":[{"path":"G:\\a","enabled":true}],"defaults_version":3}"#;
        assert_eq!(white_glove_count(&Config::upgraded(removed).unwrap()), 0);

        // Round trip doesn't add a second copy.
        let again = serde_json::to_string(&c).unwrap();
        assert_eq!(white_glove_count(&Config::upgraded(&again).unwrap()), 1);
    }
}
