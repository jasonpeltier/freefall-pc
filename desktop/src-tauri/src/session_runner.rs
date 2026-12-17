//! Persistent background Rust session runner that embeds the real
//! `freefall-client-core` + `freefall-windows` backends (WGC screen capture,
//! UI Automation, Background/Drive input, WinLauncher, WASAPI mic/voice,
//! SAPI 5 TTS, and WH_KEYBOARD_LL Esc-twice + global push-to-talk).

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use freefall_client_core::draw::{HudPill, OverlayAction};
use freefall_client_core::privacy::CaptureScope;
use freefall_client_core::protocol::{BrainEvent, ConfirmRequest, Mode};
use freefall_client_core::safety::ConfirmPolicy;
use freefall_client_core::transport::WsTransport;
use freefall_client_core::{Client, ClientConfig};
use serde::Serialize;
use tauri::{AppHandle, Emitter};

use crate::settings::AppSettings;

#[derive(Debug, Clone, Serialize)]
pub struct DisplayView {
    pub id: u32,
    pub width: u32,
    pub height: u32,
    pub is_primary: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct MicView {
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct PendingConfirmView {
    pub confirm_id: String,
    pub summary: String,
    pub countdown_s: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct FeedItem {
    pub kind: String,
    pub text: String,
    pub ok: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SessionSnapshot {
    pub connected: bool,
    pub status_label: String,
    pub mode: String,
    pub provider: String,
    pub decider: String,
    pub private_app: Option<String>,
    pub live_on: bool,
    pub live_muted: bool,
    pub ptt_active: bool,
    pub mic_level: f32,
    pub voice_local: bool,
    pub draw_count: usize,
    pub pending_confirm: Option<PendingConfirmView>,
    pub last_routine_candidate: Option<serde_json::Value>,
    pub feed: Vec<FeedItem>,
    pub last_error: Option<String>,
}

impl Default for SessionSnapshot {
    fn default() -> Self {
        SessionSnapshot {
            connected: false,
            status_label: "Disconnected".into(),
            mode: "dry-run".into(),
            provider: "fake:demo".into(),
            decider: "local".into(),
            private_app: None,
            live_on: false,
            live_muted: false,
            ptt_active: false,
            mic_level: 0.0,
            voice_local: false,
            draw_count: 0,
            pending_confirm: None,
            last_routine_candidate: None,
            feed: Vec::new(),
            last_error: None,
        }
    }
}

pub enum SessionCmd {
    Connect {
        settings: Box<AppSettings>,
        ws_url: String,
        owner_proof: Option<(String, String, String)>,
    },
    SendText(String),
    RunRoutine(String),
    SyncMemory(String),
    SyncRoutines(Vec<serde_json::Value>),
    Confirm {
        confirm_id: String,
        approved: bool,
    },
    SetLive(bool),
    SetLiveMuted(bool),
    TestVoice,
    ClearDrawings,
    DemoOverlay,
    StopNow,
    Disconnect,
    Shutdown,
}

pub struct SessionHandle {
    tx: Sender<SessionCmd>,
    snapshot: Arc<Mutex<SessionSnapshot>>,
}

impl SessionHandle {
    pub fn spawn(app: AppHandle) -> Self {
        let (tx, rx) = mpsc::channel();
        let snapshot = Arc::new(Mutex::new(SessionSnapshot::default()));
        let snap_ref = snapshot.clone();
        thread::Builder::new()
            .name("freefall-desktop-session".into())
            .spawn(move || session_loop(app, rx, snap_ref))
            .expect("spawn desktop session thread");
        SessionHandle { tx, snapshot }
    }

    pub fn send(&self, cmd: SessionCmd) {
        let _ = self.tx.send(cmd);
    }

    pub fn snapshot(&self) -> SessionSnapshot {
        self.snapshot.lock().map(|s| s.clone()).unwrap_or_default()
    }
}

impl Drop for SessionHandle {
    fn drop(&mut self) {
        let _ = self.tx.send(SessionCmd::Shutdown);
    }
}

/// List currently visible Windows apps eligible for Private mode.
pub fn list_running_apps() -> Vec<String> {
    #[cfg(windows)]
    {
        use freefall_windows::win::probe;

        let mut names = BTreeSet::new();
        for (_, w) in probe::windows() {
            if let Some(path) = probe::image_path(w.owner.pid)
                && let Some(stem) = Path::new(&path).file_stem().and_then(|s| s.to_str())
            {
                let low = stem.to_ascii_lowercase();
                if matches!(
                    low.as_str(),
                    "windowsterminal"
                        | "freefall-desktop"
                        | "applicationframehost"
                        | "explorer"
                        | "shellexperiencehost"
                ) {
                    continue;
                }
                names.insert(stem.to_string());
            }
        }
        names.into_iter().collect()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

/// List active Windows monitors for full-screen display selection.
pub fn list_displays() -> Vec<DisplayView> {
    #[cfg(windows)]
    {
        freefall_windows::win::capture::list_displays()
            .into_iter()
            .map(|d| DisplayView {
                id: d.id,
                width: d.width_pt.round().max(1.0) as u32,
                height: d.height_pt.round().max(1.0) as u32,
                is_primary: d.id == 1,
            })
            .collect()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

/// List active Windows WASAPI microphone capture devices.
pub fn list_microphones() -> Vec<MicView> {
    #[cfg(windows)]
    {
        freefall_windows::win::audio::list_microphones()
            .into_iter()
            .map(|m| MicView {
                id: m.id,
                name: m.name,
                is_default: m.is_default,
            })
            .collect()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

fn push_feed(snap: &mut SessionSnapshot, kind: &str, text: String, ok: Option<bool>) {
    if snap.feed.len() >= 80 {
        snap.feed.remove(0);
    }
    snap.feed.push(FeedItem {
        kind: kind.to_string(),
        text,
        ok,
    });
}

fn emit_snapshot(app: &AppHandle, shared: &Arc<Mutex<SessionSnapshot>>, snap: &SessionSnapshot) {
    if let Ok(mut g) = shared.lock() {
        *g = snap.clone();
    }
    let _ = app.emit("freefall:state", snap);
}

fn confirm_view(r: &ConfirmRequest) -> PendingConfirmView {
    PendingConfirmView {
        confirm_id: r.confirm_id.clone(),
        summary: r.summary.clone(),
        countdown_s: r.countdown_s,
    }
}

#[cfg(windows)]
fn session_loop(app: AppHandle, rx: Receiver<SessionCmd>, shared: Arc<Mutex<SessionSnapshot>>) {
    use freefall_windows::hooks::{self, PttEvent, PttShortcut};
    use freefall_windows::win;
    use freefall_windows::win::audio::MicCapture;
    use freefall_windows::win::monitor::{self, Monitor};

    use crate::wake_word::{WakeWordWatcher, matches_pause_phrase};

    if let Err(e) = win::init() {
        let mut snap = SessionSnapshot {
            last_error: Some(format!("Windows init failed: {e}")),
            ..Default::default()
        };
        snap.status_label = "Error".into();
        emit_snapshot(&app, &shared, &snap);
        return;
    }

    let mut snap = SessionSnapshot::default();
    let mut active_client: Option<Client<WsTransport>> = None;
    let mut active_monitor: Option<Monitor> = None;
    let mut active_mic: Option<MicCapture> = None;
    let mut active_wake: Option<WakeWordWatcher> = None;
    let mut active_settings = AppSettings::default();
    let mut last_frame = Instant::now();
    let mut last_level_emit = Instant::now();
    let mut seen_results = 0usize;
    let mut seen_said = 0usize;
    let mut seen_logs = 0usize;

    let build_hud = |snap: &SessionSnapshot, settings: &AppSettings| -> Option<HudPill> {
        if !settings.floating_hud_enabled || !snap.connected {
            return None;
        }
        if snap.live_on {
            let mute_key = match settings.mute_shortcut.as_str() {
                "ctrl+alt+m" => "Ctrl+Alt+M",
                "off" => "click Resume",
                _ => "Ctrl+Shift+M",
            };
            if snap.live_muted {
                let subtitle = if settings.wake_word_enabled {
                    format!("Say \"{}\" or {mute_key}", settings.wake_phrase)
                } else {
                    format!("Press {mute_key} to resume")
                };
                return Some(HudPill {
                    title: "Freefall · Paused".into(),
                    subtitle,
                    paused: true,
                    live: true,
                    mic_level: 0.0,
                });
            }
            return Some(HudPill {
                title: "Freefall · Live".into(),
                subtitle: format!("Say \"{}\" or {mute_key} to pause", settings.pause_phrase),
                paused: false,
                live: true,
                mic_level: snap.mic_level,
            });
        }
        if snap.ptt_active
            || matches!(
                snap.status_label.as_str(),
                "Listening" | "Thinking" | "Working"
            )
        {
            return Some(HudPill {
                title: format!("Freefall · {}", snap.status_label),
                subtitle: "Esc ×2 stops everything".into(),
                paused: false,
                live: false,
                mic_level: snap.mic_level,
            });
        }
        None
    };

    let apply_live_muted = |muted: bool,
                            c: &mut Client<WsTransport>,
                            active_mic: &mut Option<MicCapture>,
                            active_wake: &mut Option<WakeWordWatcher>,
                            snap: &mut SessionSnapshot,
                            settings: &AppSettings| {
        if !snap.live_on {
            return;
        }
        if muted {
            *active_mic = None;
            c.stop_voice();
            snap.live_muted = true;
            snap.mic_level = 0.0;
            snap.status_label = "Paused".into();
            if settings.speak_replies {
                c.speak_local("Paused");
            }
            if settings.wake_word_enabled && active_wake.is_none() {
                match WakeWordWatcher::start(&settings.wake_phrase) {
                    Ok(w) => *active_wake = Some(w),
                    Err(e) => {
                        push_feed(snap, "system", format!("Wake word unavailable: {e}"), None)
                    }
                }
            }
            push_feed(
                snap,
                "system",
                "Live listening paused (mic muted)".into(),
                None,
            );
        } else {
            *active_wake = None;
            match MicCapture::start_device(settings.microphone_id.as_deref()) {
                Ok(mic) => {
                    *active_mic = Some(mic);
                    snap.live_muted = false;
                    snap.status_label = "Live".into();
                    if settings.speak_replies {
                        c.speak_local("Listening");
                    }
                    push_feed(snap, "system", "Live listening resumed".into(), Some(true));
                }
                Err(e) => {
                    snap.last_error = Some(e);
                }
            }
        }
        c.set_hud(build_hud(snap, settings));
    };

    loop {
        // 1. Drain commands from UI without blocking when connected.
        loop {
            let cmd = if active_client.is_some() {
                match rx.try_recv() {
                    Ok(c) => Some(c),
                    Err(mpsc::TryRecvError::Empty) => None,
                    Err(mpsc::TryRecvError::Disconnected) => return,
                }
            } else {
                match rx.recv_timeout(Duration::from_millis(100)) {
                    Ok(c) => Some(c),
                    Err(mpsc::RecvTimeoutError::Timeout) => None,
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                }
            };
            let Some(cmd) = cmd else { break };
            match cmd {
                SessionCmd::Shutdown => return,
                SessionCmd::Disconnect => {
                    active_mic = None;
                    active_wake = None;
                    active_client = None;
                    active_monitor = None;
                    snap.connected = false;
                    snap.live_on = false;
                    snap.live_muted = false;
                    snap.ptt_active = false;
                    snap.mic_level = 0.0;
                    snap.pending_confirm = None;
                    snap.status_label = "Disconnected".into();
                    emit_snapshot(&app, &shared, &snap);
                }
                SessionCmd::Connect {
                    settings,
                    ws_url,
                    owner_proof,
                } => {
                    active_mic = None;
                    active_wake = None;
                    active_client = None;
                    active_monitor = None;
                    active_settings = *settings.clone();
                    seen_results = 0;
                    seen_said = 0;
                    seen_logs = 0;
                    snap.last_error = None;
                    snap.pending_confirm = None;
                    snap.live_on = false;
                    snap.live_muted = false;
                    snap.ptt_active = false;
                    snap.mode = settings.mode.clone();
                    snap.provider = settings.provider.clone();
                    snap.decider = settings.decider.clone();
                    snap.private_app = settings.private_app.clone();
                    snap.status_label = "Connecting...".into();
                    emit_snapshot(&app, &shared, &snap);

                    let mode = Mode::parse(&settings.mode).unwrap_or(Mode::DryRun);
                    let effective_mode = if mode == Mode::Drive && !settings.drive_allowed {
                        Mode::DryRun
                    } else {
                        mode
                    };

                    let target = match settings.private_app.as_deref() {
                        Some(name) if !name.trim().is_empty() => match win::find_target(name) {
                            Ok(t) => Some(t),
                            Err(e) => {
                                snap.connected = false;
                                snap.status_label = "Error".into();
                                snap.last_error = Some(e);
                                emit_snapshot(&app, &shared, &snap);
                                continue;
                            }
                        },
                        _ => None,
                    };

                    let shortcut = if settings.ptt_shortcut == "ctrl+shift+space" {
                        PttShortcut::ctrl_shift_space()
                    } else {
                        PttShortcut::ctrl_space()
                    };
                    let open_shortcut = PttShortcut::parse_open(&settings.open_shortcut)
                        .filter(|open| *open != shortcut);
                    let mute_shortcut = PttShortcut::parse_mute(&settings.mute_shortcut)
                        .filter(|mute| *mute != shortcut && Some(*mute) != open_shortcut);
                    let monitor = match Monitor::start_with_all_shortcuts(
                        Some(shortcut),
                        open_shortcut,
                        mute_shortcut,
                    ) {
                        Ok(m) => m,
                        Err(e) => {
                            snap.connected = false;
                            snap.status_label = "Error".into();
                            snap.last_error = Some(e);
                            emit_snapshot(&app, &shared, &snap);
                            continue;
                        }
                    };

                    let brain_port: u16 = ws_url
                        .strip_prefix("ws://127.0.0.1:")
                        .and_then(|s| s.split('/').next())
                        .and_then(|p| p.parse().ok())
                        .unwrap_or(settings.brain_port);
                    let neural_tts: Option<win::audio::NeuralTtsFn> =
                        if settings.tts_voice.eq_ignore_ascii_case("sapi") {
                            None
                        } else {
                            let voice = settings.tts_voice.clone();
                            Some(Arc::new(move |text, epoch, generation, on_pcm| {
                                crate::brain_manager::stream_neural_tts(
                                    brain_port, &voice, text, epoch, generation, on_pcm,
                                )
                            }))
                        };
                    let backends = match win::backends_with_tts(
                        target,
                        effective_mode == Mode::Background,
                        true, // always ready to speak when speak_replies or Live is turned on
                        settings.overlay_enabled,
                        settings.draw_visible_to_model,
                        settings.capture_max_width.clamp(320, 1920),
                        neural_tts,
                    ) {
                        Ok(b) => b,
                        Err(e) => {
                            snap.connected = false;
                            snap.status_label = "Error".into();
                            snap.last_error = Some(e);
                            emit_snapshot(&app, &shared, &snap);
                            continue;
                        }
                    };

                    let mut cfg = ClientConfig::new(freefall_windows::CLIENT_NAME);
                    cfg.mode = effective_mode;
                    cfg.drive_consent = effective_mode == Mode::Drive && settings.drive_allowed;
                    cfg.confirm = ConfirmPolicy::Interactive;
                    cfg.enable_live = true;
                    cfg.enable_routines = true;
                    cfg.speak_replies = settings.speak_replies;
                    cfg.confirmations = Some(settings.confirmations);
                    cfg.app_notes = Some(settings.app_notes_enabled);
                    cfg.scope = CaptureScope::FullScreen {
                        display: settings.display_id.max(1),
                    };
                    let expected_brain_proof =
                        if let Some((nonce, app_proof, brain_proof)) = owner_proof {
                            cfg.owner_nonce = Some(nonce);
                            cfg.owner_proof = Some(app_proof);
                            Some(brain_proof)
                        } else {
                            None
                        };
                    if let (Some(name), Some(binding)) = (settings.private_app.as_ref(), target) {
                        let display = match backends.capture.displays().as_slice() {
                            [] => 1,
                            [only] => only.id,
                            displays => freefall_client_core::privacy::private_display(
                                binding,
                                displays,
                                &backends.capture.windows(),
                            )
                            .unwrap_or(1),
                        };
                        cfg.scope = CaptureScope::Private {
                            display,
                            binding,
                            name: name.clone(),
                        };
                    }

                    let transport = match WsTransport::connect(&ws_url, Duration::from_secs(5)) {
                        Ok(t) => t,
                        Err(e) => {
                            snap.connected = false;
                            snap.status_label = "Disconnected".into();
                            snap.last_error = Some(e);
                            emit_snapshot(&app, &shared, &snap);
                            continue;
                        }
                    };

                    let mut client = Client::new(cfg, transport, backends);
                    match client.start(Duration::from_secs(5)) {
                        Ok(created) => {
                            if let Some(expected) = expected_brain_proof
                                && created.owner_proof.as_deref() != Some(expected.as_str())
                            {
                                snap.connected = false;
                                snap.status_label = "Error".into();
                                snap.last_error = Some("Brain owner-token proof mismatch".into());
                                emit_snapshot(&app, &shared, &snap);
                                continue;
                            }
                            snap.connected = true;
                            snap.mode = effective_mode.as_str().to_string();
                            snap.provider = created.provider.unwrap_or(settings.provider.clone());
                            snap.decider = created.decider.unwrap_or(settings.decider.clone());
                            snap.voice_local = created.voice_local.unwrap_or(false);
                            snap.status_label = "Idle".into();
                            let connected_msg =
                                format!("Connected ({} / {})", snap.provider, snap.decider);
                            push_feed(&mut snap, "system", connected_msg, Some(true));
                            let mem_wire = crate::settings::format_memory_wire(
                                &crate::settings::load_memory(),
                                settings.memory_enabled,
                            );
                            if !mem_wire.is_empty() {
                                let _ = client.send_memory(&mem_wire);
                            }
                            let routines_wire =
                                crate::settings::routines_wire(&crate::settings::load_routines());
                            if !routines_wire.is_empty() {
                                let _ = client.send_routines(&routines_wire);
                            }
                            if let Err(e) = client.capture_once() {
                                snap.last_error = Some(e);
                            }
                            last_frame = Instant::now();
                            active_monitor = Some(monitor);
                            active_client = Some(client);
                            emit_snapshot(&app, &shared, &snap);
                        }
                        Err(e) => {
                            snap.connected = false;
                            snap.status_label = "Disconnected".into();
                            snap.last_error = Some(e);
                            emit_snapshot(&app, &shared, &snap);
                        }
                    }
                }
                SessionCmd::SendText(text) => {
                    let trimmed = text.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    if let Some(c) = active_client.as_mut() {
                        push_feed(&mut snap, "user", trimmed.to_string(), None);
                        snap.status_label = "Thinking".into();
                        let _ = c.capture_once();
                        last_frame = Instant::now();
                        if let Err(e) = c.send_text(trimmed) {
                            snap.last_error = Some(e);
                        }
                        emit_snapshot(&app, &shared, &snap);
                    } else {
                        snap.last_error = Some("Not connected to the brain yet".into());
                        emit_snapshot(&app, &shared, &snap);
                    }
                }
                SessionCmd::RunRoutine(name) => {
                    let trimmed = name.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    if let Some(c) = active_client.as_mut() {
                        let prompt = format!("run {trimmed}");
                        push_feed(&mut snap, "routine", prompt.clone(), None);
                        snap.status_label = "Working".into();
                        let _ = c.capture_once();
                        last_frame = Instant::now();
                        if let Err(e) = c.send_text_routine(&prompt, true) {
                            snap.last_error = Some(e);
                        }
                        emit_snapshot(&app, &shared, &snap);
                    } else {
                        snap.last_error = Some("Not connected to the brain yet".into());
                        emit_snapshot(&app, &shared, &snap);
                    }
                }
                SessionCmd::SyncMemory(text) => {
                    if let Some(c) = active_client.as_mut()
                        && let Err(e) = c.send_memory(&text)
                    {
                        snap.last_error = Some(e);
                        emit_snapshot(&app, &shared, &snap);
                    }
                }
                SessionCmd::SyncRoutines(routines) => {
                    if let Some(c) = active_client.as_mut()
                        && let Err(e) = c.send_routines(&routines)
                    {
                        snap.last_error = Some(e);
                        emit_snapshot(&app, &shared, &snap);
                    }
                }
                SessionCmd::Confirm {
                    confirm_id,
                    approved,
                } => {
                    if let Some(c) = active_client.as_mut() {
                        if let Err(e) = c.reply_confirm(&confirm_id, approved) {
                            snap.last_error = Some(e);
                        }
                        snap.pending_confirm = c.pending_confirm.as_ref().map(confirm_view);
                        push_feed(
                            &mut snap,
                            "confirm",
                            if approved {
                                "Approved action".into()
                            } else {
                                "Cancelled action".into()
                            },
                            Some(approved),
                        );
                        emit_snapshot(&app, &shared, &snap);
                    }
                }
                SessionCmd::SetLive(on) => {
                    if let Some(c) = active_client.as_mut() {
                        if on {
                            active_wake = None;
                            match c.start_live(
                                Some(active_settings.live_provider.clone()),
                                active_settings.speak_replies,
                            ) {
                                Ok(()) => match MicCapture::start_device(
                                    active_settings.microphone_id.as_deref(),
                                ) {
                                    Ok(mic) => {
                                        active_mic = Some(mic);
                                        snap.live_on = true;
                                        snap.live_muted = false;
                                        snap.status_label = "Live".into();
                                        push_feed(
                                            &mut snap,
                                            "system",
                                            "Live mode started".into(),
                                            Some(true),
                                        );
                                        c.set_hud(build_hud(&snap, &active_settings));
                                    }
                                    Err(e) => {
                                        let _ = c.stop_live();
                                        snap.last_error = Some(e);
                                    }
                                },
                                Err(e) => snap.last_error = Some(e),
                            }
                        } else {
                            active_mic = None;
                            active_wake = None;
                            let _ = c.stop_live();
                            snap.live_on = false;
                            snap.live_muted = false;
                            snap.mic_level = 0.0;
                            snap.status_label = "Idle".into();
                            c.set_hud(None);
                            push_feed(&mut snap, "system", "Live mode stopped".into(), None);
                        }
                        emit_snapshot(&app, &shared, &snap);
                    }
                }
                SessionCmd::SetLiveMuted(muted) => {
                    if let Some(c) = active_client.as_mut()
                        && snap.live_on
                        && snap.live_muted != muted
                    {
                        apply_live_muted(
                            muted,
                            c,
                            &mut active_mic,
                            &mut active_wake,
                            &mut snap,
                            &active_settings,
                        );
                        emit_snapshot(&app, &shared, &snap);
                    }
                }
                SessionCmd::TestVoice => {
                    if let Some(c) = active_client.as_mut() {
                        c.speak_local("Hey! Freefall neural voice is active and ready to help.");
                    } else {
                        std::thread::spawn(|| {
                            use freefall_client_core::backend::VoiceOut;
                            if let Ok(mut voice) = win::audio::WinVoiceOut::start() {
                                voice.speak("Freefall offline voice output is working.");
                                std::thread::sleep(Duration::from_millis(3_500));
                            }
                        });
                    }
                }
                SessionCmd::ClearDrawings => {
                    if let Some(c) = active_client.as_mut() {
                        let _ = c.clear_drawings(true);
                        snap.draw_count = c.draw_count();
                        emit_snapshot(&app, &shared, &snap);
                    }
                }
                SessionCmd::DemoOverlay => {
                    let visible = active_settings.draw_visible_to_model;
                    std::thread::spawn(move || {
                        if let Ok(mut demo) = win::overlay::WinOverlay::start(visible) {
                            demo.show_demo();
                            std::thread::sleep(Duration::from_millis(8_600));
                        }
                    });
                }
                SessionCmd::StopNow => {
                    active_mic = None;
                    active_wake = None;
                    snap.ptt_active = false;
                    snap.live_on = false;
                    snap.live_muted = false;
                    snap.mic_level = 0.0;
                    if let Some(c) = active_client.as_mut() {
                        let _ = c.stop_now();
                        c.set_hud(None);
                        snap.pending_confirm = None;
                        snap.status_label = "Stopped".into();
                        push_feed(&mut snap, "system", "Stopped by user".into(), None);
                    }
                    emit_snapshot(&app, &shared, &snap);
                }
            }
        }

        // 2. Poll active session: monitor hooks, PTT, mic audio, WebSocket events, periodic frames.
        let mut disconnect_err: Option<String> = None;
        let mut dirty = false;

        if let Some(c) = active_client.as_mut() {
            if let Some(mon) = active_monitor.as_ref() {
                if mon.drain_open_triggered() {
                    crate::toggle_main_window(&app);
                }
                if mon.drain_mute_triggered() && snap.live_on {
                    apply_live_muted(
                        !snap.live_muted,
                        c,
                        &mut active_mic,
                        &mut active_wake,
                        &mut snap,
                        &active_settings,
                    );
                    dirty = true;
                }
                for ev in mon.drain() {
                    if let Err(e) = c.on_user_event(ev) {
                        disconnect_err = Some(e);
                        break;
                    }
                }
                if !snap.live_on {
                    for pev in mon.drain_ptt() {
                        match pev {
                            PttEvent::Pressed => {
                                c.stop_voice();
                                if active_mic.is_none() {
                                    match MicCapture::start_device(
                                        active_settings.microphone_id.as_deref(),
                                    ) {
                                        Ok(mic) => {
                                            active_mic = Some(mic);
                                            snap.ptt_active = true;
                                            snap.status_label = "Listening".into();
                                            dirty = true;
                                        }
                                        Err(e) => {
                                            snap.last_error = Some(e);
                                            dirty = true;
                                        }
                                    }
                                }
                            }
                            PttEvent::Released => {
                                if let Some(mic) = active_mic.take() {
                                    for chunk in mic.stop_and_flush() {
                                        let _ = c.send_audio_chunk(&chunk.pcm16);
                                    }
                                    let _ = c.end_audio();
                                    snap.ptt_active = false;
                                    snap.mic_level = 0.0;
                                    snap.status_label = "Thinking".into();
                                    dirty = true;
                                }
                            }
                        }
                    }
                    // Watchdog: if Space was released while an elevated window had focus, release PTT cleanly.
                    if snap.ptt_active && !monitor::is_vk_physically_down(hooks::VK_SPACE) {
                        if let Some(mic) = active_mic.take() {
                            for chunk in mic.stop_and_flush() {
                                let _ = c.send_audio_chunk(&chunk.pcm16);
                            }
                            let _ = c.end_audio();
                        }
                        snap.ptt_active = false;
                        snap.mic_level = 0.0;
                        snap.status_label = "Thinking".into();
                        dirty = true;
                    }
                }
            }

            // Offline local wake-word check while Live is paused/muted.
            if snap.live_on
                && snap.live_muted
                && active_wake
                    .as_ref()
                    .is_some_and(WakeWordWatcher::poll_triggered)
            {
                apply_live_muted(
                    false,
                    c,
                    &mut active_mic,
                    &mut active_wake,
                    &mut snap,
                    &active_settings,
                );
                dirty = true;
            }

            // Process clicks on the floating top-center HUD pill (Pause/Resume, Stop).
            for act in c.drain_hud_actions() {
                match act {
                    OverlayAction::HudToggleMute if snap.live_on => {
                        apply_live_muted(
                            !snap.live_muted,
                            c,
                            &mut active_mic,
                            &mut active_wake,
                            &mut snap,
                            &active_settings,
                        );
                        dirty = true;
                    }
                    OverlayAction::HudStop => {
                        active_mic = None;
                        active_wake = None;
                        snap.ptt_active = false;
                        snap.live_on = false;
                        snap.live_muted = false;
                        snap.mic_level = 0.0;
                        let _ = c.stop_now();
                        c.set_hud(None);
                        snap.pending_confirm = None;
                        snap.status_label = "Stopped".into();
                        push_feed(
                            &mut snap,
                            "system",
                            "Stopped from floating HUD".into(),
                            None,
                        );
                        dirty = true;
                    }
                    _ => {}
                }
            }

            if let Some(mic) = active_mic.as_ref() {
                let suppress_echo = snap.live_on
                    && active_settings.echo_guard_enabled
                    && win::audio::voice_output_active();
                let mut latest_level = None;
                for chunk in mic.drain() {
                    if suppress_echo {
                        latest_level = Some(0.0);
                        continue;
                    }
                    latest_level = Some(chunk.level);
                    if let Err(e) = c.send_audio_chunk(&chunk.pcm16) {
                        disconnect_err = Some(e);
                        break;
                    }
                }
                if let Some(lvl) = latest_level
                    && last_level_emit.elapsed() >= Duration::from_millis(80)
                {
                    snap.mic_level = lvl;
                    c.set_companion_mic_level(lvl);
                    last_level_emit = Instant::now();
                    dirty = true;
                }
            }

            if disconnect_err.is_none() {
                match c.pump(Duration::from_millis(25)) {
                    Ok(Some(ev)) => match ev {
                        BrainEvent::Label(l) => {
                            if snap.status_label != l.label {
                                snap.status_label = l.label;
                                dirty = true;
                            }
                        }
                        BrainEvent::LiveState(st) => {
                            snap.live_on = st.on;
                            if !st.on {
                                active_mic = None;
                                active_wake = None;
                                snap.live_muted = false;
                                snap.mic_level = 0.0;
                                c.set_hud(None);
                            }
                            if let Some(err) = st.error {
                                snap.last_error = Some(err);
                            }
                            dirty = true;
                        }
                        BrainEvent::LiveTranscript(t) => {
                            let is_user = t.role == "user";
                            let is_agent = t.role == "agent";
                            let text_for_checks = t.text.clone();
                            let kind = format!("live-{}", t.role);
                            let finalized = t.is_final.unwrap_or(false);
                            if let Some(last) = snap.feed.last_mut()
                                && last.kind == kind
                                && last.ok != Some(true)
                            {
                                last.text = t.text;
                                if finalized {
                                    last.ok = Some(true);
                                }
                            } else {
                                push_feed(
                                    &mut snap,
                                    &kind,
                                    t.text,
                                    if finalized { Some(true) } else { None },
                                );
                            }
                            // Hands-free voice pause phrase in Live mode.
                            if is_user
                                && snap.live_on
                                && !snap.live_muted
                                && matches_pause_phrase(
                                    &text_for_checks,
                                    &active_settings.pause_phrase,
                                )
                            {
                                apply_live_muted(
                                    true,
                                    c,
                                    &mut active_mic,
                                    &mut active_wake,
                                    &mut snap,
                                    &active_settings,
                                );
                            }
                            // TTS fallback if Live returned finalized text without audio bytes.
                            if is_agent
                                && finalized
                                && active_settings.speak_replies
                                && !snap.live_muted
                                && !c.spoke_this_turn()
                            {
                                c.speak_local(&text_for_checks);
                            }
                            dirty = true;
                        }
                        BrainEvent::Error(e) => {
                            snap.last_error = Some(format!("{}: {}", e.code, e.message));
                            push_feed(
                                &mut snap,
                                "error",
                                format!("{}: {}", e.code, e.message),
                                Some(false),
                            );
                            dirty = true;
                        }
                        BrainEvent::ConfirmRequest(_) => {
                            snap.pending_confirm = c.pending_confirm.as_ref().map(confirm_view);
                            dirty = true;
                        }
                        BrainEvent::TaskUpdated(t) => {
                            if let Some(routine) = t.routine {
                                snap.last_routine_candidate = Some(routine);
                                dirty = true;
                            }
                            if matches!(t.state.as_str(), "done" | "stopped") {
                                snap.status_label = if t.state == "done" {
                                    "Done".into()
                                } else {
                                    "Stopped".into()
                                };
                                push_feed(
                                    &mut snap,
                                    "task",
                                    format!("{}: {}", t.state, t.title),
                                    Some(t.state == "done"),
                                );
                                dirty = true;
                            }
                        }
                        _ => {}
                    },
                    Ok(None) => {}
                    Err(e) => disconnect_err = Some(e),
                }
            }

            // Mirror newly appended `said`, `results`, and `log` entries into UI feed.
            while seen_said < c.said.len() {
                push_feed(&mut snap, "say", c.said[seen_said].clone(), None);
                seen_said += 1;
                dirty = true;
            }
            while seen_results < c.results.len() {
                let r = &c.results[seen_results];
                let summary = match &r.error {
                    Some(e) => format!("{} failed: {e}", r.cmd_id),
                    None => {
                        let via = r
                            .observed
                            .as_ref()
                            .and_then(|o| o.get("via"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("ok");
                        format!("{} ({via})", r.cmd_id)
                    }
                };
                push_feed(&mut snap, "cmd", summary, Some(r.ok));
                seen_results += 1;
                dirty = true;
            }
            while seen_logs < c.log.len() {
                push_feed(&mut snap, "log", c.log[seen_logs].clone(), None);
                seen_logs += 1;
                dirty = true;
            }
            let new_draw_count = c.draw_count();
            if new_draw_count != snap.draw_count {
                snap.draw_count = new_draw_count;
                dirty = true;
            }
            if snap.pending_confirm.is_some() && c.pending_confirm.is_none() {
                snap.pending_confirm = None;
                dirty = true;
            }
            if c.stopped() && snap.status_label != "Stopped" {
                snap.status_label = "Stopped".into();
                snap.pending_confirm = None;
                active_mic = None;
                active_wake = None;
                snap.live_on = false;
                snap.live_muted = false;
                snap.ptt_active = false;
                c.set_hud(None);
                dirty = true;
            }
            c.set_hud(build_hud(&snap, &active_settings));

            // Refresh screen frame ~1 fps while active or Live.
            let interval = if snap.live_on {
                Duration::from_secs_f64(1.0 / c.live_fps.unwrap_or(1.0).max(0.25))
            } else {
                Duration::from_millis(1200)
            };
            if disconnect_err.is_none()
                && !c.stopped()
                && last_frame.elapsed() >= interval
                && (snap.live_on || matches!(snap.status_label.as_str(), "Thinking" | "Working"))
            {
                let _ = c.capture_once();
                last_frame = Instant::now();
            }
        }

        if let Some(err) = disconnect_err {
            active_mic = None;
            active_wake = None;
            active_client = None;
            active_monitor = None;
            snap.connected = false;
            snap.live_on = false;
            snap.live_muted = false;
            snap.ptt_active = false;
            snap.mic_level = 0.0;
            snap.pending_confirm = None;
            snap.status_label = "Disconnected".into();
            snap.last_error = Some(err);
            dirty = true;
        }

        if dirty {
            emit_snapshot(&app, &shared, &snap);
        }
    }
}

#[cfg(not(windows))]
fn session_loop(_app: AppHandle, rx: Receiver<SessionCmd>, _shared: Arc<Mutex<SessionSnapshot>>) {
    while let Ok(cmd) = rx.recv() {
        if matches!(cmd, SessionCmd::Shutdown) {
            break;
        }
    }
}
