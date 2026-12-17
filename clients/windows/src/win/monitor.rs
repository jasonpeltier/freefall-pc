//! The user-input monitor: WH_KEYBOARD_LL and WH_MOUSE_LL on a thread of its
//! own with a message loop. Every event is passed on (CallNextHookEx); a copy
//! goes to the session through a channel, via [`crate::hooks`]. Esc twice
//! stops everything; other user input while the agent works takes over.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use freefall_client_core::safety::UserEvent;
use windows::Win32::Foundation::{HINSTANCE, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, HC_ACTION, KBDLLHOOKSTRUCT, MSG, MSLLHOOKSTRUCT, PostThreadMessageW,
    SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_QUIT,
};

use crate::hooks::{self, PttDetector, PttEvent, PttShortcut, Pumped};

type PttSink = (PttDetector, Sender<PttEvent>);

static SINK: OnceLock<Mutex<Option<Sender<UserEvent>>>> = OnceLock::new();
static PTT_SINK: OnceLock<Mutex<Option<PttSink>>> = OnceLock::new();
static OPEN_SINK: OnceLock<Mutex<Option<PttSink>>> = OnceLock::new();
static MUTE_SINK: OnceLock<Mutex<Option<PttSink>>> = OnceLock::new();
/// Set when GetMessageW fails on the hook thread (the hooks are gone).
static LOST: AtomicBool = AtomicBool::new(false);
static CLOCK: OnceLock<Instant> = OnceLock::new();

fn now() -> f64 {
    CLOCK.get_or_init(Instant::now).elapsed().as_secs_f64()
}

/// Key or button presses and scrolls by the user (not the agent's own
/// tagged input), counted on the hook thread. Drive mode reads it between
/// typed characters to stop a long line at once (`keys::TypingWatch`); the
/// events still go to the session, which decides Esc twice or a takeover.
static USER_INPUT: AtomicU64 = AtomicU64::new(0);

/// The user-input count; `u64::MAX` once the hooks are lost (Esc twice can
/// no longer be seen, so typing stops).
pub fn user_input_count() -> u64 {
    if LOST.load(Ordering::SeqCst) {
        return u64::MAX;
    }
    USER_INPUT.load(Ordering::SeqCst)
}

fn forward(e: Option<UserEvent>) {
    if let Some(e) = &e
        && hooks::counts_as_user_input(e)
    {
        USER_INPUT.fetch_add(1, Ordering::SeqCst);
    }
    if let (Some(e), Some(sink)) = (e, SINK.get())
        && let Ok(guard) = sink.lock()
        && let Some(tx) = guard.as_ref()
    {
        let _ = tx.send(e);
    }
}

unsafe extern "system" fn keyboard(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: for HC_ACTION, lparam points to a KBDLLHOOKSTRUCT.
        let k = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        if let Some(ptt_lock) = PTT_SINK.get()
            && let Ok(mut guard) = ptt_lock.lock()
            && let Some((detector, tx)) = guard.as_mut()
            && let Some(ev) = detector.observe(wparam.0 as u32, k.vkCode, k.dwExtraInfo)
        {
            let _ = tx.send(ev);
        }
        if let Some(open_lock) = OPEN_SINK.get()
            && let Ok(mut guard) = open_lock.lock()
            && let Some((detector, tx)) = guard.as_mut()
            && let Some(ev) = detector.observe(wparam.0 as u32, k.vkCode, k.dwExtraInfo)
        {
            let _ = tx.send(ev);
        }
        if let Some(mute_lock) = MUTE_SINK.get()
            && let Ok(mut guard) = mute_lock.lock()
            && let Some((detector, tx)) = guard.as_mut()
            && let Some(ev) = detector.observe(wparam.0 as u32, k.vkCode, k.dwExtraInfo)
        {
            let _ = tx.send(ev);
        }
        forward(hooks::keyboard(wparam.0 as u32, k.vkCode, k.dwExtraInfo, now()));
    }
    // SAFETY: always pass the event on; the monitor never swallows input.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

unsafe extern "system" fn mouse(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: for HC_ACTION, lparam points to an MSLLHOOKSTRUCT.
        let m = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
        forward(hooks::mouse(wparam.0 as u32, m.dwExtraInfo, now()));
    }
    // SAFETY: as above.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// Returns `true` while the physical key `vk` is currently held down.
/// Used as a watchdog so Push-to-Talk never gets stuck if an elevated window
/// swallows a `WM_KEYUP` event.
pub fn is_vk_physically_down(vk: u32) -> bool {
    // SAFETY: GetAsyncKeyState is thread-safe and reads the current hardware key state.
    (unsafe { GetAsyncKeyState(vk as i32) } as u16 & 0x8000) != 0
}

pub struct Monitor {
    rx: Receiver<UserEvent>,
    ptt_rx: Option<Receiver<PttEvent>>,
    open_rx: Option<Receiver<PttEvent>>,
    mute_rx: Option<Receiver<PttEvent>>,
    thread: u32,
}

impl Monitor {
    /// Install both hooks. One monitor per process.
    pub fn start() -> Result<Monitor, String> {
        Self::start_with_all_shortcuts(None, None, None)
    }

    /// Install both hooks with an optional global push-to-talk shortcut detector.
    pub fn start_with_ptt(shortcut: Option<PttShortcut>) -> Result<Monitor, String> {
        Self::start_with_all_shortcuts(shortcut, None, None)
    }

    /// Install both hooks with optional global push-to-talk and open-window shortcuts.
    pub fn start_with_shortcuts(
        ptt_shortcut: Option<PttShortcut>,
        open_shortcut: Option<PttShortcut>,
    ) -> Result<Monitor, String> {
        Self::start_with_all_shortcuts(ptt_shortcut, open_shortcut, None)
    }

    /// Install both hooks with optional global push-to-talk, open-window, and live-mute shortcuts.
    pub fn start_with_all_shortcuts(
        ptt_shortcut: Option<PttShortcut>,
        open_shortcut: Option<PttShortcut>,
        mute_shortcut: Option<PttShortcut>,
    ) -> Result<Monitor, String> {
        let (tx, rx) = channel();
        let sink = SINK.get_or_init(|| Mutex::new(None));
        *sink.lock().map_err(|_| "monitor: poisoned")? = Some(tx);
        let ptt_rx = if let Some(sc) = ptt_shortcut {
            let (ptx, prx) = channel();
            let psink = PTT_SINK.get_or_init(|| Mutex::new(None));
            *psink.lock().map_err(|_| "monitor: ptt poisoned")? = Some((PttDetector::new(sc), ptx));
            Some(prx)
        } else {
            if let Some(psink) = PTT_SINK.get()
                && let Ok(mut g) = psink.lock()
            {
                *g = None;
            }
            None
        };
        let open_rx = if let Some(sc) = open_shortcut {
            let (otx, orx) = channel();
            let osink = OPEN_SINK.get_or_init(|| Mutex::new(None));
            *osink.lock().map_err(|_| "monitor: open poisoned")? = Some((PttDetector::new(sc), otx));
            Some(orx)
        } else {
            if let Some(osink) = OPEN_SINK.get()
                && let Ok(mut g) = osink.lock()
            {
                *g = None;
            }
            None
        };
        let mute_rx = if let Some(sc) = mute_shortcut {
            let (mtx, mrx) = channel();
            let msink = MUTE_SINK.get_or_init(|| Mutex::new(None));
            *msink.lock().map_err(|_| "monitor: mute poisoned")? = Some((PttDetector::new(sc), mtx));
            Some(mrx)
        } else {
            if let Some(msink) = MUTE_SINK.get()
                && let Ok(mut g) = msink.lock()
            {
                *g = None;
            }
            None
        };
        now();
        let (ready_tx, ready_rx) = channel::<Result<u32, String>>();
        std::thread::Builder::new()
            .name("freefall-input-monitor".into())
            .spawn(move || {
                // SAFETY: hooks are installed and removed on this thread, which
                // runs the message loop they need.
                unsafe {
                    let module = GetModuleHandleW(None).ok().map(|m| HINSTANCE(m.0));
                    let kb = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard), module, 0);
                    let ms = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse), module, 0);
                    let (kb, ms) = match (kb, ms) {
                        (Ok(kb), Ok(ms)) => (kb, ms),
                        (kb, ms) => {
                            if let Ok(h) = kb {
                                let _ = UnhookWindowsHookEx(h);
                            }
                            if let Ok(h) = ms {
                                let _ = UnhookWindowsHookEx(h);
                            }
                            let _ = ready_tx.send(Err("monitor: cannot install the low-level hooks".into()));
                            return;
                        }
                    };
                    let _ = ready_tx.send(Ok(GetCurrentThreadId()));
                    let mut msg = MSG::default();
                    loop {
                        match hooks::pumped(GetMessageW(&mut msg, None, 0, 0).0) {
                            Pumped::Message => {
                                let _ = TranslateMessage(&msg);
                                DispatchMessageW(&msg);
                            }
                            Pumped::Quit => break,
                            Pumped::Failed => {
                                // Never spin on -1: end the loop and stop the session.
                                LOST.store(true, Ordering::SeqCst);
                                break;
                            }
                        }
                    }
                    let _ = UnhookWindowsHookEx(kb);
                    let _ = UnhookWindowsHookEx(ms);
                }
            })
            .map_err(|e| format!("monitor: {e}"))?;
        let thread = ready_rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| "monitor: hook thread did not start")??;
        Ok(Monitor {
            rx,
            ptt_rx,
            open_rx,
            mute_rx,
            thread,
        })
    }

    /// Drain push-to-talk press/release transitions since the last call.
    pub fn drain_ptt(&self) -> Vec<PttEvent> {
        self.ptt_rx.as_ref().map(|r| r.try_iter().collect()).unwrap_or_default()
    }

    /// Returns `true` if the global open-window shortcut was triggered since the last poll.
    pub fn drain_open_triggered(&self) -> bool {
        self.open_rx
            .as_ref()
            .map(|r| r.try_iter().any(|ev| ev == PttEvent::Pressed))
            .unwrap_or(false)
    }

    /// Returns `true` if the global live-mute shortcut was triggered since the last poll.
    pub fn drain_mute_triggered(&self) -> bool {
        self.mute_rx
            .as_ref()
            .map(|r| r.try_iter().any(|ev| ev == PttEvent::Pressed))
            .unwrap_or(false)
    }

    /// Everything the user did since the last call. If the hook thread died,
    /// Esc twice can no longer be seen: report it as pressed (fail-safe).
    pub fn drain(&self) -> Vec<UserEvent> {
        let mut events: Vec<UserEvent> = self.rx.try_iter().collect();
        if LOST.swap(false, Ordering::SeqCst) {
            events.extend(hooks::hooks_lost(now()));
        }
        events
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        if let Some(sink) = SINK.get()
            && let Ok(mut g) = sink.lock()
        {
            *g = None;
        }
        if let Some(psink) = PTT_SINK.get()
            && let Ok(mut g) = psink.lock()
        {
            *g = None;
        }
        if let Some(osink) = OPEN_SINK.get()
            && let Ok(mut g) = osink.lock()
        {
            *g = None;
        }
        if let Some(msink) = MUTE_SINK.get()
            && let Ok(mut g) = msink.lock()
        {
            *g = None;
        }
        // SAFETY: ends the hook thread's message loop; it unhooks itself.
        unsafe {
            let _ = PostThreadMessageW(self.thread, WM_QUIT, WPARAM(0), LPARAM(0));
        }
    }
}
