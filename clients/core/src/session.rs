//! One client session with the brain: send frames and element tables, run the
//! brain's commands through the mode gate, answer confirmations and queries.
//!
//! Defaults are the safe ones: dry-run mode (plan, post nothing), full-screen
//! capture unless the user picks Private mode, confirmations denied by a
//! client without UI, Esc twice stops everything.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{Value, json};

use crate::backend::{AxAction, Backends};
use crate::draw::{
    self, CompanionPose, CompanionState, ConfirmPill, DrawBoard, DrawCommand, DrawShape, DrawSpec, HudPill,
    OverlayAction, Rgba, ScreenGeometry,
};
use crate::lines::{self, Line};
use crate::media::{self, MediaKind};
use crate::plan::{self, Mapping};
use crate::privacy::{self, CaptureScope, FrameGuard, TargetBinding};
use crate::protocol::*;
use crate::safety::{self, ConfirmPolicy, Decision, InputArbiter, UserEvent, UserEventKind};
use crate::transport::{Incoming, Transport};

#[derive(Debug, Clone)]
pub struct ClientConfig {
    /// `client` in session.create, e.g. "freefall-windows/0.2".
    pub client_name: String,
    pub mode: Mode,
    pub scope: CaptureScope,
    pub drive_consent: bool,
    pub confirm: ConfirmPolicy,
    /// `platform` in session.create (macos, windows, linux): the brain plans
    /// ctrl shortcuts on Windows and Linux. From the client name by default.
    pub platform: Option<String>,
    /// Advertise the `live` capability in `session.create`.
    pub enable_live: bool,
    /// Advertise the `routines` capability in `session.create`.
    pub enable_routines: bool,
    /// Speak `say` lines through `voice_out` (opt-in, off by default).
    pub speak_replies: bool,
    /// Send per-app notes to the model (`app_notes` in `session.create`).
    pub app_notes: Option<bool>,
    /// Confirmation gate enabled (`confirmations` in `session.create`; owner-only when false).
    pub confirmations: Option<bool>,
    /// Owner-token HMAC proof for a brain started by this desktop app.
    pub owner_nonce: Option<String>,
    pub owner_proof: Option<String>,
}

impl ClientConfig {
    pub fn new(client_name: &str) -> Self {
        ClientConfig {
            client_name: client_name.to_string(),
            mode: Mode::DryRun,
            scope: CaptureScope::FullScreen { display: 1 },
            drive_consent: false,
            confirm: ConfirmPolicy::Deny,
            platform: platform_of(client_name).map(str::to_string),
            enable_live: false,
            enable_routines: false,
            speak_replies: false,
            app_notes: None,
            confirmations: None,
            owner_nonce: None,
            owner_proof: None,
        }
    }
}

/// Drains the user's input since the last call (the OS monitor).
pub type UserMonitor = Box<dyn FnMut() -> Vec<UserEvent>>;

const KEEP_FRAMES: usize = 16;
const KEEP_TABLES: usize = 8;

const POINTER_REFUSAL_HINT: &str =
    "Background pointer input refused. Check that the requested point is inside the target window and unobstructed.";
const KEYBOARD_REFUSAL_HINT: &str = "Background keyboard/text input refused. Check that the target window is still open and the intended field is selected.";

struct InputRefusal {
    cmd_id: String,
    hint: &'static str,
}

/// Only attribute refusals when the plan identifies exactly one input family.
fn refusal_hint(events: &[plan::PlannedEvent]) -> Option<&'static str> {
    let (mut pointer, mut keys) = (false, false);
    for e in events {
        match e {
            plan::PlannedEvent::MouseMove { .. }
            | plan::PlannedEvent::MouseDown { .. }
            | plan::PlannedEvent::MouseUp { .. }
            | plan::PlannedEvent::Scroll { .. } => pointer = true,
            plan::PlannedEvent::KeyDown { .. }
            | plan::PlannedEvent::KeyUp { .. }
            | plan::PlannedEvent::Unicode { .. } => keys = true,
            plan::PlannedEvent::Sleep { .. } => {}
        }
    }
    match (pointer, keys) {
        (true, false) => Some(POINTER_REFUSAL_HINT),
        (false, true) => Some(KEYBOARD_REFUSAL_HINT),
        _ => None,
    }
}

pub struct Client<T: Transport> {
    pub cfg: ClientConfig,
    t: T,
    b: Backends,
    started: Instant,
    ids: u64,
    pub session: Option<String>,
    seq: u32,
    audio_seq: u32,
    frames: VecDeque<(u32, Mapping)>,
    guard: FrameGuard,
    tables: VecDeque<(String, Vec<AxElement>)>,
    last_table: Option<(Vec<AxElement>, [u32; 2])>,
    table_serial: u32,
    arbiter: InputArbiter,
    /// Commands not finished yet, the running one first.
    queue: VecDeque<WireCommand>,
    /// When the `wait` at the front of the queue is over.
    wake: Option<Instant>,
    /// Results not sent yet.
    finished: Vec<CommandResult>,
    stopped: bool,
    /// The OS user-input monitor (low-level hooks on Windows), polled between
    /// brain messages and before every command, so takeover and Esc twice
    /// fire while a batch runs.
    monitor: Option<UserMonitor>,
    /// Local-only notes (never sent to the brain or a model).
    pub log: Vec<String>,
    pub said: Vec<String>,
    pub labels: Vec<String>,
    pub results: Vec<CommandResult>,
    /// Live session status and transcripts.
    pub live_on: bool,
    pub live_fps: Option<f64>,
    pub live_transcripts: Vec<LiveTranscript>,
    /// Whether the brain reported local-only STT (Live is refused while true).
    pub voice_local: bool,
    /// Awaiting an interactive user decision when `cfg.confirm == ConfirmPolicy::Interactive`.
    pub pending_confirm: Option<ConfirmRequest>,
    /// Active Guide/overlay drawings (`x-draw`).
    pub draw_board: DrawBoard,
    /// Animated companion cursor state mirrored to the overlay.
    pub companion: CompanionPose,
    /// True once the current turn has spoken via `say`, `answer`, or `VoiceOut` PCM.
    spoke_this_turn: bool,
    /// Floating HUD button clicks queued for the host app (`Pause/Resume`, `Stop`).
    pending_hud_actions: Vec<OverlayAction>,
    /// Local Windows diagnostics, kept separate from the session log and wire results.
    refusals: Vec<InputRefusal>,
}

/// Convert markdown-formatted answer text into concise plain speech.
fn speech_excerpt(raw: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for line in raw.lines() {
        let cleaned = line
            .trim()
            .trim_start_matches('#')
            .trim_start_matches(['-', '*', '•'])
            .replace(['`', '*'], "");
        let trimmed = cleaned.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push_str(". ");
        }
        out.push_str(trimmed);
        if out.chars().count() >= max_chars {
            break;
        }
    }
    out.chars().take(max_chars).collect()
}

impl<T: Transport> Client<T> {
    pub fn new(cfg: ClientConfig, t: T, b: Backends) -> Self {
        let guard = FrameGuard::new(&cfg.scope);
        Client {
            cfg,
            t,
            b,
            started: Instant::now(),
            ids: 0,
            session: None,
            seq: 0,
            audio_seq: 0,
            frames: VecDeque::new(),
            guard,
            tables: VecDeque::new(),
            last_table: None,
            table_serial: 0,
            arbiter: InputArbiter::new(),
            queue: VecDeque::new(),
            wake: None,
            finished: Vec::new(),
            stopped: false,
            monitor: None,
            log: Vec::new(),
            said: Vec::new(),
            labels: Vec::new(),
            results: Vec::new(),
            live_on: false,
            live_fps: None,
            live_transcripts: Vec::new(),
            voice_local: false,
            pending_confirm: None,
            draw_board: DrawBoard::default(),
            companion: CompanionPose::default(),
            spoke_this_turn: false,
            pending_hud_actions: Vec::new(),
            refusals: Vec::new(),
        }
    }

    pub fn now(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }

    pub fn stopped(&self) -> bool {
        self.stopped
    }

    fn send(&mut self, kind: &str, data: &impl Serialize) -> Result<(), String> {
        self.ids += 1;
        let text = encode(kind, self.session.as_deref(), self.now(), self.ids, data);
        self.t.send_text(text)
    }

    fn binding(&self) -> Option<TargetBinding> {
        self.cfg.scope.binding()
    }

    /// Send `session.create` and wait for `session.created`.
    pub fn start(&mut self, timeout: Duration) -> Result<SessionCreated, String> {
        let mut modes = vec![Mode::DryRun];
        if self.cfg.mode != Mode::DryRun {
            modes.push(self.cfg.mode);
        }
        let target_app = match &self.cfg.scope {
            CaptureScope::Private { name, .. } => Some(name.clone()),
            CaptureScope::FullScreen { .. } => None,
        };
        let mut capabilities = vec![CAPABILITIES[0].to_string()];
        if target_app.is_some() {
            capabilities.push(CAPABILITIES[1].to_string()); // element tables need a bound target
        }
        if self.cfg.enable_live {
            capabilities.push("live".to_string());
        }
        if self.cfg.enable_routines {
            capabilities.push("routines".to_string());
        }
        if self.b.voice_out.active() {
            capabilities.push("voice.out".to_string());
        }
        for cap in self.b.overlay.capabilities() {
            if !capabilities.iter().any(|c| c == cap) {
                capabilities.push((*cap).to_string());
            }
        }
        // The brain uses the first display until the frame metadata arrives.
        let mut displays = self.b.capture.displays();
        let selected_display = match self.cfg.scope {
            CaptureScope::Private { display, .. } | CaptureScope::FullScreen { display } => display,
        };
        if self.cfg.platform.as_deref() == Some("windows")
            && let Some(index) = displays.iter().position(|d| d.id == selected_display)
        {
            displays[..=index].rotate_right(1);
        }
        let create = SessionCreate {
            client: self.cfg.client_name.clone(),
            displays,
            modes,
            mode: self.cfg.mode,
            input_backend: if self.cfg.mode.posts_nothing() {
                "dry-run".into()
            } else {
                self.b.input.name().into()
            },
            target_app,
            capabilities,
            drive_consent: (self.cfg.mode == Mode::Drive).then_some(self.cfg.drive_consent),
            platform: self.cfg.platform.clone(),
            confirmations: self.cfg.confirmations,
            app_notes: self.cfg.app_notes,
            owner_nonce: self.cfg.owner_nonce.clone(),
            owner_proof: self.cfg.owner_proof.clone(),
        };
        self.send(ev::SESSION_CREATE, &create)?;
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Some(BrainEvent::SessionCreated(c)) = self.pump(deadline - Instant::now())? {
                return Ok(c);
            }
        }
        Err("no session.created from the brain".into())
    }

    pub fn send_text(&mut self, text: &str) -> Result<(), String> {
        self.spoke_this_turn = false;
        self.send(ev::INPUT_TEXT_APPEND, &json!({ "text": text }))
    }

    /// Send a user request with optional `routine_only` flag (`run <name>`).
    pub fn send_text_routine(&mut self, text: &str, routine_only: bool) -> Result<(), String> {
        self.spoke_this_turn = false;
        self.send(
            ev::INPUT_TEXT_APPEND,
            &json!({ "text": text, "routine_only": routine_only }),
        )
    }

    /// Sync user memory to the brain (`memory.set`, capped to 2000 chars).
    /// Passing an empty string clears session memory on the brain.
    pub fn send_memory(&mut self, text: &str) -> Result<(), String> {
        let capped: String = text.trim().chars().take(2000).collect();
        self.send(ev::MEMORY_SET, &json!({ "text": capped }))
    }

    /// Sync saved named routines to the brain (`routines.set`, max 32 routines).
    pub fn send_routines(&mut self, routines: &[Value]) -> Result<(), String> {
        let capped: Vec<Value> = routines.iter().take(32).cloned().collect();
        self.send(ev::ROUTINES_SET, &json!({ "routines": capped }))
    }

    /// Stream one chunk of PCM16 24 kHz mono little-endian microphone audio.
    pub fn send_audio_chunk(&mut self, pcm16: &[u8]) -> Result<(), String> {
        if pcm16.is_empty() || self.stopped {
            return Ok(());
        }
        self.audio_seq = self.audio_seq.wrapping_add(1);
        let frame = media::encode(MediaKind::AudioIn, self.now(), self.audio_seq, pcm16);
        self.t.send_binary(frame)
    }

    /// Signal the end of a push-to-talk utterance.
    pub fn end_audio(&mut self) -> Result<(), String> {
        self.spoke_this_turn = false;
        self.send(ev::INPUT_AUDIO_END, &json!({}))
    }

    /// Speak text locally via the OS TTS voice (SAPI 5 on Windows).
    pub fn speak_local(&mut self, text: &str) {
        if !text.trim().is_empty() {
            self.b.voice_out.speak(text);
        }
    }

    /// Whether the current turn has already emitted spoken audio (`VoiceOut` PCM or TTS).
    pub fn spoke_this_turn(&self) -> bool {
        self.spoke_this_turn
    }

    /// Update the always-on-top floating HUD pill rendered by the overlay.
    pub fn set_hud(&mut self, hud: Option<HudPill>) {
        if self.companion.hud != hud {
            self.companion.hud = hud;
            self.sync_companion();
        }
    }

    /// Drain user clicks on the floating HUD pill (`HudToggleMute`, `HudStop`).
    pub fn drain_hud_actions(&mut self) -> Vec<OverlayAction> {
        std::mem::take(&mut self.pending_hud_actions)
    }

    /// Start Live mode (`live.start`). Refused locally when the brain uses
    /// local-only STT (`voice_local`), matching the macOS app.
    pub fn start_live(&mut self, provider: Option<String>, speak: bool) -> Result<(), String> {
        if self.voice_local {
            return Err("Live mode is unavailable while local-only voice (whisper-local / on-device STT) is on".into());
        }
        self.send(
            ev::LIVE_START,
            &LiveStart {
                provider,
                speak: Some(speak),
            },
        )
    }

    /// Stop Live mode (`live.stop`) and silence any agent voice immediately.
    pub fn stop_live(&mut self) -> Result<(), String> {
        self.b.voice_out.stop();
        self.live_on = false;
        self.send(ev::LIVE_STOP, &json!({}))
    }

    /// Answer an interactive confirmation prompt (`ConfirmPolicy::Interactive`).
    pub fn reply_confirm(&mut self, confirm_id: &str, approved: bool) -> Result<(), String> {
        let approve = approved && !self.stopped;
        if self
            .pending_confirm
            .as_ref()
            .is_some_and(|p| p.confirm_id == confirm_id)
        {
            self.pending_confirm = None;
        }
        self.log.push(format!("confirm {approve:?}: {confirm_id}"));
        self.companion.confirm = None;
        self.sync_companion();
        self.send(
            ev::CONFIRM_REPLY,
            &ConfirmReply {
                confirm_id: confirm_id.to_string(),
                approved: approve,
            },
        )
    }

    /// Stop immediately (same effect as pressing Esc twice): silences voice,
    /// releases held input, cancels pending confirmations, and NACKs in-flight commands.
    pub fn stop_now(&mut self) -> Result<(), String> {
        self.stopped = true;
        self.b.voice_out.stop();
        self.companion.state = CompanionState::Idle;
        self.companion.confirm = None;
        self.companion.visible = false;
        self.sync_companion();
        if let Some(pending) = self.pending_confirm.take() {
            let _ = self.send(
                ev::CONFIRM_REPLY,
                &ConfirmReply {
                    confirm_id: pending.confirm_id,
                    approved: false,
                },
            );
        }
        let released = self.release_input();
        self.wake = None;
        let cmd_ids: Vec<String> = self.queue.drain(..).map(|c| c.cmd_id).collect();
        let at = self.now();
        self.finished.extend(cmd_ids.iter().map(|id| CommandResult {
            cmd_id: id.clone(),
            ok: false,
            at,
            error: Some("bad_command: stopped by the user".into()),
            observed: None,
        }));
        let nack = InputNack {
            scope: NackScope::Escape,
            cmd_ids,
            released,
        };
        self.send(ev::INPUT_NACK, &nack)?;
        self.send_results()
    }

    /// Silence spoken replies and Live voice playback immediately (e.g. on
    /// push-to-talk press or Esc).
    pub fn stop_voice(&mut self) {
        self.b.voice_out.stop();
    }

    /// Number of drawings currently visible on the overlay.
    pub fn draw_count(&self) -> usize {
        self.draw_board.items().len()
    }

    /// Clear every drawing on the overlay. When `by_user` is true and the client
    /// advertised `draw`, notifies the brain with `draw.event` (`cleared`).
    pub fn clear_drawings(&mut self, by_user: bool) -> Result<usize, String> {
        let (count, ids) = self.draw_board.clear();
        if count == 0 {
            return Ok(0);
        }
        let now = self.now();
        self.b.overlay.sync_board(self.draw_board.items(), now);
        if by_user && self.b.overlay.capabilities().contains(&"draw") && self.session.is_some() {
            let ev = DrawEvent {
                kind: DrawKind::Cleared,
                ids: (!ids.is_empty()).then_some(ids),
                by: Some(DrawBy::User),
            };
            self.send(ev::DRAW_EVENT, &ev)?;
        }
        Ok(count)
    }

    /// Pause or resume drawings from the user side (`draw.event` `paused`/`resumed`).
    pub fn set_draw_paused(&mut self, paused: bool) -> Result<(), String> {
        if self.draw_board.paused == paused {
            return Ok(());
        }
        self.draw_board.paused = paused;
        if paused {
            let _ = self.draw_board.clear();
            let now = self.now();
            self.b.overlay.sync_board(self.draw_board.items(), now);
        }
        if self.b.overlay.capabilities().contains(&"draw") && self.session.is_some() {
            let ev = DrawEvent {
                kind: if paused { DrawKind::Paused } else { DrawKind::Resumed },
                ids: None,
                by: Some(DrawBy::User),
            };
            self.send(ev::DRAW_EVENT, &ev)?;
        }
        Ok(())
    }

    /// Update whether the overlay appears in captured frames (`draw.visible`).
    pub fn set_overlay_visible_in_capture(&mut self, visible: bool) {
        self.b.overlay.set_visible_in_capture(visible);
    }

    /// Update live mic level shown by the companion cursor ring.
    pub fn set_companion_mic_level(&mut self, level: f32) {
        self.companion.mic_level = level.clamp(0.0, 1.0);
        if level > 0.01 && self.companion.state == CompanionState::Idle {
            self.companion.state = CompanionState::Listening;
            self.companion.visible = true;
        }
        self.b.overlay.set_companion(&self.companion);
    }

    /// Advance overlay timers (fade/expire non-kept drawings).
    pub fn tick_overlay(&mut self) {
        let now = self.now();
        if self.draw_board.expire(now) {
            self.b.overlay.sync_board(self.draw_board.items(), now);
        }
    }

    /// Process interactive overlay actions (floating confirm pill Approve/Cancel,
    /// hover `×` dismiss, window-tracked drawing shifts & settled moves).
    pub fn drain_overlay_actions(&mut self) -> Result<(), String> {
        let actions = self.b.overlay.drain_actions();
        if actions.is_empty() {
            return Ok(());
        }
        let has_draw_cap = self.b.overlay.capabilities().contains(&"draw") && self.session.is_some();
        for action in actions {
            match action {
                OverlayAction::ConfirmReply { confirm_id, approved } => {
                    if self
                        .pending_confirm
                        .as_ref()
                        .is_some_and(|p| p.confirm_id == confirm_id)
                    {
                        self.reply_confirm(&confirm_id, approved)?;
                    }
                }
                OverlayAction::DismissDrawing { internal_id, by_user } => {
                    if let Some(removed) = self.draw_board.dismiss_internal_id(internal_id) {
                        let now = self.now();
                        self.b.overlay.sync_board(self.draw_board.items(), now);
                        if has_draw_cap {
                            let ev = DrawEvent {
                                kind: DrawKind::Dismissed,
                                ids: removed.name.map(|n| vec![n]),
                                by: Some(if by_user { DrawBy::User } else { DrawBy::Client }),
                            };
                            self.send(ev::DRAW_EVENT, &ev)?;
                        }
                    }
                }
                OverlayAction::ShiftDrawing { internal_id, dx, dy } => {
                    self.draw_board.shift_item(internal_id, dx, dy);
                }
                OverlayAction::DrawingsMovedSettled { internal_ids } => {
                    if has_draw_cap && !internal_ids.is_empty() {
                        let ids = self.draw_board.names_for(&internal_ids);
                        let ev = DrawEvent {
                            kind: DrawKind::Moved,
                            ids: (!ids.is_empty()).then_some(ids),
                            by: Some(DrawBy::Client),
                        };
                        self.send(ev::DRAW_EVENT, &ev)?;
                    }
                }
                OverlayAction::HudToggleMute | OverlayAction::HudStop => {
                    self.pending_hud_actions.push(action);
                }
            }
        }
        Ok(())
    }

    fn sync_companion(&mut self) {
        self.b.overlay.set_companion(&self.companion);
    }

    /// Capture and send one frame if the scope allows it, then the target's
    /// element table (Private mode). Returns whether a frame was sent.
    pub fn capture_once(&mut self) -> Result<bool, String> {
        if self.stopped || self.guard.tripped().is_some() {
            return Ok(false);
        }
        // Live layout first (#748): bounds, windows and input must agree
        // with the OS right now, not with startup coordinates.
        self.b.capture.refresh();
        let display = self.cfg.scope.display();
        let bounds = self.b.capture.display_bounds(display).ok_or("unknown display")?;
        let windows = self.b.capture.windows();
        let plan = match privacy::plan_capture(&self.cfg.scope, bounds, &windows) {
            Ok(p) => p,
            Err(why) => {
                self.log.push(format!("no frame: {why:?}"));
                return Ok(false);
            }
        };
        // Commands run in this same loop, so every input acknowledged so far
        // was posted before this instant and none during the grab.
        let captured = self.now();
        let frame = self.b.capture.grab(display, &plan)?;
        if !self.guard.allow(frame.owner, self.b.probe.as_ref()) {
            self.log
                .push(format!("capture stopped: {}", self.guard.tripped().unwrap_or("guard")));
            return Ok(false);
        }
        self.seq += 1;
        let seq = self.seq;
        let size = [frame.width, frame.height];
        self.t
            .send_binary(media::encode(MediaKind::ScreenFrame, self.now(), seq, &frame.jpeg))?;
        let private = plan.keep.is_some();
        let meta = FrameMeta {
            seq,
            width: frame.width,
            height: frame.height,
            display,
            scale: frame.width as f64 / plan.region[2],
            changed_rect: None,
            region: private.then_some(plan.region),
            windows: plan.windows,
            captured: Some(captured),
        };
        self.send(ev::FRAME_META, &meta)?;
        self.frames.push_back((
            seq,
            Mapping {
                region: plan.region,
                frame: size,
            },
        ));
        while self.frames.len() > KEEP_FRAMES {
            self.frames.pop_front();
        }
        if let Some(target) = self.binding() {
            self.send_table(target, seq, plan.region, size)?;
        }
        Ok(true)
    }

    fn send_table(&mut self, target: TargetBinding, seq: u32, region: [f64; 4], size: [u32; 2]) -> Result<(), String> {
        let tree = self.b.ax.tree(target, region, size)?;
        let (elements, truncated) = privacy::element_table(&tree, target, size);
        if self.last_table.as_ref() == Some(&(elements.clone(), size))
            && let Some((table, _)) = self.tables.back()
        {
            let table = table.clone();
            return self.send(
                ev::AX_ELEMENTS,
                &AxElements {
                    table,
                    frame_seq: seq,
                    frame: size,
                    elements: None,
                    truncated: None,
                    unchanged: Some(true),
                },
            );
        }
        self.table_serial += 1;
        let table = format!("t{}", self.table_serial);
        self.tables.push_back((table.clone(), elements.clone()));
        while self.tables.len() > KEEP_TABLES {
            self.tables.pop_front();
        }
        self.last_table = Some((elements.clone(), size));
        self.send(
            ev::AX_ELEMENTS,
            &AxElements {
                table,
                frame_seq: seq,
                frame: size,
                elements: Some(elements),
                truncated: truncated.then_some(true),
                unchanged: None,
            },
        )
    }

    /// Receive and handle at most one message, and carry on after a `wait`
    /// that is over. Returns early when a `wait` ends before `timeout`.
    pub fn pump(&mut self, timeout: Duration) -> Result<Option<BrainEvent>, String> {
        self.tick_overlay();
        self.drain_overlay_actions()?;
        let left = |t: Instant| t.saturating_duration_since(Instant::now());
        let timeout = self.wake.map_or(timeout, |t| timeout.min(left(t)));
        let text = match self.t.recv(timeout)? {
            // Only when nothing has arrived: a stop already sent comes first.
            None => return self.run_queue().map(|_| None),
            Some(Incoming::Binary(bytes)) => {
                if let Ok((MediaKind::VoiceOut, _, _, payload)) = media::decode(&bytes)
                    && !self.stopped
                {
                    self.spoke_this_turn = true;
                    self.b.voice_out.play_pcm(payload);
                }
                return Ok(None);
            }
            Some(Incoming::Closed) => return Err("brain closed the session".into()),
            Some(Incoming::Text(t)) => t,
        };
        let event = BrainEvent::parse(&text)?;
        self.handle(&event)?;
        Ok(Some(event))
    }

    fn handle(&mut self, event: &BrainEvent) -> Result<(), String> {
        match event {
            BrainEvent::SessionCreated(c) => {
                self.session = Some(c.session.clone());
                self.voice_local = c.voice_local.unwrap_or(false);
            }
            BrainEvent::Label(l) => {
                if matches!(l.label.as_str(), "Paused" | "Listening") {
                    // The task ended. As on macOS, what is left never runs and
                    // nothing stays held; the brain forgets its holds here too.
                    self.queue.clear();
                    self.wake = None;
                    self.release_input();
                }
                self.labels.push(l.label.clone());
                self.companion.state = CompanionState::from_label(&l.label);
                self.companion.label = Some(l.label.clone());
                self.companion.visible = !matches!(self.companion.state, CompanionState::Idle) || self.live_on;
                self.sync_companion();
            }
            BrainEvent::Say(s) => {
                self.said.push(s.text.clone());
                self.companion.bubble = Some(s.text.clone());
                self.companion.visible = true;
                self.sync_companion();
                if self.cfg.speak_replies && !self.stopped {
                    self.spoke_this_turn = true;
                    self.b.voice_out.speak(&s.text);
                }
            }
            BrainEvent::Error(e) => {
                self.log.push(format!("brain error {}: {}", e.code, e.message));
                self.companion.state = CompanionState::Error;
                self.companion.label = Some(e.code.clone());
                self.companion.visible = true;
                self.sync_companion();
            }
            BrainEvent::LiveState(st) => {
                self.live_on = st.on;
                self.live_fps = st.fps;
                if !st.on {
                    self.b.voice_out.stop();
                    self.companion.mic_level = 0.0;
                    self.companion.state = CompanionState::Idle;
                    self.companion.visible = false;
                } else {
                    self.companion.state = CompanionState::Listening;
                    self.companion.label = Some("Live".into());
                    self.companion.visible = true;
                }
                self.sync_companion();
                if let Some(err) = &st.error {
                    self.log.push(format!("live error: {err}"));
                }
            }
            BrainEvent::LiveTranscript(t) => self.live_transcripts.push(t.clone()),
            BrainEvent::LiveActivity(a) => {
                if a.who == "user" && a.active {
                    self.spoke_this_turn = false;
                }
                if (a.who == "agent" && a.interrupted == Some(true)) || (a.who == "user" && a.active) {
                    self.b.voice_out.stop();
                }
            }
            BrainEvent::SafetyStarted(ev) => {
                if let Some(t) = &ev.target
                    && let Some(m) = self.mapping_for(ev.frame_seq)
                {
                    let sx = m.region[2] / m.frame[0].max(1) as f64;
                    let sy = m.region[3] / m.frame[1].max(1) as f64;
                    let pt = [m.region[0] + t.x * sx, m.region[1] + t.y * sy];
                    self.companion.target = Some(pt);
                    self.companion.state = CompanionState::Working;
                    self.companion.visible = true;
                    self.sync_companion();
                }
            }
            BrainEvent::SafetyFinished(ev) => {
                if ev.withdrawn == Some(true) {
                    self.companion.target = None;
                    self.sync_companion();
                }
            }
            BrainEvent::InkDraw(ink) => {
                self.handle_ink_draw(ink);
            }
            BrainEvent::Commands(c) => {
                self.queue.extend(c.cmds.iter().cloned());
                self.run_queue()?;
            }
            BrainEvent::ConfirmRequest(r) => {
                if self.cfg.confirm == ConfirmPolicy::Interactive && !self.stopped {
                    self.pending_confirm = Some(r.clone());
                    self.log.push(format!("confirm pending: {}", r.summary));
                    self.companion.state = CompanionState::Paused;
                    self.companion.confirm = Some(ConfirmPill {
                        confirm_id: r.confirm_id.clone(),
                        summary: r.summary.clone(),
                        countdown_s: r.countdown_s,
                        started_at: self.now(),
                    });
                    self.companion.visible = true;
                    self.sync_companion();
                } else {
                    let approved = self.cfg.confirm == ConfirmPolicy::Approve && !self.stopped;
                    self.log.push(format!("confirm {:?}: {}", approved, r.summary));
                    self.send(
                        ev::CONFIRM_REPLY,
                        &ConfirmReply {
                            confirm_id: r.confirm_id.clone(),
                            approved,
                        },
                    )?;
                }
            }
            BrainEvent::AxQuery(q) => {
                // Only the bound target's elements; without one, nothing (no other app is read).
                let (elements, frame) = match (self.binding(), self.frames.back().map(|(_, m)| *m)) {
                    (Some(target), Some(m)) => {
                        let tree = self.b.ax.tree(target, m.region, m.frame)?;
                        (privacy::element_table(&tree, target, m.frame).0, Some(m.frame))
                    }
                    _ => (Vec::new(), None),
                };
                let app = match &self.cfg.scope {
                    CaptureScope::Private { name, .. } => Some(name.clone()),
                    CaptureScope::FullScreen { .. } => None,
                };
                self.send(
                    ev::AX_RESULT,
                    &AxResult {
                        query_id: q.query_id.clone(),
                        app,
                        elements,
                        frame,
                    },
                )?;
            }
            BrainEvent::TaskUpdated(t) => {
                if matches!(t.state.as_str(), "done" | "stopped") {
                    self.companion.state = if t.state == "done" {
                        CompanionState::Done
                    } else {
                        CompanionState::Idle
                    };
                    self.companion.confirm = None;
                    self.companion.visible = t.state == "done";
                    self.sync_companion();
                    if t.state == "done" && self.cfg.speak_replies && !self.stopped && !self.spoke_this_turn {
                        let summary = speech_excerpt(&t.title, 220);
                        if !summary.is_empty() {
                            self.spoke_this_turn = true;
                            self.b.voice_out.speak(&summary);
                        }
                    }
                }
            }
            BrainEvent::Other(_) => {}
        }
        Ok(())
    }

    /// Run queued commands up to a `wait` that is not over, and send their
    /// results. It never sleeps: frames, queries and stop go on meanwhile.
    fn run_queue(&mut self) -> Result<(), String> {
        while let Some(c) = self.queue.front().cloned() {
            // The user moves first: a takeover or Esc twice since the last
            // command NACKs the rest, which then never run.
            if self.poll_user()? != Decision::Ignore {
                break;
            }
            if let Ok(Line::Wait { ms }) = lines::parse(&c.line)
                && !self.stopped
            {
                let now = Instant::now();
                if now < *self.wake.get_or_insert(now + Duration::from_millis(ms)) {
                    break;
                }
                self.wake = None;
            }
            let result = self.execute(&c);
            self.finished.push(result);
            self.queue.pop_front();
        }
        self.send_results()
    }

    fn send_results(&mut self) -> Result<(), String> {
        if self.finished.is_empty() {
            return Ok(());
        }
        let results = std::mem::take(&mut self.finished);
        self.results.extend(results.iter().cloned());
        self.send(ev::COMMAND_RESULTS, &CommandResults { results })
    }

    fn execute(&mut self, c: &WireCommand) -> CommandResult {
        let outcome = self.run(c);
        let at = self.now();
        match outcome {
            Ok(observed) => CommandResult {
                cmd_id: c.cmd_id.clone(),
                ok: true,
                at,
                error: None,
                observed: Some(observed),
            },
            Err(error) => CommandResult {
                cmd_id: c.cmd_id.clone(),
                ok: false,
                at,
                error: Some(error),
                observed: None,
            },
        }
    }

    fn run(&mut self, c: &WireCommand) -> Result<Value, String> {
        if self.stopped {
            return Err("bad_command: stopped by the user".into());
        }
        let line = lines::parse(&c.line).map_err(|e| format!("bad_command: {e}"))?;
        if let Line::Draw(draw_cmd) = &line {
            return self.run_draw(c, draw_cmd);
        }
        if !line.posts_input() {
            return Ok(json!({ "via": "noop" }));
        }
        let target = self.binding();
        safety::check_mode(self.cfg.mode, c.mode, self.cfg.drive_consent, target.is_some())?;
        if line.is_element() {
            return self.run_element(c, &line);
        }
        if matches!(&line, Line::Release { key } if key == "all") {
            if self.cfg.mode == Mode::DryRun {
                return Ok(json!({ "via": "dry-run", "planned": ["release all"] }));
            }
            // The brain's own `release all` ends a drag where the pointer is.
            let released = self.release(false);
            return Ok(json!({ "via": "hid-events", "released": released }));
        }
        if let Line::Open { target } = &line {
            return self.open(target);
        }
        let seq = c.frame_seq.or(c.seq).ok_or("no_frame_mapping")?;
        let mapping = self
            .frames
            .iter()
            .find(|(s, _)| *s == seq)
            .map(|(_, m)| *m)
            .ok_or("no_frame_mapping")?;
        let events = plan::plan(&line, &mapping)?;
        if let Some((fx, fy)) = line.point() {
            let sx = mapping.region[2] / mapping.frame[0].max(1) as f64;
            let sy = mapping.region[3] / mapping.frame[1].max(1) as f64;
            let pt = [mapping.region[0] + fx as f64 * sx, mapping.region[1] + fy as f64 * sy];
            self.companion.target = Some(pt);
            if matches!(line, Line::Click { .. } | Line::Double { .. }) {
                self.companion.ripple_at = Some((pt, self.now()));
            }
            self.companion.visible = true;
            self.sync_companion();
        }
        if self.cfg.mode == Mode::DryRun {
            let planned: Vec<String> = events.iter().map(ToString::to_string).collect();
            return Ok(json!({ "via": "dry-run", "planned": planned }));
        }
        match self.b.input.post(&events, self.cfg.mode, target) {
            Ok(via) => Ok(json!({ "via": via })),
            Err(e) => {
                // Part of the events may have gone out: let go of anything
                // the agent still holds before reporting the failure.
                let released = self.release_input();
                if !released.is_empty() {
                    self.log.push(format!("released after a failed post: {released:?}"));
                }
                if self.cfg.platform.as_deref() == Some("windows")
                    && self.cfg.mode == Mode::Background
                    && e == "off_target_window"
                    && let Some(hint) = refusal_hint(&events)
                {
                    self.refusals.push(InputRefusal {
                        cmd_id: c.cmd_id.clone(),
                        hint,
                    });
                }
                Err(e)
            }
        }
    }

    fn mapping_for(&self, seq: Option<u32>) -> Option<Mapping> {
        if let Some(s) = seq
            && let Some((_, m)) = self.frames.iter().find(|(id, _)| *id == s)
        {
            return Some(*m);
        }
        self.frames.back().map(|(_, m)| *m).or_else(|| {
            let bounds = self.b.capture.display_bounds(self.cfg.scope.display())?;
            Some(Mapping {
                region: bounds,
                frame: [bounds[2].max(1.0) as u32, bounds[3].max(1.0) as u32],
            })
        })
    }

    fn run_draw(&mut self, c: &WireCommand, cmd: &DrawCommand) -> Result<Value, String> {
        let now = self.now();
        match cmd {
            DrawCommand::Clear => {
                let _ = self.draw_board.clear();
                self.b.overlay.sync_board(self.draw_board.items(), now);
                Ok(json!({ "via": "overlay" }))
            }
            DrawCommand::Spec(spec) => {
                let mapping = self.mapping_for(c.frame_seq.or(c.seq)).ok_or("no_frame_mapping")?;

                if spec.shape == DrawShape::Erase {
                    if let Some(ref id) = spec.id {
                        self.draw_board.erase_id(id);
                    } else {
                        let geom = draw::resolve_geometry(spec, &mapping, None)?;
                        self.draw_board.erase_rect(geom.bounds());
                    }
                    self.b.overlay.sync_board(self.draw_board.items(), now);
                    return Ok(json!({ "via": "overlay" }));
                }

                let el_rect = if let Some(el_n) = spec.element {
                    let r = c.element.as_ref().ok_or("bad_command: element draw without a table")?;
                    if r.n != el_n {
                        return Err("bad_command: element id differs from the table reference".into());
                    }
                    let (_, table) = self.tables.iter().find(|(t, _)| *t == r.table).ok_or("stale_target")?;
                    let el = table.iter().find(|e| e.n == Some(el_n)).ok_or("stale_target")?;
                    Some([el.x as f64, el.y as f64, el.w as f64, el.h as f64])
                } else {
                    None
                };

                let geom = draw::resolve_geometry(spec, &mapping, el_rect)?;
                let secure_rects = self.b.overlay.secure_field_rects(&self.cfg.scope);
                let item = self.draw_board.add(spec, geom, now, &secure_rects)?;
                let bounds = item.geometry.bounds();
                self.companion.target = Some([bounds[0] + bounds[2] * 0.5, bounds[1] + bounds[3] * 0.5]);
                self.companion.visible = true;
                self.b.overlay.sync_board(self.draw_board.items(), now);
                self.sync_companion();
                if spec.shape == DrawShape::Answer
                    && self.cfg.speak_replies
                    && !self.stopped
                    && !self.spoke_this_turn
                    && let Some(ref txt) = spec.text
                {
                    let excerpt = speech_excerpt(txt, 240);
                    if !excerpt.is_empty() {
                        self.spoke_this_turn = true;
                        self.b.voice_out.speak(&excerpt);
                    }
                }
                Ok(json!({ "via": "overlay" }))
            }
        }
    }

    fn handle_ink_draw(&mut self, ink: &InkDraw) {
        let now = self.now();
        if ink.shape == InkShape::Clear {
            let _ = self.draw_board.clear();
            self.b.overlay.sync_board(self.draw_board.items(), now);
            return;
        }
        let Some(mapping) = self.mapping_for(None) else {
            return;
        };
        let num = |k: &str| ink.params.get(k).and_then(Value::as_f64);
        let sx = mapping.region[2] / mapping.frame[0].max(1) as f64;
        let sy = mapping.region[3] / mapping.frame[1].max(1) as f64;
        let color = ink
            .color
            .as_deref()
            .and_then(|c| Rgba::parse(c).ok())
            .unwrap_or(Rgba::CORAL);
        let (shape, geom, text) = match ink.shape {
            InkShape::Circle => {
                let (Some(x), Some(y), Some(r)) = (num("x"), num("y"), num("r")) else {
                    return;
                };
                (
                    DrawShape::Circle,
                    ScreenGeometry::Circle {
                        cx: mapping.region[0] + x * sx,
                        cy: mapping.region[1] + y * sy,
                        r: (r * (sx + sy) * 0.5).max(4.0),
                    },
                    None,
                )
            }
            InkShape::Rect => {
                let (Some(x), Some(y), Some(w), Some(h)) = (num("x"), num("y"), num("w"), num("h")) else {
                    return;
                };
                (
                    DrawShape::Box,
                    ScreenGeometry::Rect([
                        mapping.region[0] + x * sx,
                        mapping.region[1] + y * sy,
                        (w * sx).max(2.0),
                        (h * sy).max(2.0),
                    ]),
                    None,
                )
            }
            InkShape::Arrow | InkShape::Line => {
                let (Some(x1), Some(y1), Some(x2), Some(y2)) = (num("x1"), num("y1"), num("x2"), num("y2")) else {
                    return;
                };
                (
                    if ink.shape == InkShape::Arrow {
                        DrawShape::Arrow
                    } else {
                        DrawShape::Line
                    },
                    ScreenGeometry::Line {
                        x1: mapping.region[0] + x1 * sx,
                        y1: mapping.region[1] + y1 * sy,
                        x2: mapping.region[0] + x2 * sx,
                        y2: mapping.region[1] + y2 * sy,
                    },
                    None,
                )
            }
            InkShape::Text => {
                let (Some(x), Some(y)) = (num("x"), num("y")) else {
                    return;
                };
                let t = ink.params.get("text").and_then(Value::as_str).unwrap_or("").to_string();
                if t.is_empty() || draw::asks_for_secret(&t) {
                    return;
                }
                (
                    DrawShape::Label,
                    ScreenGeometry::Point([mapping.region[0] + x * sx, mapping.region[1] + y * sy]),
                    Some(t),
                )
            }
            InkShape::Clear => unreachable!(),
        };
        let spec = DrawSpec {
            shape,
            text,
            color,
            ..Default::default()
        };
        let secure = self.b.overlay.secure_field_rects(&self.cfg.scope);
        if self.draw_board.add(&spec, geom, now, &secure).is_ok() {
            self.b.overlay.sync_board(self.draw_board.items(), now);
        }
    }

    /// Let go of every key and button the agent holds (drive mode), as a stop
    /// does: a held mouse button goes back to where it went down first.
    /// Returns the names released; a failure is logged, never fatal.
    pub fn release_input(&mut self) -> Vec<String> {
        self.release(true)
    }

    fn release(&mut self, back: bool) -> Vec<String> {
        if self.cfg.mode.posts_nothing() {
            return Vec::new();
        }
        let res = if back {
            self.b.input.let_go()
        } else {
            self.b.input.release_all()
        };
        match res {
            Ok(names) => names,
            Err(e) => {
                self.log.push(format!("release failed: {e}"));
                Vec::new()
            }
        }
    }

    /// The OS user-input monitor, polled between brain messages and before
    /// every command.
    pub fn set_user_monitor(&mut self, monitor: UserMonitor) {
        self.monitor = Some(monitor);
    }

    /// Feed everything the user did since the last poll to the session.
    /// Returns the strongest decision (KillAll over Interrupt over Ignore).
    pub fn poll_user(&mut self) -> Result<Decision, String> {
        let events = match self.monitor.as_mut() {
            Some(m) => m(),
            None => return Ok(Decision::Ignore),
        };
        let mut strongest = Decision::Ignore;
        for e in events {
            match self.on_user_event(e)? {
                Decision::KillAll => strongest = Decision::KillAll,
                Decision::Interrupt if strongest == Decision::Ignore => strongest = Decision::Interrupt,
                _ => {}
            }
        }
        Ok(strongest)
    }

    /// `open "name"`: no input events. A session with a target app opens only
    /// that app (`Notepad` is `notepad.exe`) or, for a shared browser, an
    /// HTTP/HTTPS link (checked by the OS launcher). Dry-run plans it.
    fn open(&mut self, name: &str) -> Result<Value, String> {
        let app = |s: &str| s.trim().to_lowercase().trim_end_matches(".exe").to_string();
        if let CaptureScope::Private { name: target, .. } = &self.cfg.scope
            && !name.contains(':')
            && app(name) != app(target)
        {
            return Err("off_target_app".into());
        }
        if self.cfg.mode == Mode::DryRun {
            return Ok(json!({ "via": "dry-run", "planned": ["open"] }));
        }
        let private_target = match &self.cfg.scope {
            CaptureScope::Private { name, .. } => Some(name.as_str()),
            CaptureScope::FullScreen { .. } => None,
        };
        let via = self.b.launcher.open(name, self.cfg.mode, private_target)?;
        Ok(json!({ "via": via }))
    }

    fn run_element(&mut self, c: &WireCommand, line: &Line) -> Result<Value, String> {
        let target = self.binding().ok_or("no_target_app")?;
        let r = c.element.as_ref().ok_or("bad_command: element line without a table")?;
        let n = match line {
            Line::PressElement { n } | Line::TypeElement { n, .. } | Line::FocusElement { n } => *n,
            _ => unreachable!(),
        };
        if n != r.n {
            return Err("bad_command: element id differs from the table reference".into());
        }
        let (_, table) = self.tables.iter().find(|(t, _)| *t == r.table).ok_or("stale_target")?;
        let el = table.iter().find(|e| e.n == Some(n)).cloned().ok_or("stale_target")?;
        // Re-read: the element must still be there with the same role, name and frame.
        let m = self.frames.back().map(|(_, m)| *m).ok_or("no_frame_mapping")?;
        let tree = self.b.ax.tree(target, m.region, m.frame)?;
        let (now, _) = privacy::element_table(&tree, target, m.frame);
        let same = |e: &AxElement| {
            e.role == el.role
                && (
                    e.title.as_ref(),
                    e.label.as_ref(),
                    e.placeholder.as_ref(),
                    e.id.as_ref(),
                ) == (
                    el.title.as_ref(),
                    el.label.as_ref(),
                    el.placeholder.as_ref(),
                    el.id.as_ref(),
                )
                && (e.x - el.x).abs() <= 1
                && (e.y - el.y).abs() <= 1
                && (e.w - el.w).abs() <= 1
                && (e.h - el.h).abs() <= 1
        };
        let current = now.into_iter().find(same).ok_or("stale_target")?;
        let action = match line {
            Line::PressElement { .. } => AxAction::Press,
            Line::FocusElement { .. } => AxAction::Focus,
            Line::TypeElement { text, .. } => AxAction::Insert(text.clone()),
            _ => unreachable!(),
        };
        if current.enabled == Some(false) && action != AxAction::Focus {
            return Err("element_disabled".into());
        }
        // Background mode must not steal foreground focus (#747): a Focus
        // action (or Press on a text field, which focuses) is refused
        // recoverably so the planner can use coordinates or ask for Drive.
        // Dry-run above already planned it without posting anything.
        if self.cfg.mode == Mode::Background
            && (matches!(action, AxAction::Focus)
                || (matches!(action, AxAction::Press)
                    && matches!(current.role.as_str(), "field" | "combobox" | "document")))
        {
            return Err(
                "background_focus: focusing would steal the foreground in Background mode; use coordinates or Drive mode"
                    .into(),
            );
        }
        let read_back = json!({ "role": current.role, "title": current.title, "label": current.label });
        if self.cfg.mode == Mode::DryRun {
            let verb = match action {
                AxAction::Press => "press",
                AxAction::Focus => "focus",
                AxAction::Insert(_) => "insert",
            };
            return Ok(json!({ "via": "dry-run", "planned": [format!("ax {verb} #{n}")], "element": read_back }));
        }
        let via = self.b.ax.act(target, &current, &action)?;
        Ok(json!({ "via": via, "element": read_back }))
    }

    /// Feed one user input event from the OS monitor. Esc twice stops the
    /// session for good; other user input NACKs what is in flight.
    ///
    /// Takeover follows the macOS client: it applies while commands are in
    /// flight or the agent holds a key or button, and not in background or
    /// guide mode (the user keeps working elsewhere there). Esc twice applies
    /// in every mode. Both let go of whatever the agent holds.
    pub fn on_user_event(&mut self, e: UserEvent) -> Result<Decision, String> {
        if matches!(e.kind, UserEventKind::KeyDown { escape: true }) && e.tag != safety::EVENT_TAG {
            // Single Esc from the user silences spoken replies and clears drawings immediately, like macOS.
            self.b.voice_out.stop();
            let _ = self.clear_drawings(true);
        }
        let interrupts = !matches!(self.cfg.mode, Mode::Background | Mode::Guide);
        let busy = interrupts && (!self.queue.is_empty() || !self.b.input.held().is_empty());
        let d = self.arbiter.observe(e, busy);
        let scope = match d {
            Decision::Ignore => return Ok(d),
            Decision::Interrupt => NackScope::UserInput,
            Decision::KillAll => {
                self.stopped = true;
                NackScope::Escape
            }
        };
        let released = self.release_input();
        self.wake = None;
        let cmd_ids: Vec<String> = self.queue.drain(..).map(|c| c.cmd_id).collect();
        let at = self.now();
        self.finished.extend(cmd_ids.iter().map(|id| CommandResult {
            cmd_id: id.clone(),
            ok: false,
            at,
            error: Some("bad_command: interrupted by the user".into()),
            observed: None,
        }));
        let nack = InputNack {
            scope,
            cmd_ids,
            released,
        };
        self.send(ev::INPUT_NACK, &nack)?;
        self.send_results()?;
        Ok(d)
    }

    /// `client.state` with the pointer and held keys. `frontmost` is the
    /// frontmost app instance; only the target's name is ever sent.
    pub fn send_state(
        &mut self,
        held: Vec<String>,
        pointer: Point,
        frontmost: Option<TargetBinding>,
    ) -> Result<(), String> {
        let state = ClientState {
            held,
            frontmost_app: privacy::frontmost_for_wire(frontmost, &self.cfg.scope),
            pointer,
            drive_consent: (self.cfg.mode == Mode::Drive).then_some(self.cfg.drive_consent),
        };
        self.send(ev::CLIENT_STATE, &state)
    }

    /// The CLI prints these once at exit, after releasing input.
    pub fn refusal_hints(&self) -> impl Iterator<Item = String> + '_ {
        self.refusals.iter().map(|r| format!("{}: {}", r.cmd_id, r.hint))
    }
}

/// Exit, an error or a panic: never leave a key or button down.
impl<T: Transport> Drop for Client<T> {
    fn drop(&mut self) {
        self.b.voice_out.stop();
        let _ = self.release_input();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_hint_needs_one_unambiguous_input_family() {
        use crate::lines::parse;
        use crate::plan::plan;
        let m = Mapping {
            region: [0.0, 0.0, 10.0, 10.0],
            frame: [10, 10],
        };
        let planned = |l: &str| plan(&parse(l).unwrap(), &m).unwrap();
        assert_eq!(refusal_hint(&planned("click 1 1")), Some(POINTER_REFUSAL_HINT));
        assert_eq!(refusal_hint(&planned(r#"type "x""#)), Some(KEYBOARD_REFUSAL_HINT));
        assert_eq!(refusal_hint(&planned("press a")), Some(KEYBOARD_REFUSAL_HINT));
        assert_eq!(refusal_hint(&planned("wait 10")), None, "sleeps only");
        assert_eq!(refusal_hint(&[]), None, "nothing to post");
        let mixed = [planned("click 1 1"), planned("press a")].concat();
        assert_eq!(refusal_hint(&mixed), None, "both families: no guess");
    }
}
