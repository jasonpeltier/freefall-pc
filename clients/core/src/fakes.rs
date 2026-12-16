//! Fake OS backends: a fixture frame, a scripted accessibility tree, an input
//! recorder. They run on any OS and never touch the real screen, pointer or
//! keyboard, so the whole client is testable on a Mac.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use crate::backend::{
    Accessibility, AxAction, Backends, Capture, Frame, Input, Launcher, NoopOverlay, Overlay, SilentVoiceOut,
    UnsupportedLauncher, VoiceOut,
};
use crate::draw::{CompanionPose, DrawItem, OverlayAction};
use crate::plan::{Held, PlannedEvent};
use crate::privacy::{AxNode, CapturePlan, CaptureScope, ProcessProbe, TargetBinding, WindowInfo};
use crate::protocol::{AxElement, DisplayInfo, Mode};

/// 1280x800 JPEG: white, a blue button-sized block in the middle.
pub const FIXTURE_JPEG: &[u8] = include_bytes!("../fixtures/frame.jpg");
pub const FIXTURE_SIZE: [u32; 2] = [1280, 800];

pub struct FakeCapture {
    pub display: DisplayInfo,
    pub windows: Vec<WindowInfo>,
    /// The owner the next frames report (Private mode). None = full screen.
    pub owner: Option<TargetBinding>,
    pub grabs: Rc<RefCell<u32>>,
}

impl FakeCapture {
    pub fn new() -> Self {
        FakeCapture {
            display: DisplayInfo {
                id: 1,
                width_pt: 1280.0,
                height_pt: 800.0,
                scale: 1.0,
                origin: [0.0, 0.0],
            },
            windows: Vec::new(),
            owner: None,
            grabs: Rc::new(RefCell::new(0)),
        }
    }
}

impl Default for FakeCapture {
    fn default() -> Self {
        Self::new()
    }
}

impl Capture for FakeCapture {
    fn displays(&self) -> Vec<DisplayInfo> {
        vec![self.display.clone()]
    }
    fn display_bounds(&self, display: u32) -> Option<[f64; 4]> {
        (display == self.display.id).then_some([
            self.display.origin[0],
            self.display.origin[1],
            self.display.width_pt,
            self.display.height_pt,
        ])
    }
    fn windows(&self) -> Vec<WindowInfo> {
        self.windows.clone()
    }
    fn grab(&mut self, _display: u32, plan: &CapturePlan) -> Result<Frame, String> {
        *self.grabs.borrow_mut() += 1;
        // The fixture stands in for whatever the plan allows; Private-mode
        // frames report the owner the test set.
        let owner = if plan.keep.is_some() { self.owner } else { None };
        Ok(Frame {
            jpeg: FIXTURE_JPEG.to_vec(),
            width: FIXTURE_SIZE[0],
            height: FIXTURE_SIZE[1],
            owner,
        })
    }
}

#[derive(Default)]
pub struct FakeAccessibility {
    pub tree: Rc<RefCell<Vec<AxNode>>>,
    pub acted: Rc<RefCell<Vec<(String, AxAction)>>>,
    pub reads: Rc<RefCell<Vec<TargetBinding>>>,
}

impl Accessibility for FakeAccessibility {
    fn tree(&mut self, target: TargetBinding, _region: [f64; 4], _frame: [u32; 2]) -> Result<Vec<AxNode>, String> {
        self.reads.borrow_mut().push(target);
        Ok(self.tree.borrow().clone())
    }
    fn act(&mut self, _target: TargetBinding, element: &AxElement, action: &AxAction) -> Result<&'static str, String> {
        let name = element.title.clone().or(element.label.clone()).unwrap_or_default();
        self.acted.borrow_mut().push((name, action.clone()));
        Ok(match action {
            AxAction::Press => "ax-press",
            AxAction::Focus => "ax-focus",
            AxAction::Insert(_) => "ax-insert",
        })
    }
}

/// Records what would be posted and what the agent would hold. `fail_after`
/// makes the next post stop after that many events, like a SendInput call
/// that Windows cuts short; the fake then releases, as a real backend must.
#[derive(Default)]
pub struct FakeInput {
    pub posted: Rc<RefCell<Vec<(Mode, PlannedEvent)>>>,
    pub held: Rc<RefCell<Held>>,
    /// Every release, with what it let go of.
    pub released: Rc<RefCell<Vec<Vec<String>>>>,
    pub fail_after: Rc<RefCell<Option<usize>>>,
}

impl Input for FakeInput {
    fn name(&self) -> &'static str {
        "fake"
    }
    fn post(
        &mut self,
        events: &[PlannedEvent],
        mode: Mode,
        target: Option<TargetBinding>,
    ) -> Result<&'static str, String> {
        assert!(
            !mode.posts_nothing(),
            "dry-run and guide must never reach an input backend"
        );
        let cut = self.fail_after.borrow_mut().take();
        for e in events.iter().take(cut.unwrap_or(usize::MAX)) {
            self.posted.borrow_mut().push((mode, e.clone()));
            self.held.borrow_mut().apply(e);
        }
        if cut.is_some_and(|n| n < events.len()) {
            self.release_all()?;
            return Err("input: blocked part way (fake)".into());
        }
        Ok(if mode == Mode::Background && target.is_some() {
            "pid-events"
        } else {
            "hid-events"
        })
    }
    fn held(&self) -> Vec<String> {
        self.held.borrow().names()
    }
    fn release_all(&mut self) -> Result<Vec<String>, String> {
        let ups = self.held.borrow().release_events();
        self.release_with(ups)
    }
    fn let_go(&mut self) -> Result<Vec<String>, String> {
        let ups = self.held.borrow().let_go_events();
        self.release_with(ups)
    }
}

impl FakeInput {
    fn release_with(&mut self, ups: Vec<PlannedEvent>) -> Result<Vec<String>, String> {
        let names = self.held.borrow().names();
        let mode = self.posted.borrow().last().map(|(m, _)| *m).unwrap_or(Mode::Drive);
        self.posted.borrow_mut().extend(ups.into_iter().map(|e| (mode, e)));
        self.held.borrow_mut().clear();
        self.released.borrow_mut().push(names.clone());
        Ok(names)
    }
}

#[derive(Default, Clone)]
pub struct FakeProbe {
    pub alive: Rc<RefCell<HashMap<u32, u64>>>,
}

impl ProcessProbe for FakeProbe {
    fn start_time(&self, pid: u32) -> Option<u64> {
        self.alive.borrow().get(&pid).copied()
    }
}

pub type OpenedEntry = (String, Mode, Option<String>);

#[derive(Default, Clone)]
pub struct FakeLauncher {
    pub opened: Rc<RefCell<Vec<OpenedEntry>>>,
}

impl Launcher for FakeLauncher {
    fn open(&mut self, target: &str, mode: Mode, private_target: Option<&str>) -> Result<&'static str, String> {
        assert!(!mode.posts_nothing(), "dry-run and guide must never launch anything");
        self.opened
            .borrow_mut()
            .push((target.to_string(), mode, private_target.map(str::to_string)));
        Ok("noop")
    }
}

#[derive(Default, Clone)]
pub struct FakeVoiceOut {
    pub pcm_chunks: Rc<RefCell<Vec<Vec<u8>>>>,
    pub spoken: Rc<RefCell<Vec<String>>>,
    pub stops: Rc<RefCell<u32>>,
}

impl VoiceOut for FakeVoiceOut {
    fn play_pcm(&mut self, pcm: &[u8]) {
        self.pcm_chunks.borrow_mut().push(pcm.to_vec());
    }
    fn speak(&mut self, text: &str) {
        self.spoken.borrow_mut().push(text.to_string());
    }
    fn stop(&mut self) {
        *self.stops.borrow_mut() += 1;
    }
}

/// Handles to inspect the fakes after they are boxed into `Backends`.
pub struct FakeHandles {
    pub grabs: Rc<RefCell<u32>>,
    pub tree: Rc<RefCell<Vec<AxNode>>>,
    pub acted: Rc<RefCell<Vec<(String, AxAction)>>>,
    pub ax_reads: Rc<RefCell<Vec<TargetBinding>>>,
    pub posted: Rc<RefCell<Vec<(Mode, PlannedEvent)>>>,
    pub held: Rc<RefCell<Held>>,
    pub released: Rc<RefCell<Vec<Vec<String>>>>,
    pub fail_after: Rc<RefCell<Option<usize>>>,
    pub alive: Rc<RefCell<HashMap<u32, u64>>>,
}

/// Fake backends. `target` makes the fake capture report frames from that
/// app instance and lists one window for it; it is also alive in the probe.
/// Recording overlay for unit/session tests (`draw` + `draw.visible`).
#[derive(Default)]
pub struct FakeOverlay {
    pub items: Rc<RefCell<Vec<DrawItem>>>,
    pub companion: Rc<RefCell<CompanionPose>>,
    pub secure_rects: Rc<RefCell<Vec<[f64; 4]>>>,
    pub visible_in_capture: Rc<RefCell<bool>>,
    pub actions: Rc<RefCell<Vec<OverlayAction>>>,
    pub advertise_visible: bool,
}

impl FakeOverlay {
    pub fn new(advertise_visible: bool) -> Self {
        Self {
            advertise_visible,
            visible_in_capture: Rc::new(RefCell::new(advertise_visible)),
            ..Default::default()
        }
    }
}

impl Overlay for FakeOverlay {
    fn capabilities(&self) -> &'static [&'static str] {
        if self.advertise_visible {
            &["draw", "draw.visible"]
        } else {
            &["draw"]
        }
    }

    fn sync_board(&mut self, items: &[DrawItem], _now_s: f64) {
        *self.items.borrow_mut() = items.to_vec();
    }

    fn set_companion(&mut self, pose: &CompanionPose) {
        *self.companion.borrow_mut() = pose.clone();
    }

    fn set_visible_in_capture(&mut self, visible: bool) {
        *self.visible_in_capture.borrow_mut() = visible;
    }

    fn secure_field_rects(&mut self, _scope: &CaptureScope) -> Vec<[f64; 4]> {
        self.secure_rects.borrow().clone()
    }

    fn drain_actions(&mut self) -> Vec<OverlayAction> {
        std::mem::take(&mut *self.actions.borrow_mut())
    }
}

pub fn backends(target: Option<TargetBinding>) -> (Backends, FakeHandles) {
    let mut capture = FakeCapture::new();
    let probe = FakeProbe::default();
    if let Some(t) = target {
        capture.owner = Some(t);
        capture.windows.push(WindowInfo {
            owner: t,
            rect: [100.0, 100.0, 800.0, 500.0],
            on_screen: true,
        });
        probe.alive.borrow_mut().insert(t.pid, t.start_time);
    }
    let ax = FakeAccessibility::default();
    let input = FakeInput::default();
    let handles = FakeHandles {
        grabs: capture.grabs.clone(),
        tree: ax.tree.clone(),
        acted: ax.acted.clone(),
        ax_reads: ax.reads.clone(),
        posted: input.posted.clone(),
        held: input.held.clone(),
        released: input.released.clone(),
        fail_after: input.fail_after.clone(),
        alive: probe.alive.clone(),
    };
    (
        Backends {
            capture: Box::new(capture),
            ax: Box::new(ax),
            input: Box::new(input),
            probe: Box::new(probe),
            launcher: Box::new(UnsupportedLauncher),
            voice_out: Box::new(SilentVoiceOut),
            overlay: Box::new(NoopOverlay),
        },
        handles,
    )
}
