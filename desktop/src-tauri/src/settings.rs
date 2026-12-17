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
    pub tts_voice: String,
    pub echo_guard_enabled: bool,
    pub voice_default_migrated: bool,
    pub ptt_shortcut: String,
    pub open_shortcut: String,
    pub mute_shortcut: String,
    pub wake_word_enabled: bool,
    pub wake_phrase: String,
    pub pause_phrase: String,
    pub floating_hud_enabled: bool,
    pub always_on_top: bool,
    pub display_id: u32,
    pub microphone_id: Option<String>,
    pub private_app: Option<String>,
    pub app_notes_enabled: bool,
    pub memory_enabled: bool,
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
            speak_replies: true,
            tts_voice: "Kore".into(),
            echo_guard_enabled: true,
            voice_default_migrated: true,
            ptt_shortcut: "ctrl+space".into(),
            open_shortcut: "ctrl+shift+f".into(),
            mute_shortcut: "ctrl+shift+m".into(),
            wake_word_enabled: true,
            wake_phrase: "hey freefall".into(),
            pause_phrase: "freefall pause".into(),
            floating_hud_enabled: true,
            always_on_top: false,
            display_id: 1,
            microphone_id: None,
            private_app: None,
            app_notes_enabled: true,
            memory_enabled: true,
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

pub fn memory_path() -> PathBuf {
    home_dir().join(".freefall").join("memory.json")
}

pub fn routines_path() -> PathBuf {
    home_dir().join(".freefall").join("routines.json")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedRoutine {
    pub name: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub plan: serde_json::Value,
}

fn default_true() -> bool {
    true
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
    if !s.voice_default_migrated {
        s.speak_replies = true;
        s.voice_default_migrated = true;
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

pub fn load_memory() -> Vec<String> {
    let path = memory_path();
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    if let Ok(list) = serde_json::from_str::<Vec<String>>(&raw) {
        return list;
    }
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw)
        && let Some(arr) = val.get("facts").and_then(|v| v.as_array())
    {
        return arr
            .iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect();
    }
    Vec::new()
}

pub fn save_memory(facts: &[String]) -> Result<(), String> {
    let path = memory_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("memory dir: {e}"))?;
    }
    let cleaned: Vec<String> = facts
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let text =
        serde_json::to_string_pretty(&cleaned).map_err(|e| format!("serialize memory: {e}"))?;
    std::fs::write(&path, text).map_err(|e| format!("write memory: {e}"))
}

/// Format saved memory facts into the plain-text string expected by `memory.set` (<= 2000 chars).
pub fn format_memory_wire(facts: &[String], enabled: bool) -> String {
    if !enabled {
        return String::new();
    }
    let joined = facts
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|s| format!("- {s}"))
        .collect::<Vec<_>>()
        .join("\n");
    joined.chars().take(2000).collect()
}

pub fn load_routines() -> Vec<SavedRoutine> {
    let path = routines_path();
    std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save_routines(routines: &[SavedRoutine]) -> Result<(), String> {
    let path = routines_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("routines dir: {e}"))?;
    }
    let text =
        serde_json::to_string_pretty(routines).map_err(|e| format!("serialize routines: {e}"))?;
    std::fs::write(&path, text).map_err(|e| format!("write routines: {e}"))
}

/// Convert enabled saved routines to the `routines.set` wire entries (`{name, plan}`).
pub fn routines_wire(routines: &[SavedRoutine]) -> Vec<serde_json::Value> {
    routines
        .iter()
        .filter(|r| r.enabled && !r.name.trim().is_empty())
        .take(32)
        .map(|r| {
            serde_json::json!({
                "name": r.name.trim(),
                "plan": r.plan,
            })
        })
        .collect()
}
