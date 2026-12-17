//! Low-level keyboard and mouse hook data to the core's user events, pure.
//! The real monitor (`win::monitor`) installs WH_KEYBOARD_LL and WH_MOUSE_LL
//! on a thread of its own, never swallows an event (always CallNextHookEx),
//! and feeds these to the session: Esc twice stops everything, other user
//! input while the agent works takes over.
//!
//! The agent's own SendInput records carry `EVENT_TAG` in dwExtraInfo, so the
//! arbiter ignores them. Input injected by any other program has another tag
//! and counts as the user's, which is the safe side. Background mode posts
//! window messages that never pass through these hooks.

use freefall_client_core::safety::{UserEvent, UserEventKind};

pub const WM_KEYDOWN: u32 = 0x0100;
pub const WM_KEYUP: u32 = 0x0101;
pub const WM_SYSKEYDOWN: u32 = 0x0104;
pub const WM_SYSKEYUP: u32 = 0x0105;
pub const WM_MOUSEMOVE: u32 = 0x0200;
pub const WM_LBUTTONDOWN: u32 = 0x0201;
pub const WM_LBUTTONUP: u32 = 0x0202;
pub const WM_RBUTTONDOWN: u32 = 0x0204;
pub const WM_RBUTTONUP: u32 = 0x0205;
pub const WM_MBUTTONDOWN: u32 = 0x0207;
pub const WM_MBUTTONUP: u32 = 0x0208;
pub const WM_MOUSEWHEEL: u32 = 0x020A;
pub const WM_XBUTTONDOWN: u32 = 0x020B;
pub const WM_XBUTTONUP: u32 = 0x020C;
pub const WM_MOUSEHWHEEL: u32 = 0x020E;
pub const VK_ESCAPE: u32 = 0x1B;
pub const VK_SPACE: u32 = 0x20;
pub const VK_F: u32 = 0x46;
pub const VK_M: u32 = 0x4D;
pub const VK_SHIFT: u32 = 0x10;
pub const VK_CONTROL: u32 = 0x11;
pub const VK_MENU: u32 = 0x12;
pub const VK_LSHIFT: u32 = 0xA0;
pub const VK_RSHIFT: u32 = 0xA1;
pub const VK_LCONTROL: u32 = 0xA2;
pub const VK_RCONTROL: u32 = 0xA3;
pub const VK_LMENU: u32 = 0xA4;
pub const VK_RMENU: u32 = 0xA5;

/// Configurable global push-to-talk chord (default `Ctrl+Space`, matching macOS).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PttShortcut {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub key_vk: u32,
}

impl PttShortcut {
    pub const fn ctrl_space() -> Self {
        PttShortcut {
            ctrl: true,
            shift: false,
            alt: false,
            key_vk: VK_SPACE,
        }
    }

    pub const fn ctrl_shift_space() -> Self {
        PttShortcut {
            ctrl: true,
            shift: true,
            alt: false,
            key_vk: VK_SPACE,
        }
    }

    pub const fn ctrl_shift_f() -> Self {
        PttShortcut {
            ctrl: true,
            shift: true,
            alt: false,
            key_vk: VK_F,
        }
    }

    pub const fn ctrl_alt_f() -> Self {
        PttShortcut {
            ctrl: true,
            shift: false,
            alt: true,
            key_vk: VK_F,
        }
    }

    pub const fn alt_space() -> Self {
        PttShortcut {
            ctrl: false,
            shift: false,
            alt: true,
            key_vk: VK_SPACE,
        }
    }

    pub const fn ctrl_shift_m() -> Self {
        PttShortcut {
            ctrl: true,
            shift: true,
            alt: false,
            key_vk: VK_M,
        }
    }

    pub const fn ctrl_alt_m() -> Self {
        PttShortcut {
            ctrl: true,
            shift: false,
            alt: true,
            key_vk: VK_M,
        }
    }

    /// Parse a persisted open-window shortcut name (`"off"` returns `None`).
    pub fn parse_open(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "ctrl+shift+f" => Some(Self::ctrl_shift_f()),
            "ctrl+alt+f" => Some(Self::ctrl_alt_f()),
            "alt+space" => Some(Self::alt_space()),
            _ => None,
        }
    }

    /// Parse a persisted live-mic mute/pause shortcut name (`"off"` returns `None`).
    pub fn parse_mute(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "ctrl+shift+m" => Some(Self::ctrl_shift_m()),
            "ctrl+alt+m" => Some(Self::ctrl_alt_m()),
            _ => None,
        }
    }
}

/// Transition reported by [`PttDetector`] from raw low-level keyboard hook events.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PttEvent {
    Pressed,
    Released,
}

/// Pure push-to-talk chord state machine fed by `WH_KEYBOARD_LL`. Ignores
/// agent-tagged input and deduplicates Windows key auto-repeat while held.
#[derive(Debug, Clone)]
pub struct PttDetector {
    shortcut: PttShortcut,
    ctrl_down: bool,
    shift_down: bool,
    alt_down: bool,
    active: bool,
}

impl PttDetector {
    pub fn new(shortcut: PttShortcut) -> Self {
        PttDetector {
            shortcut,
            ctrl_down: false,
            shift_down: false,
            alt_down: false,
            active: false,
        }
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    /// Observe one low-level keyboard hook event; returns `Pressed` or `Released`
    /// on transitions.
    pub fn observe(&mut self, wparam: u32, vk: u32, extra: usize) -> Option<PttEvent> {
        if extra as i64 == freefall_client_core::safety::EVENT_TAG {
            return None;
        }
        let down = match wparam {
            WM_KEYDOWN | WM_SYSKEYDOWN => true,
            WM_KEYUP | WM_SYSKEYUP => false,
            _ => return None,
        };
        match vk {
            VK_CONTROL | VK_LCONTROL | VK_RCONTROL => self.ctrl_down = down,
            VK_SHIFT | VK_LSHIFT | VK_RSHIFT => self.shift_down = down,
            VK_MENU | VK_LMENU | VK_RMENU => self.alt_down = down,
            _ => {}
        }
        // Exact modifier match avoids Ctrl+Shift+Space firing a Ctrl+Space shortcut.
        let mods_match = (self.ctrl_down == self.shortcut.ctrl)
            && (self.shift_down == self.shortcut.shift)
            && (self.alt_down == self.shortcut.alt);
        if down && vk == self.shortcut.key_vk && mods_match && !self.active {
            self.active = true;
            return Some(PttEvent::Pressed);
        }
        if self.active && (!mods_match || (!down && vk == self.shortcut.key_vk)) {
            self.active = false;
            return Some(PttEvent::Released);
        }
        None
    }
}

/// What a GetMessageW return value means for a message loop: a message to
/// dispatch (non-zero), WM_QUIT (0), or an error (-1). Treating -1 as a
/// message, as `BOOL::as_bool` does, spins the loop forever.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pumped {
    Message,
    Quit,
    Failed,
}

pub fn pumped(get_message: i32) -> Pumped {
    match get_message {
        0 => Pumped::Quit,
        -1 => Pumped::Failed,
        _ => Pumped::Message,
    }
}

/// When the hook thread dies, Esc twice can no longer be seen: the session
/// stops as if the user pressed it (fail-safe), and the run ends.
pub fn hooks_lost(t: f64) -> [UserEvent; 2] {
    let esc = |t| UserEvent {
        kind: UserEventKind::KeyDown { escape: true },
        tag: 0,
        t,
    };
    [esc(t), esc(t + 0.01)]
}

/// Input that stops a typed line in drive mode: a key or button press or a
/// scroll by the user, not the agent's own tagged input. Releases and plain
/// pointer moves do not count.
pub fn counts_as_user_input(e: &UserEvent) -> bool {
    e.tag != freefall_client_core::safety::EVENT_TAG
        && matches!(
            e.kind,
            UserEventKind::KeyDown { .. } | UserEventKind::MouseDown | UserEventKind::Scroll
        )
}

/// KBDLLHOOKSTRUCT fields to an event. `extra` is dwExtraInfo.
pub fn keyboard(wparam: u32, vk: u32, extra: usize, t: f64) -> Option<UserEvent> {
    let kind = match wparam {
        WM_KEYDOWN | WM_SYSKEYDOWN => UserEventKind::KeyDown {
            escape: vk == VK_ESCAPE,
        },
        WM_KEYUP | WM_SYSKEYUP => UserEventKind::KeyUp,
        _ => return None,
    };
    Some(UserEvent {
        kind,
        tag: extra as i64,
        t,
    })
}

/// MSLLHOOKSTRUCT fields to an event. `extra` is dwExtraInfo.
pub fn mouse(wparam: u32, extra: usize, t: f64) -> Option<UserEvent> {
    let kind = match wparam {
        WM_MOUSEMOVE => UserEventKind::MouseMove,
        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN => UserEventKind::MouseDown,
        WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP | WM_XBUTTONUP => UserEventKind::MouseUp,
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => UserEventKind::Scroll,
        _ => return None,
    };
    Some(UserEvent {
        kind,
        tag: extra as i64,
        t,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::EXTRA_INFO;
    use freefall_client_core::safety::{Decision, InputArbiter};

    #[test]
    fn user_escape_twice_kills_and_agent_input_is_ignored() {
        let mut a = InputArbiter::new();
        let esc = |t| keyboard(WM_KEYDOWN, VK_ESCAPE, 0, t).unwrap();
        assert_eq!(a.observe(esc(0.0), true), Decision::Interrupt);
        assert_eq!(a.observe(esc(0.4), true), Decision::KillAll);
        // The agent's own Esc (tagged) never counts toward Esc twice.
        let mut a = InputArbiter::new();
        let ours = |t| keyboard(WM_KEYDOWN, VK_ESCAPE, EXTRA_INFO, t).unwrap();
        assert_eq!(a.observe(ours(0.0), true), Decision::Ignore);
        assert_eq!(a.observe(ours(0.1), true), Decision::Ignore);
        assert!(!a.kill.stopped());
    }

    #[test]
    fn a_failed_message_loop_stops_instead_of_spinning() {
        assert_eq!(pumped(1), Pumped::Message);
        assert_eq!(pumped(0), Pumped::Quit);
        assert_eq!(pumped(-1), Pumped::Failed, "-1 is an error, not a message");
        let mut a = InputArbiter::new();
        let d: Vec<Decision> = hooks_lost(5.0).into_iter().map(|e| a.observe(e, false)).collect();
        assert_eq!(d.last(), Some(&Decision::KillAll), "losing the hooks stops the session");
    }

    #[test]
    fn user_clicks_take_over_and_unknown_messages_are_skipped() {
        let mut a = InputArbiter::new();
        assert_eq!(
            a.observe(mouse(WM_LBUTTONDOWN, 0, 1.0).unwrap(), true),
            Decision::Interrupt
        );
        assert_eq!(
            a.observe(mouse(WM_LBUTTONDOWN, EXTRA_INFO, 1.1).unwrap(), true),
            Decision::Ignore
        );
        assert_eq!(
            keyboard(WM_SYSKEYDOWN, 0x12, 0, 0.0).unwrap().kind,
            UserEventKind::KeyDown { escape: false }
        );
        assert_eq!(mouse(WM_MOUSEHWHEEL, 0, 0.0).unwrap().kind, UserEventKind::Scroll);
        assert!(mouse(0x0999, 0, 0.0).is_none());
        assert!(keyboard(0x0999, VK_ESCAPE, 0, 0.0).is_none());
    }

    #[test]
    fn only_the_users_presses_and_scrolls_stop_a_typed_line() {
        let user = |e: Option<UserEvent>| counts_as_user_input(&e.unwrap());
        assert!(user(keyboard(WM_KEYDOWN, VK_ESCAPE, 0, 0.0)));
        assert!(user(keyboard(WM_SYSKEYDOWN, 0x12, 0, 0.0)));
        assert!(user(mouse(WM_RBUTTONDOWN, 0, 0.0)));
        assert!(user(mouse(WM_MOUSEWHEEL, 0, 0.0)));
        // The agent's own typing is tagged and never stops itself.
        assert!(!user(keyboard(WM_KEYDOWN, 0x41, EXTRA_INFO, 0.0)));
        assert!(!user(mouse(WM_LBUTTONDOWN, EXTRA_INFO, 0.0)));
        // Releases and a bumped mouse do not count.
        assert!(!user(keyboard(WM_KEYUP, 0x10, 0, 0.0)));
        assert!(!user(mouse(WM_LBUTTONUP, 0, 0.0)));
        assert!(!user(mouse(WM_MOUSEMOVE, 0, 0.0)));
    }

    #[test]
    fn ptt_detector_handles_hold_repeat_release_and_ignores_agent_keys() {
        let mut ptt = PttDetector::new(PttShortcut::ctrl_space());
        // Space alone does not trigger.
        assert_eq!(ptt.observe(WM_KEYDOWN, VK_SPACE, 0), None);
        assert_eq!(ptt.observe(WM_KEYUP, VK_SPACE, 0), None);
        // Ctrl+Space presses once and ignores auto-repeat.
        assert_eq!(ptt.observe(WM_KEYDOWN, VK_LCONTROL, 0), None);
        assert_eq!(ptt.observe(WM_KEYDOWN, VK_SPACE, 0), Some(PttEvent::Pressed));
        assert_eq!(ptt.observe(WM_KEYDOWN, VK_SPACE, 0), None);
        assert!(ptt.is_active());
        // Agent-injected release is ignored.
        assert_eq!(ptt.observe(WM_KEYUP, VK_SPACE, EXTRA_INFO), None);
        assert!(ptt.is_active());
        // Releasing Space ends the hold; releasing Ctrl afterwards emits nothing.
        assert_eq!(ptt.observe(WM_KEYUP, VK_SPACE, 0), Some(PttEvent::Released));
        assert!(!ptt.is_active());
        assert_eq!(ptt.observe(WM_KEYUP, VK_LCONTROL, 0), None);
        // Releasing Ctrl while Space is still down also ends the hold.
        assert_eq!(ptt.observe(WM_KEYDOWN, VK_RCONTROL, 0), None);
        assert_eq!(ptt.observe(WM_KEYDOWN, VK_SPACE, 0), Some(PttEvent::Pressed));
        assert_eq!(ptt.observe(WM_KEYUP, VK_RCONTROL, 0), Some(PttEvent::Released));
    }

    #[test]
    fn open_shortcut_parses_and_does_not_collide_with_ptt() {
        assert_eq!(PttShortcut::parse_open("off"), None);
        let open_sc = PttShortcut::parse_open("ctrl+shift+f").unwrap();
        let mut open = PttDetector::new(open_sc);
        let mut ptt = PttDetector::new(PttShortcut::ctrl_space());
        // Pressing Ctrl+Shift+F fires open once and never fires Ctrl+Space PTT.
        assert_eq!(open.observe(WM_KEYDOWN, VK_LCONTROL, 0), None);
        assert_eq!(ptt.observe(WM_KEYDOWN, VK_LCONTROL, 0), None);
        assert_eq!(open.observe(WM_KEYDOWN, VK_LSHIFT, 0), None);
        assert_eq!(ptt.observe(WM_KEYDOWN, VK_LSHIFT, 0), None);
        assert_eq!(open.observe(WM_KEYDOWN, VK_F, 0), Some(PttEvent::Pressed));
        assert_eq!(open.observe(WM_KEYDOWN, VK_F, 0), None); // auto-repeat ignored
        assert_eq!(ptt.observe(WM_KEYDOWN, VK_F, 0), None);
        assert_eq!(ptt.observe(WM_KEYDOWN, VK_SPACE, 0), None); // Shift held -> not Ctrl+Space

        // Mute shortcut parses cleanly and never collides with open or PTT.
        assert_eq!(PttShortcut::parse_mute("off"), None);
        let mute_sc = PttShortcut::parse_mute("ctrl+shift+m").unwrap();
        let mut mute = PttDetector::new(mute_sc);
        assert_eq!(mute.observe(WM_KEYDOWN, VK_LCONTROL, 0), None);
        assert_eq!(mute.observe(WM_KEYDOWN, VK_LSHIFT, 0), None);
        assert_eq!(mute.observe(WM_KEYDOWN, VK_M, 0), Some(PttEvent::Pressed));
        assert_eq!(mute.observe(WM_KEYDOWN, VK_M, 0), None);
    }
}
