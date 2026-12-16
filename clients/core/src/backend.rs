//! The OS seams. Each client implements these for its platform; `fakes`
//! implements them for tests on any OS.

use crate::draw::{CompanionPose, DrawItem, OverlayAction};
use crate::plan::PlannedEvent;
use crate::privacy::{AxNode, CapturePlan, CaptureScope, ProcessProbe, TargetBinding, WindowInfo};
use crate::protocol::{AxElement, DisplayInfo, Mode};

/// One encoded frame.
#[derive(Debug, Clone)]
pub struct Frame {
    pub jpeg: Vec<u8>,
    pub width: u32,
    pub height: u32,
    /// The process the pixels came from: Some(binding) for a Private-mode
    /// frame built only from that process's windows, None for full screen.
    pub owner: Option<TargetBinding>,
}

pub trait Capture {
    /// Re-read the display layout before bounds are used for a frame
    /// (#748). Default: no-op for backends that already read live
    /// coordinates (X11) or cannot change (portal snapshots). The session
    /// calls this at the top of every capture cycle.
    fn refresh(&mut self) {}
    fn displays(&self) -> Vec<DisplayInfo>;
    /// `[x, y, w, h]` of a display in global points.
    fn display_bounds(&self, display: u32) -> Option<[f64; 4]>;
    /// Top-level windows with their owning process (for Private mode).
    fn windows(&self) -> Vec<WindowInfo>;
    /// Capture what `plan` allows: its region, masked to `plan.keep` when set.
    /// Windows: Windows.Graphics.Capture (per window in Private mode).
    /// Linux: X11 per-window capture, or the ScreenCast portal on Wayland.
    fn grab(&mut self, display: u32, plan: &CapturePlan) -> Result<Frame, String>;
}

#[derive(Debug, Clone, PartialEq)]
pub enum AxAction {
    Press,
    Focus,
    Insert(String),
}

pub trait Accessibility {
    /// The bound target's accessibility tree, rects in pixels of the frame
    /// that shows `region` at `frame` size. Reads only that process.
    /// Windows: UI Automation. Linux: AT-SPI.
    fn tree(&mut self, target: TargetBinding, region: [f64; 4], frame: [u32; 2]) -> Result<Vec<AxNode>, String>;
    /// Act on an element without the pointer (invoke, focus, set value).
    /// Returns the `observed.via` value: ax-press, ax-focus, ax-insert, ax-value.
    fn act(&mut self, target: TargetBinding, element: &AxElement, action: &AxAction) -> Result<&'static str, String>;
}

pub trait Input {
    /// `input_backend` in session.create.
    fn name(&self) -> &'static str;
    /// Post events. Background mode delivers to `target` only (no pointer
    /// takeover); drive mode posts system input. Returns `observed.via`.
    fn post(
        &mut self,
        events: &[PlannedEvent],
        mode: Mode,
        target: Option<TargetBinding>,
    ) -> Result<&'static str, String>;
    /// Keys and buttons the agent holds down now (`plan::Held::names`). A
    /// backend that posts system input tracks them, leaves them out of its
    /// "user holds a modifier" check, and lets go of them in `release_all`.
    fn held(&self) -> Vec<String> {
        Vec::new()
    }
    /// Let go of everything the agent holds; returns what was released. The
    /// session calls it on Esc twice, user takeover, a failed post, `release
    /// all` and exit. A backend whose post fails part way through also
    /// releases before returning the error.
    fn release_all(&mut self) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }
    /// Let go as a stop does (Esc twice, takeover, a failed post, exit): a
    /// held mouse button first goes back to where it went down
    /// (`Held::let_go_events`), so the control it was dragged onto does not
    /// fire. Backends that hold a button override it.
    fn let_go(&mut self) -> Result<Vec<String>, String> {
        self.release_all()
    }
}

/// Launches an app, plain folder, web link or mail draft (`open "..."`).
pub trait Launcher {
    /// Open `target` without stealing focus in Background mode when the OS
    /// allows it, or bringing it forward in Drive mode. `private_target` is
    /// `Some(app)` in Private mode (fail closed if `target` does not match).
    /// Returns the `observed.via` value.
    fn open(&mut self, target: &str, mode: Mode, private_target: Option<&str>) -> Result<&'static str, String>;
}

/// Default launcher for clients without native `open` support yet.
pub struct UnsupportedLauncher;

impl Launcher for UnsupportedLauncher {
    fn open(&mut self, _target: &str, _mode: Mode, _private_target: Option<&str>) -> Result<&'static str, String> {
        Err("bad_command: this client cannot open apps or folders yet".into())
    }
}

/// Spoken replies (`say`) and brain-streamed `voice.out` PCM16 24 kHz mono audio.
pub trait VoiceOut {
    /// Play one chunk of PCM16 24 kHz mono little-endian audio (`MediaKind::VoiceOut`).
    fn play_pcm(&mut self, pcm: &[u8]);
    /// Speak a `say` text line locally (when spoken replies are enabled).
    fn speak(&mut self, text: &str);
    /// Stop all playback and drop queued audio/speech immediately.
    fn stop(&mut self);
    /// Whether this sink can output audio (advertises `voice.out` capability).
    fn active(&self) -> bool {
        true
    }
}

/// No-op voice sink for headless / silent runs.
pub struct SilentVoiceOut;

impl VoiceOut for SilentVoiceOut {
    fn play_pcm(&mut self, _pcm: &[u8]) {}
    fn speak(&mut self, _text: &str) {}
    fn stop(&mut self) {}
    fn active(&self) -> bool {
        false
    }
}

/// Transparent click-through overlay (companion cursor + Guide drawing layer).
pub trait Overlay {
    /// Capabilities advertised in `session.create` (e.g. `["draw", "draw.visible"]` or `["draw"]`).
    fn capabilities(&self) -> &'static [&'static str] {
        &[]
    }
    /// Update the rendered drawings on screen.
    fn sync_board(&mut self, _items: &[DrawItem], _now_s: f64) {}
    /// Update the animated companion cursor / status pill.
    fn set_companion(&mut self, _pose: &CompanionPose) {}
    /// Control whether the overlay is visible in screen captures (`draw.visible`).
    fn set_visible_in_capture(&mut self, _visible: bool) {}
    /// Bounding rectangles (`[x, y, w, h]` in screen pixels) of password/secure
    /// text fields so drawings never cover them (`draw_secure_field`).
    /// Implementations must ONLY read bounding rects, NEVER values.
    fn secure_field_rects(&mut self, _scope: &CaptureScope) -> Vec<[f64; 4]> {
        Vec::new()
    }
    /// Drain interactive overlay actions (confirm pill clicks, hover `×` dismiss,
    /// window-tracked moves). Called periodically by the session loop.
    fn drain_actions(&mut self) -> Vec<OverlayAction> {
        Vec::new()
    }
}

/// No-op overlay for headless clients and tests that do not render drawings.
pub struct NoopOverlay;

impl Overlay for NoopOverlay {}

/// Every OS seam a client needs, boxed so the session is OS-neutral.
pub struct Backends {
    pub capture: Box<dyn Capture>,
    pub ax: Box<dyn Accessibility>,
    pub input: Box<dyn Input>,
    pub probe: Box<dyn ProcessProbe>,
    pub launcher: Box<dyn Launcher>,
    pub voice_out: Box<dyn VoiceOut>,
    pub overlay: Box<dyn Overlay>,
}
