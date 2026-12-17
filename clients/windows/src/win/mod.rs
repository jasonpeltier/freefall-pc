//! The real Windows backends. Compiled on Windows only; every decision they
//! make lives in the OS-neutral modules next to this one, tested on any OS.

pub mod audio;
pub mod ax;
pub mod capture;
pub mod input;
pub mod jpeg;
pub mod launcher;
pub mod monitor;
pub mod overlay;
pub mod probe;

use freefall_client_core::backend::Backends;
use freefall_client_core::privacy::TargetBinding;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};

use crate::winlist;

/// Once per process, on the thread that runs the session: per-monitor DPI
/// awareness (every coordinate is a physical pixel) and a COM apartment.
pub fn init() -> Result<(), String> {
    // SAFETY: process-wide settings, called before any window or COM object.
    unsafe {
        // Fails when already set (by a manifest): fine either way.
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
        if hr.is_err() {
            return Err(format!("COM: {}", windows::core::Error::from(hr)));
        }
    }
    Ok(())
}

/// The app instance for `--private NAME`: the process of the topmost visible
/// window whose executable is NAME.exe.
pub fn find_target(name: &str) -> Result<TargetBinding, String> {
    winlist::find_target(&probe::windows(), name, &probe::image_path)
}

/// Capture, UI Automation, input, launcher, voice output and the process probe.
/// `target` is the bound instance in Private mode; None for full screen.
pub fn backends(target: Option<TargetBinding>, background: bool) -> Result<Backends, String> {
    backends_with_voice(target, background, false)
}

/// Same as [`backends`], optionally enabling native WASAPI + SAPI voice output.
pub fn backends_with_voice(
    target: Option<TargetBinding>,
    background: bool,
    enable_voice_out: bool,
) -> Result<Backends, String> {
    backends_with_options(target, background, enable_voice_out, false, false)
}

/// Full Windows backend builder with optional WASAPI/SAPI voice output and
/// native Direct2D transparent click-through overlay (`draw` / `draw.visible`).
pub fn backends_with_options(
    target: Option<TargetBinding>,
    background: bool,
    enable_voice_out: bool,
    enable_overlay: bool,
    overlay_visible_in_capture: bool,
) -> Result<Backends, String> {
    backends_full(
        target,
        background,
        enable_voice_out,
        enable_overlay,
        overlay_visible_in_capture,
        crate::frame::MAX_WIDTH,
    )
}

/// Full Windows backend builder including configurable capture downscale width.
pub fn backends_full(
    target: Option<TargetBinding>,
    background: bool,
    enable_voice_out: bool,
    enable_overlay: bool,
    overlay_visible_in_capture: bool,
    capture_max_width: u32,
) -> Result<Backends, String> {
    backends_with_tts(
        target,
        background,
        enable_voice_out,
        enable_overlay,
        overlay_visible_in_capture,
        capture_max_width,
        None,
    )
}

/// Full Windows backend builder with optional streaming neural TTS callback.
pub fn backends_with_tts(
    target: Option<TargetBinding>,
    background: bool,
    enable_voice_out: bool,
    enable_overlay: bool,
    overlay_visible_in_capture: bool,
    capture_max_width: u32,
    neural_tts: Option<audio::NeuralTtsFn>,
) -> Result<Backends, String> {
    let voice_out: Box<dyn freefall_client_core::backend::VoiceOut> = if enable_voice_out {
        Box::new(audio::WinVoiceOut::start_with_tts(neural_tts)?)
    } else {
        Box::new(freefall_client_core::backend::SilentVoiceOut)
    };
    let overlay: Box<dyn freefall_client_core::backend::Overlay> = if enable_overlay {
        match overlay::WinOverlay::start(overlay_visible_in_capture) {
            Ok(o) => Box::new(o),
            Err(_) => Box::new(freefall_client_core::backend::NoopOverlay),
        }
    } else {
        Box::new(freefall_client_core::backend::NoopOverlay)
    };
    Ok(Backends {
        capture: Box::new(capture::WinCapture::with_max_width(target, capture_max_width)?),
        ax: Box::new(ax::WinAx::new(background)?),
        input: Box::new(input::WinInput::default()),
        probe: Box::new(probe::WinProbe),
        launcher: Box::new(launcher::WinLauncher::new(target)),
        voice_out,
        overlay,
    })
}
