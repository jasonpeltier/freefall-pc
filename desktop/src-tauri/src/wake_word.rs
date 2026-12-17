//! Voice pause phrase detection + local offline Windows SAPI 5 wake-word listener.
//!
//! While Live mode is paused/muted (so you can talk to other voice tools like
//! Antigravity without Freefall reacting or burning audio tokens), this module
//! can optionally run Windows' built-in offline `System.Speech` recognizer
//! restricted to a tiny closed grammar of ONLY your wake phrase(s) (e.g.
//! `"hey freefall"`). Audio stays 100% on-device while paused.

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const DEFAULT_PAUSE_PHRASES: &[&str] = &[
    "freefall pause",
    "pause freefall",
    "pause listening",
    "stop listening",
    "freefall sleep",
    "go to sleep",
    "stand by",
    "freefall mute",
    "mute freefall",
];

const DEFAULT_WAKE_PHRASES: &[&str] = &[
    "hey freefall",
    "freefall wake up",
    "freefall resume",
    "freefall listen",
];

/// Normalize spoken transcript text: lowercase alphanumeric words separated by single spaces.
pub fn normalize_spoken(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last_space = true;
    for ch in text.chars() {
        if ch.is_alphanumeric() {
            for low in ch.to_lowercase() {
                out.push(low);
            }
            last_space = false;
        } else if !last_space {
            out.push(' ');
            last_space = true;
        }
    }
    out.trim().to_string()
}

/// Returns `true` when `transcript` contains the user's pause phrase or a
/// built-in pause command (whole-phrase word-boundary match).
pub fn matches_pause_phrase(transcript: &str, custom_pause: &str) -> bool {
    let norm = normalize_spoken(transcript);
    if norm.is_empty() {
        return false;
    }
    let padded = format!(" {norm} ");
    let custom = normalize_spoken(custom_pause);
    if !custom.is_empty() && padded.contains(&format!(" {custom} ")) {
        return true;
    }
    DEFAULT_PAUSE_PHRASES
        .iter()
        .any(|p| padded.contains(&format!(" {p} ")))
}

/// Sanitized closed-grammar wake phrases (only ASCII letters, digits, and single spaces).
pub fn wake_phrases(custom_wake: &str) -> Vec<String> {
    let mut out = Vec::new();
    let push_clean = |raw: &str, list: &mut Vec<String>| {
        let clean: String = normalize_spoken(raw)
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == ' ')
            .collect();
        let trimmed = clean.trim();
        if trimmed.len() >= 4 && !list.iter().any(|x| x == trimmed) {
            list.push(trimmed.to_string());
        }
    };
    push_clean(custom_wake, &mut out);
    for p in DEFAULT_WAKE_PHRASES {
        push_clean(p, &mut out);
    }
    out
}

/// Background offline Windows SAPI 5 closed-grammar wake-word listener.
/// Active ONLY while Live mode is paused/muted and wake-word is enabled.
pub struct WakeWordWatcher {
    child: Option<Child>,
    rx: Receiver<()>,
}

impl WakeWordWatcher {
    /// Start listening locally for `custom_wake` (plus default `"hey freefall"` variants).
    /// Returns `Err` gracefully if Windows Speech Recognition is unavailable.
    pub fn start(custom_wake: &str) -> Result<Self, String> {
        #[cfg(not(windows))]
        {
            let _ = custom_wake;
            Err("offline wake-word listener requires Windows".into())
        }
        #[cfg(windows)]
        {
            let phrases = wake_phrases(custom_wake);
            if phrases.is_empty() {
                return Err("no valid wake phrases".into());
            }
            // Phrases are strictly `[a-z0-9 ]+` from `wake_phrases`, safe inside single quotes.
            let quoted = phrases
                .iter()
                .map(|p| format!("'{p}'"))
                .collect::<Vec<_>>()
                .join(",");
            let script = format!(
                "$ErrorActionPreference='Stop'; \
                 Add-Type -AssemblyName System.Speech; \
                 $rec = New-Object System.Speech.Recognition.SpeechRecognitionEngine; \
                 $rec.SetInputToDefaultAudioDevice(); \
                 $choices = New-Object System.Speech.Recognition.Choices(@({quoted})); \
                 $gb = New-Object System.Speech.Recognition.GrammarBuilder($choices); \
                 $rec.LoadGrammar((New-Object System.Speech.Recognition.Grammar($gb))); \
                 while ($true) {{ \
                   $res = $rec.Recognize([TimeSpan]::FromSeconds(2)); \
                   if ($null -ne $res -and $res.Confidence -ge 0.78) {{ \
                     [Console]::Out.WriteLine('WAKE'); \
                     [Console]::Out.Flush(); \
                   }} \
                 }}"
            );
            use std::os::windows::process::CommandExt;
            let mut cmd = Command::new("powershell.exe");
            cmd.args([
                "-NoProfile",
                "-NonInteractive",
                "-WindowStyle",
                "Hidden",
                "-Command",
                &script,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW);

            let mut child = cmd
                .spawn()
                .map_err(|e| format!("wake-word spawn failed: {e}"))?;
            let stdout = child.stdout.take().ok_or("wake-word stdout missing")?;
            let (tx, rx) = mpsc::channel();
            thread::Builder::new()
                .name("freefall-wake-word".into())
                .spawn(move || {
                    for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                        if line.trim() == "WAKE" && tx.send(()).is_err() {
                            break;
                        }
                    }
                })
                .map_err(|e| format!("wake-word reader: {e}"))?;
            Ok(WakeWordWatcher {
                child: Some(child),
                rx,
            })
        }
    }

    /// Returns `true` if a wake phrase was detected since the last poll.
    pub fn poll_triggered(&self) -> bool {
        let mut hit = false;
        while self.rx.try_recv().is_ok() {
            hit = true;
        }
        hit
    }
}

impl Drop for WakeWordWatcher {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pause_phrase_matches_punctuation_and_custom_phrase() {
        assert!(matches_pause_phrase("Freefall, pause!", "freefall pause"));
        assert!(matches_pause_phrase(
            "Okay, pause listening for a second.",
            ""
        ));
        assert!(matches_pause_phrase(
            "hold on buddy quiet now",
            "buddy quiet"
        ));
        assert!(!matches_pause_phrase(
            "click the pause button on YouTube",
            "freefall pause"
        ));
        assert!(!matches_pause_phrase(
            "talking to Antigravity about code",
            "freefall pause"
        ));
    }

    #[test]
    fn wake_phrases_strip_unsafe_characters_and_deduplicate() {
        let list = wake_phrases("Hey Freefall!! $(calc)");
        assert_eq!(list[0], "hey freefall calc");
        assert!(list.iter().all(|p| {
            p.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == ' ')
        }));
        let dup = wake_phrases("Hey, Freefall!");
        assert_eq!(dup.iter().filter(|p| *p == "hey freefall").count(), 1);
    }
}
