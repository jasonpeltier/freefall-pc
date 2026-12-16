//! Persistent user settings (`%APPDATA%\Freefall\settings.json`) and
//! per-app notes (`~/.freefall/app-notes.json`, shared with the CLI).
//! Never stores API keys (those live in Windows Credential Manager).

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    pub onboarding_done: bool,
    pub disclosure_accepted: bool,
    pub provider: String,
    pub decider: String,
    pub stt: String,
    pub live_provider: String,
    pub mode: String,
    pub drive_allowed: bool,
    pub confirmations: bool,
    pub speak_replies: bool,
    pub ptt_shortcut: String,
    pub private_app: Option<String>,
    pub app_notes_enabled: bool,
    pub overlay_enabled: bool,
    pub draw_visible_to_model: bool,
    pub capture_max_width: u32,
    pub media_resolution: String,
    pub auto_start_brain: bool,
    pub brain_port: u16,
}

impl Default for AppSettings {
    fn default() -> Self {
        AppSettings {
            onboarding_done: false,
            disclosure_accepted: false,
            provider: "fake:demo".into(),
            decider: "local".into(),
            stt: "openai:gpt-4o-mini-transcribe".into(),
            live_provider: "gemini-live:gemini-4-live".into(),
            mode: "dry-run".into(),
            drive_allowed: false,
            confirmations: true,
            speak_replies: false,
            ptt_shortcut: "ctrl+space".into(),
            private_app: None,
            app_notes_enabled: true,
            overlay_enabled: true,
            draw_visible_to_model: true,
            capture_max_width: 1024,
            media_resolution: "medium".into(),
            auto_start_brain: true,
            brain_port: 8765,
        }
    }
}

pub fn settings_path() -> PathBuf {
    if let Ok(appdata) = std::env::var("APPDATA")
        && !appdata.is_empty()
    {
        return PathBuf::from(appdata)
            .join("Freefall")
            .join("settings.json");
    }
    home_dir().join(".freefall").join("desktop-settings.json")
}

pub fn app_notes_path() -> PathBuf {
    home_dir().join(".freefall").join("app-notes.json")
}

fn home_dir() -> PathBuf {
    std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."))
}

pub fn load_settings() -> AppSettings {
    let path = settings_path();
    let mut s: AppSettings = std::fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    let mut migrated = false;
    if s.live_provider == "gemini-live:gemini-3.1-flash-live" {
        s.live_provider = "gemini-live:gemini-4-live".into();
        migrated = true;
    }
    if s.provider == "anthropic:claude-haiku-5.5" {
        s.provider = "anthropic:claude-haiku-5-5".into();
        migrated = true;
    }
    if s.provider == "openai:gpt-5-mini" {
        s.provider = "openai:gpt-6-luna".into();
        migrated = true;
    }
    if migrated {
        let _ = save_settings(&s);
    }
    s
}

pub fn save_settings(s: &AppSettings) -> Result<(), String> {
    let path = settings_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("settings dir: {e}"))?;
    }
    let text = serde_json::to_string_pretty(s).map_err(|e| format!("serialize settings: {e}"))?;
    std::fs::write(&path, text).map_err(|e| format!("write settings: {e}"))
}

pub fn load_app_notes() -> BTreeMap<String, Vec<String>> {
    let path = app_notes_path();
    std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save_app_notes(notes: &BTreeMap<String, Vec<String>>) -> Result<(), String> {
    let path = app_notes_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("app-notes dir: {e}"))?;
    }
    let text = serde_json::to_string_pretty(notes).map_err(|e| format!("serialize notes: {e}"))?;
    std::fs::write(&path, text).map_err(|e| format!("write notes: {e}"))
}
