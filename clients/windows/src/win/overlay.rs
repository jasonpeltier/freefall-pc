//! Native Windows transparent click-through overlay (Direct2D + DirectWrite
//! rendered into a premultiplied 32-bit BGRA DIB and presented atomically via
//! `UpdateLayeredWindow`).
//!
//! Window properties & interactive controls:
//! - Default `WS_EX_TOPMOST | WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW`
//!   so mouse clicks pass straight through to underlying apps and Freefall never
//!   steals focus (`WM_MOUSEACTIVATE` returns `MA_NOACTIVATE`).
//! - Temporarily removes `WS_EX_TRANSPARENT` **only** while the user's cursor is
//!   over an interactive overlay control (floating Approve/Cancel confirmation
//!   pill, hover `×` dismiss button, or `Copy` button on glass cards), and drops
//!   any click tagged with `safety::EVENT_TAG` so the agent can never click its
//!   own confirmation pill.
//! - Tracks each drawing's underlying `HWND` (`GetWindowRect`) so drawings glide
//!   smoothly when you drag a window (`draw.event` `moved` after 0.5 s settle)
//!   and auto-dismiss if the window closes or minimizes.
//! - `SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)` vs `WDA_NONE` controls
//!   whether the model sees its own Guide marks (`draw.visible`).

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use freefall_client_core::backend::Overlay;
use freefall_client_core::draw::{
    self, CompanionPose, CompanionState, ConfirmPill, DrawItem, DrawShape, HudPill, OverlayAction, Rgba, ScreenGeometry,
};
use freefall_client_core::privacy::CaptureScope;
use freefall_client_core::safety;
use windows::Win32::Foundation::{COLORREF, HANDLE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_BEGIN_HOLLOW,
    D2D1_FIGURE_END_CLOSED, D2D1_FIGURE_END_OPEN, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_CAP_STYLE_ROUND, D2D1_ELLIPSE, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_LINE_JOIN_ROUND,
    D2D1_QUADRATIC_BEZIER_SEGMENT, D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_ROUNDED_RECT,
    D2D1_STROKE_STYLE_PROPERTIES, D2D1CreateFactory, ID2D1DCRenderTarget, ID2D1Factory, ID2D1SolidColorBrush,
    ID2D1StrokeStyle,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_BOLD,
    DWRITE_FONT_WEIGHT_REGULAR, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_WORD_WRAPPING_WRAP, DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, CreateCompatibleDC,
    CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, HBITMAP, HDC, HGDIOBJ, SelectObject,
};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWL_EXSTYLE,
    GetCursorPos, GetMessageExtraInfo, GetSystemMetrics, GetWindowLongPtrW, GetWindowRect, HMENU, IsIconic, IsWindow,
    IsWindowVisible, MA_NOACTIVATE, MSG, PM_REMOVE, PeekMessageW, PostQuitMessage, RegisterClassW, SM_CXSCREEN,
    SM_CXVIRTUALSCREEN, SM_CYSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SW_HIDE,
    SW_SHOWNOACTIVATE, SetWindowDisplayAffinity, SetWindowLongPtrW, SetWindowPos, ShowWindow, TranslateMessage,
    ULW_ALPHA, UpdateLayeredWindow, WDA_EXCLUDEFROMCAPTURE, WDA_NONE, WM_DESTROY, WM_LBUTTONUP, WM_MOUSEACTIVATE,
    WM_RBUTTONUP, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
    WS_POPUP,
};
use windows::core::{PCWSTR, w};

use super::{ax, probe};

const CF_UNICODETEXT: u32 = 13;
const MOVE_SETTLE_MS: u64 = 500;

macro_rules! pt {
    ($x:expr, $y:expr) => {{
        let mut p = D2D1_ELLIPSE::default().point;
        p.X = $x;
        p.Y = $y;
        p
    }};
}

thread_local! {
    /// Clicks received by `wnd_proc` on the overlay GUI thread: `(screen_x, screen_y, is_right)`.
    static PENDING_CLICKS: RefCell<Vec<(f64, f64, bool)>> = const { RefCell::new(Vec::new()) };
}

enum OverlayMsg {
    SyncBoard { items: Vec<DrawItem>, now_s: f64 },
    SetCompanion(CompanionPose),
    SetVisibleInCapture(bool),
    Shutdown,
}

/// Handle to the background Win32 click-through overlay thread.
pub struct WinOverlay {
    tx: Sender<OverlayMsg>,
    action_rx: Receiver<OverlayAction>,
    advertise_visible: bool,
    thread: Option<JoinHandle<()>>,
}

impl WinOverlay {
    pub fn start(visible_in_capture: bool) -> Result<Self, String> {
        let (tx, rx) = mpsc::channel();
        let (action_tx, action_rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
        let thread = thread::Builder::new()
            .name("freefall-win-overlay".into())
            .spawn(move || overlay_thread(rx, action_tx, ready_tx, visible_in_capture))
            .map_err(|e| format!("overlay thread: {e}"))?;
        match ready_rx.recv_timeout(Duration::from_secs(3)) {
            Ok(Ok(())) => Ok(WinOverlay {
                tx,
                action_rx,
                advertise_visible: visible_in_capture,
                thread: Some(thread),
            }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => Err("overlay window did not initialize in time".into()),
        }
    }

    /// Push a visual demo (box, curved arrow, step badge, glass answer card with
    /// hover Copy + `×`, and companion cursor) so the user can preview the overlay.
    pub fn show_demo(&mut self) {
        let (vx, vy, vw, vh) = virtual_screen_rect();
        let cx = vx as f64 + (vw as f64) * 0.5;
        let cy = vy as f64 + (vh as f64) * 0.45;
        let now = 0.0;
        let demo_items = vec![
            DrawItem {
                internal_id: 1,
                name: Some("demo_box".into()),
                shape: DrawShape::Box,
                geometry: ScreenGeometry::Rect([cx - 180.0, cy - 60.0, 220.0, 74.0]),
                step: None,
                text: Some("Guide Highlight Box".into()),
                color: Rgba::CORAL,
                width: 3.0,
                keep: false,
                straight: false,
                speed: 700.0,
                created_at: now,
                life_s: 8.0,
            },
            DrawItem {
                internal_id: 2,
                name: Some("demo_arrow".into()),
                shape: DrawShape::Arrow,
                geometry: ScreenGeometry::Line {
                    x1: cx - 320.0,
                    y1: cy - 150.0,
                    x2: cx - 185.0,
                    y2: cy - 28.0,
                },
                step: None,
                text: Some("Click-through Arrow".into()),
                color: Rgba::from_name("cyan").unwrap_or(Rgba::CORAL),
                width: 3.5,
                keep: false,
                straight: false,
                speed: 700.0,
                created_at: now,
                life_s: 8.0,
            },
            DrawItem {
                internal_id: 3,
                name: Some("demo_step".into()),
                shape: DrawShape::Step,
                geometry: ScreenGeometry::Point([cx - 180.0, cy - 60.0]),
                step: Some(1),
                text: Some("Step 1".into()),
                color: Rgba::CORAL,
                width: 3.0,
                keep: false,
                straight: false,
                speed: 700.0,
                created_at: now,
                life_s: 8.0,
            },
            DrawItem {
                internal_id: 4,
                name: Some("demo_card".into()),
                shape: DrawShape::Answer,
                geometry: ScreenGeometry::FloatingCard([cx + 70.0, cy - 95.0, 360.0, 140.0]),
                step: None,
                text: Some(
                    "Freefall Interactive Overlay Active\n• Hover card to Copy or click × to dismiss\n• Box interior stays 100% click-through\n• Press Esc once to clear all drawings"
                        .into(),
                ),
                color: Rgba::from_name("green").unwrap_or(Rgba::CORAL),
                width: 3.0,
                keep: false,
                straight: false,
                speed: 700.0,
                created_at: now,
                life_s: 8.0,
            },
        ];
        let _ = self.tx.send(OverlayMsg::SyncBoard {
            items: demo_items,
            now_s: now,
        });
        let _ = self.tx.send(OverlayMsg::SetCompanion(CompanionPose {
            visible: true,
            state: CompanionState::Working,
            target: Some([cx - 70.0, cy - 22.0]),
            mic_level: 0.35,
            label: Some("Guide Overlay".into()),
            bubble: None,
            confirm: None,
            hud: Some(HudPill {
                title: "Freefall · Live".into(),
                subtitle: "Say \"freefall pause\" or Ctrl+Shift+M to pause".into(),
                paused: false,
                live: true,
                mic_level: 0.35,
            }),
            ripple_at: Some(([cx - 70.0, cy - 22.0], now)),
        }));
    }
}

impl Overlay for WinOverlay {
    fn capabilities(&self) -> &'static [&'static str] {
        if self.advertise_visible {
            &["draw", "draw.visible"]
        } else {
            &["draw"]
        }
    }

    fn sync_board(&mut self, items: &[DrawItem], now_s: f64) {
        let _ = self.tx.send(OverlayMsg::SyncBoard {
            items: items.to_vec(),
            now_s,
        });
    }

    fn set_companion(&mut self, pose: &CompanionPose) {
        let _ = self.tx.send(OverlayMsg::SetCompanion(pose.clone()));
    }

    fn set_visible_in_capture(&mut self, visible: bool) {
        self.advertise_visible = visible;
        let _ = self.tx.send(OverlayMsg::SetVisibleInCapture(visible));
    }

    fn secure_field_rects(&mut self, scope: &CaptureScope) -> Vec<[f64; 4]> {
        ax::password_field_rects(scope)
    }

    fn drain_actions(&mut self) -> Vec<OverlayAction> {
        let mut out = Vec::new();
        while let Ok(a) = self.action_rx.try_recv() {
            out.push(a);
        }
        out
    }
}

impl Drop for WinOverlay {
    fn drop(&mut self) {
        let _ = self.tx.send(OverlayMsg::Shutdown);
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

fn primary_monitor_rect() -> [f64; 4] {
    // SAFETY: GetSystemMetrics reads primary display dimensions.
    unsafe {
        let w = GetSystemMetrics(SM_CXSCREEN).max(640) as f64;
        let h = GetSystemMetrics(SM_CYSCREEN).max(480) as f64;
        [0.0, 0.0, w, h]
    }
}

fn virtual_screen_rect() -> (i32, i32, i32, i32) {
    // SAFETY: read-only Win32 metrics query.
    unsafe {
        let x = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let y = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let mut w = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let mut h = GetSystemMetrics(SM_CYVIRTUALSCREEN);
        if w <= 0 || h <= 0 {
            w = GetSystemMetrics(SM_CXSCREEN).max(1280);
            h = GetSystemMetrics(SM_CYSCREEN).max(720);
        }
        (x, y, w, h)
    }
}

fn cursor_pos() -> Option<[f64; 2]> {
    let mut pt = POINT::default();
    // SAFETY: read-only pointer coordinate query.
    unsafe {
        GetCursorPos(&mut pt).ok()?;
    }
    Some([pt.x as f64, pt.y as f64])
}

/// Toggle `WS_EX_TRANSPARENT` cleanly so the overlay only accepts clicks while
/// the cursor is over an interactive control (Approve/Cancel, `×`, `Copy`).
fn set_interactive(hwnd: HWND, interactive: bool) {
    // SAFETY: modifies only this overlay window's `WS_EX_TRANSPARENT` flag.
    unsafe {
        let cur = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let flag = WS_EX_TRANSPARENT.0 as isize;
        let next = if interactive { cur & !flag } else { cur | flag };
        if next != cur {
            let _ = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, next);
        }
    }
}

/// Copy plain UTF-16 text to the Windows clipboard (used by the hover `Copy`
/// button on `Card` and `Answer` drawings).
fn copy_to_clipboard(hwnd: HWND, text: &str) -> bool {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = wide.len() * 2;
    // SAFETY: standard Win32 clipboard sequence owning `HGLOBAL` until transferred.
    unsafe {
        if OpenClipboard(Some(hwnd)).is_err() {
            return false;
        }
        let ok = (|| {
            if EmptyClipboard().is_err() {
                return false;
            }
            let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, bytes) else {
                return false;
            };
            let dst = GlobalLock(hmem);
            if dst.is_null() {
                return false;
            }
            std::ptr::copy_nonoverlapping(wide.as_ptr().cast::<u8>(), dst.cast::<u8>(), bytes);
            let _ = GlobalUnlock(hmem);
            SetClipboardData(CF_UNICODETEXT, Some(HANDLE(hmem.0))).is_ok()
        })();
        let _ = CloseClipboard();
        ok
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_LBUTTONUP | WM_RBUTTONUP => {
            // Security guard: drop any mouse click injected by Freefall itself (`EVENT_TAG`)
            // so the agent can NEVER click its own Approve/Cancel pill.
            let extra = unsafe { GetMessageExtraInfo().0 as usize };
            if extra == safety::EVENT_TAG as usize {
                return LRESULT(0);
            }
            if let Some([x, y]) = cursor_pos() {
                let is_right = msg == WM_RBUTTONUP;
                PENDING_CLICKS.with(|q| q.borrow_mut().push((x, y, is_right)));
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Tracks the underlying top-level window so attached drawings move with it.
struct WindowAnchor {
    hwnd: HWND,
    last_left: i32,
    last_top: i32,
    moved_at: Option<Instant>,
}

fn find_anchor_window(overlay_hwnd: HWND, pt: [f64; 2]) -> Option<WindowAnchor> {
    let self_raw = overlay_hwnd.0 as isize;
    for (raw, info) in probe::windows() {
        if raw == self_raw || !info.on_screen {
            continue;
        }
        if draw::point_in_rect(pt[0], pt[1], info.rect) {
            let hwnd = HWND(raw as *mut c_void);
            let mut r = RECT::default();
            // SAFETY: read-only rect query for an enumerated top-level window.
            let ok = unsafe { GetWindowRect(hwnd, &mut r).is_ok() };
            if ok {
                return Some(WindowAnchor {
                    hwnd,
                    last_left: r.left,
                    last_top: r.top,
                    moved_at: None,
                });
            }
        }
    }
    None
}

struct DibSurface {
    hdc: HDC,
    hbmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    width: i32,
    height: i32,
}

impl DibSurface {
    fn new(width: i32, height: i32) -> Result<Self, String> {
        // SAFETY: allocates a top-down 32-bit BGRA DIB section in a memory DC.
        unsafe {
            let hdc = CreateCompatibleDC(None);
            if hdc.is_invalid() {
                return Err("CreateCompatibleDC failed".into());
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width,
                    biHeight: -height, // top-down
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut c_void = std::ptr::null_mut();
            let hbmp = CreateDIBSection(Some(hdc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
                .map_err(|e| format!("CreateDIBSection: {e}"))?;
            if hbmp.is_invalid() || bits.is_null() {
                let _ = DeleteDC(hdc);
                return Err("CreateDIBSection returned null".into());
            }
            let old = SelectObject(hdc, HGDIOBJ(hbmp.0));
            Ok(DibSurface {
                hdc,
                hbmp,
                old,
                bits: bits.cast::<u8>(),
                width,
                height,
            })
        }
    }

    fn clear_transparent(&mut self) {
        let len = (self.width as usize) * (self.height as usize) * 4;
        // SAFETY: `bits` points to `width * height * 4` bytes owned by `hbmp`.
        unsafe {
            std::ptr::write_bytes(self.bits, 0, len);
        }
    }
}

impl Drop for DibSurface {
    fn drop(&mut self) {
        // SAFETY: restores original GDI object and frees DIB + memory DC.
        unsafe {
            if !self.old.is_invalid() {
                let _ = SelectObject(self.hdc, self.old);
            }
            let _ = DeleteObject(HGDIOBJ(self.hbmp.0));
            let _ = DeleteDC(self.hdc);
        }
    }
}

#[derive(Default)]
struct HoverUi {
    /// Drawing currently hovered by the user's cursor.
    item_id: Option<u64>,
    over_close: bool,
    over_copy: bool,
    over_approve: bool,
    over_cancel: bool,
    over_hud_mute: bool,
    over_hud_stop: bool,
    /// Drawing ID whose `Copy` button was recently clicked (`(internal_id, until)`).
    copied_flash: Option<(u64, Instant)>,
}

struct Renderer {
    d2d: ID2D1Factory,
    rt: ID2D1DCRenderTarget,
    stroke_round: ID2D1StrokeStyle,
    fmt_label: IDWriteTextFormat,
    fmt_badge: IDWriteTextFormat,
    fmt_card: IDWriteTextFormat,
    fmt_btn: IDWriteTextFormat,
    surface: DibSurface,
    origin_x: i32,
    origin_y: i32,
}

impl Renderer {
    fn new(origin_x: i32, origin_y: i32, width: i32, height: i32) -> Result<Self, String> {
        // SAFETY: single-threaded Direct2D & DirectWrite factory creation on the GUI thread.
        unsafe {
            let d2d: ID2D1Factory =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).map_err(|e| format!("D2D1Factory: {e}"))?;
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                ..Default::default()
            };
            let rt = d2d
                .CreateDCRenderTarget(&props)
                .map_err(|e| format!("CreateDCRenderTarget: {e}"))?;
            let stroke_props = D2D1_STROKE_STYLE_PROPERTIES {
                startCap: D2D1_CAP_STYLE_ROUND,
                endCap: D2D1_CAP_STYLE_ROUND,
                dashCap: D2D1_CAP_STYLE_ROUND,
                lineJoin: D2D1_LINE_JOIN_ROUND,
                miterLimit: 10.0,
                ..Default::default()
            };
            let stroke_round = d2d
                .CreateStrokeStyle(&stroke_props, None)
                .map_err(|e| format!("CreateStrokeStyle: {e}"))?;

            let dw: IDWriteFactory =
                DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).map_err(|e| format!("DWriteFactory: {e}"))?;

            let fmt_label = dw
                .CreateTextFormat(
                    w!("Segoe UI"),
                    None,
                    DWRITE_FONT_WEIGHT_SEMI_BOLD,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    13.0,
                    w!("en-US"),
                )
                .map_err(|e| format!("TextFormat label: {e}"))?;
            let _ = fmt_label.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
            let _ = fmt_label.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);

            let fmt_badge = dw
                .CreateTextFormat(
                    w!("Segoe UI"),
                    None,
                    DWRITE_FONT_WEIGHT_BOLD,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    14.0,
                    w!("en-US"),
                )
                .map_err(|e| format!("TextFormat badge: {e}"))?;
            let _ = fmt_badge.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
            let _ = fmt_badge.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);

            let fmt_card = dw
                .CreateTextFormat(
                    w!("Segoe UI"),
                    None,
                    DWRITE_FONT_WEIGHT_REGULAR,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    13.5,
                    w!("en-US"),
                )
                .map_err(|e| format!("TextFormat card: {e}"))?;
            let _ = fmt_card.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
            let _ = fmt_card.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR);
            let _ = fmt_card.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP);

            let fmt_btn = dw
                .CreateTextFormat(
                    w!("Segoe UI"),
                    None,
                    DWRITE_FONT_WEIGHT_SEMI_BOLD,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    11.5,
                    w!("en-US"),
                )
                .map_err(|e| format!("TextFormat btn: {e}"))?;
            let _ = fmt_btn.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
            let _ = fmt_btn.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);

            let surface = DibSurface::new(width, height)?;
            Ok(Renderer {
                d2d,
                rt,
                stroke_round,
                fmt_label,
                fmt_badge,
                fmt_card,
                fmt_btn,
                surface,
                origin_x,
                origin_y,
            })
        }
    }

    fn viewport(&self) -> [f64; 4] {
        [
            self.origin_x as f64,
            self.origin_y as f64,
            self.surface.width as f64,
            self.surface.height as f64,
        ]
    }

    fn resize_if_needed(&mut self, hwnd: HWND) {
        let (x, y, w, h) = virtual_screen_rect();
        if (x, y, w, h) != (self.origin_x, self.origin_y, self.surface.width, self.surface.height)
            && let Ok(new_surface) = DibSurface::new(w, h)
        {
            self.origin_x = x;
            self.origin_y = y;
            self.surface = new_surface;
            unsafe {
                let _ = SetWindowPos(hwnd, None, x, y, w, h, Default::default());
            }
        }
    }

    fn brush(&self, r: f32, g: f32, b: f32, a: f32) -> Option<ID2D1SolidColorBrush> {
        let color = D2D1_COLOR_F { r, g, b, a };
        unsafe { self.rt.CreateSolidColorBrush(&color, None).ok() }
    }

    fn rgba_brush(&self, c: Rgba, alpha_scale: f32) -> Option<ID2D1SolidColorBrush> {
        self.brush(
            c.r as f32 / 255.0,
            c.g as f32 / 255.0,
            c.b as f32 / 255.0,
            (c.a as f32 / 255.0) * alpha_scale,
        )
    }

    fn lx(&self, sx: f64) -> f32 {
        (sx - self.origin_x as f64) as f32
    }

    fn ly(&self, sy: f64) -> f32 {
        (sy - self.origin_y as f64) as f32
    }

    fn local_rect(&self, r: [f64; 4]) -> D2D_RECT_F {
        let left = self.lx(r[0]);
        let top = self.ly(r[1]);
        D2D_RECT_F {
            left,
            top,
            right: left + r[2] as f32,
            bottom: top + r[3] as f32,
        }
    }

    fn draw_text(&self, text: &str, fmt: &IDWriteTextFormat, rect: D2D_RECT_F, brush: &ID2D1SolidColorBrush) {
        let wide: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            self.rt
                .DrawText(&wide, fmt, &rect, brush, Default::default(), Default::default());
        }
    }

    fn draw_pill(&self, x: f32, y: f32, text: &str, accent: Rgba, opacity: f32) {
        let approx_w = (text.chars().count() as f32 * 7.6 + 28.0).clamp(64.0, 320.0);
        let h = 26.0_f32;
        let clamped_x = x.clamp(8.0, (self.surface.width as f32 - approx_w - 8.0).max(8.0));
        let clamped_y = y.clamp(8.0, (self.surface.height as f32 - h - 8.0).max(8.0));
        let rect = D2D_RECT_F {
            left: clamped_x,
            top: clamped_y,
            right: clamped_x + approx_w,
            bottom: clamped_y + h,
        };
        let rr = D2D1_ROUNDED_RECT {
            rect,
            radiusX: 13.0,
            radiusY: 13.0,
        };
        unsafe {
            if let Some(bg) = self.brush(0.06, 0.08, 0.12, 0.90 * opacity) {
                self.rt.FillRoundedRectangle(&rr, &bg);
            }
            if let Some(border) = self.rgba_brush(accent, 0.85 * opacity) {
                self.rt.DrawRoundedRectangle(&rr, &border, 1.5, None);
            }
            if let Some(dot) = self.rgba_brush(accent, opacity) {
                let ell = D2D1_ELLIPSE {
                    point: pt!(clamped_x + 12.0, clamped_y + h * 0.5),
                    radiusX: 4.0,
                    radiusY: 4.0,
                };
                self.rt.FillEllipse(&ell, &dot);
            }
            if let Some(fg) = self.brush(0.97, 0.98, 1.0, opacity) {
                let tr = D2D_RECT_F {
                    left: clamped_x + 22.0,
                    top: clamped_y,
                    right: clamped_x + approx_w - 8.0,
                    bottom: clamped_y + h,
                };
                self.draw_text(text, &self.fmt_label, tr, &fg);
            }
        }
    }

    fn draw_card(&self, item: &DrawItem, opacity: f32) {
        let Some(card) = draw::card_layout_rect(item, self.viewport()) else {
            return;
        };
        let Some(ref text) = item.text else {
            return;
        };
        let rect = self.local_rect(card);
        let rr = D2D1_ROUNDED_RECT {
            rect,
            radiusX: 12.0,
            radiusY: 12.0,
        };
        unsafe {
            if let Some(bg) = self.brush(0.06, 0.08, 0.12, 0.94 * opacity) {
                self.rt.FillRoundedRectangle(&rr, &bg);
            }
            if let Some(border) = self.rgba_brush(item.color, 0.60 * opacity) {
                self.rt.DrawRoundedRectangle(&rr, &border, 1.5, None);
            }
            let stripe = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: rect.left + 6.0,
                    top: rect.top + 10.0,
                    right: rect.left + 10.0,
                    bottom: rect.bottom - 10.0,
                },
                radiusX: 2.0,
                radiusY: 2.0,
            };
            if let Some(bar) = self.rgba_brush(item.color, opacity) {
                self.rt.FillRoundedRectangle(&stripe, &bar);
            }
            if let Some(fg) = self.brush(0.95, 0.96, 0.99, opacity) {
                let tr = D2D_RECT_F {
                    left: rect.left + 20.0,
                    top: rect.top + 14.0,
                    right: rect.right - 16.0,
                    bottom: rect.bottom - 12.0,
                };
                self.draw_text(text, &self.fmt_card, tr, &fg);
            }
        }
    }

    fn draw_hover_controls(&self, item: &DrawItem, hover: &HoverUi, opacity: f32) {
        let vp = self.viewport();
        // Close `×` button.
        let close_r = draw::close_button_rect(item, vp);
        let cr = self.local_rect(close_r);
        let cx = (cr.left + cr.right) * 0.5;
        let cy = (cr.top + cr.bottom) * 0.5;
        let ell = D2D1_ELLIPSE {
            point: pt!(cx, cy),
            radiusX: 11.0,
            radiusY: 11.0,
        };
        unsafe {
            let bg = if hover.over_close {
                self.brush(0.92, 0.28, 0.25, 0.96 * opacity)
            } else {
                self.brush(0.08, 0.10, 0.15, 0.94 * opacity)
            };
            if let Some(b) = bg {
                self.rt.FillEllipse(&ell, &b);
            }
            if let Some(border) = self.brush(1.0, 1.0, 1.0, 0.35 * opacity) {
                self.rt.DrawEllipse(&ell, &border, 1.2, None);
            }
            if let Some(fg) = self.brush(1.0, 1.0, 1.0, opacity) {
                self.draw_text("×", &self.fmt_badge, cr, &fg);
            }
        }

        // `Copy` button on glass cards & answer cards.
        if let Some(copy_r) = draw::copy_button_rect(item, vp) {
            let rr = D2D1_ROUNDED_RECT {
                rect: self.local_rect(copy_r),
                radiusX: 6.0,
                radiusY: 6.0,
            };
            let copied = hover
                .copied_flash
                .is_some_and(|(id, until)| id == item.internal_id && Instant::now() < until);
            unsafe {
                let bg = if copied {
                    self.brush(0.20, 0.78, 0.35, 0.95 * opacity)
                } else if hover.over_copy {
                    self.brush(0.22, 0.28, 0.40, 0.96 * opacity)
                } else {
                    self.brush(0.10, 0.13, 0.20, 0.92 * opacity)
                };
                if let Some(b) = bg {
                    self.rt.FillRoundedRectangle(&rr, &b);
                }
                if let Some(border) = self.brush(1.0, 1.0, 1.0, 0.28 * opacity) {
                    self.rt.DrawRoundedRectangle(&rr, &border, 1.0, None);
                }
                if let Some(fg) = self.brush(1.0, 1.0, 1.0, opacity) {
                    self.draw_text(if copied { "Copied" } else { "Copy" }, &self.fmt_btn, rr.rect, &fg);
                }
            }
        }
    }

    fn draw_hud_pill(&self, hud: &HudPill, hover: &HoverUi) {
        let primary_vp = primary_monitor_rect();
        let layout = draw::hud_pill_layout(primary_vp, hud.live);
        let pill = D2D1_ROUNDED_RECT {
            rect: self.local_rect(layout.pill_rect),
            radiusX: 20.0,
            radiusY: 20.0,
        };
        let accent = if hud.paused {
            Rgba::from_name("yellow").unwrap_or(Rgba::CORAL)
        } else if hud.live {
            Rgba::from_name("green").unwrap_or(Rgba::CORAL)
        } else {
            Rgba::CORAL
        };
        unsafe {
            if let Some(bg) = self.brush(0.06, 0.08, 0.13, 0.94) {
                self.rt.FillRoundedRectangle(&pill, &bg);
            }
            if let Some(border) = self.rgba_brush(accent, 0.72) {
                self.rt.DrawRoundedRectangle(&pill, &border, 1.5, None);
            }
            // Status dot + live mic halo on left.
            let dot_x = pill.rect.left + 20.0;
            let dot_y = (pill.rect.top + pill.rect.bottom) * 0.5;
            if hud.mic_level > 0.02
                && !hud.paused
                && let Some(halo) = self.rgba_brush(accent, 0.28)
            {
                let r = 6.0 + hud.mic_level.clamp(0.0, 1.0) * 8.0;
                self.rt.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: pt!(dot_x, dot_y),
                        radiusX: r,
                        radiusY: r,
                    },
                    &halo,
                );
            }
            if let Some(dot) = self.rgba_brush(accent, 0.98) {
                self.rt.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: pt!(dot_x, dot_y),
                        radiusX: 5.0,
                        radiusY: 5.0,
                    },
                    &dot,
                );
            }
            let right_edge = layout.mute_rect.map_or(layout.stop_rect[0], |m| m[0]) - 8.0;
            let text_left = dot_x + 12.0;
            let text_right = self.lx(right_edge).max(text_left + 40.0);
            let title_r = D2D_RECT_F {
                left: text_left,
                top: pill.rect.top + 4.0,
                right: text_right,
                bottom: pill.rect.top + 21.0,
            };
            let sub_r = D2D_RECT_F {
                left: text_left,
                top: pill.rect.top + 20.0,
                right: text_right,
                bottom: pill.rect.bottom - 3.0,
            };
            if let Some(fg) = self.brush(0.96, 0.97, 0.99, 0.98) {
                self.draw_text(&hud.title, &self.fmt_label, title_r, &fg);
            }
            if !hud.subtitle.is_empty()
                && let Some(muted) = self.brush(0.72, 0.77, 0.86, 0.88)
            {
                self.draw_text(&hud.subtitle, &self.fmt_card, sub_r, &muted);
            }
            // Pause / Resume button (Live mode).
            if let Some(mr) = layout.mute_rect {
                let mrr = D2D1_ROUNDED_RECT {
                    rect: self.local_rect(mr),
                    radiusX: 13.0,
                    radiusY: 13.0,
                };
                let bg = if hud.paused {
                    if hover.over_hud_mute {
                        self.brush(0.24, 0.84, 0.44, 0.98)
                    } else {
                        self.brush(0.18, 0.72, 0.36, 0.92)
                    }
                } else if hover.over_hud_mute {
                    self.brush(0.95, 0.72, 0.16, 0.96)
                } else {
                    self.brush(0.22, 0.27, 0.36, 0.92)
                };
                if let Some(b) = bg {
                    self.rt.FillRoundedRectangle(&mrr, &b);
                }
                if let Some(fg) = self.brush(1.0, 1.0, 1.0, 0.98) {
                    self.draw_text(
                        if hud.paused { "Resume" } else { "Pause" },
                        &self.fmt_btn,
                        mrr.rect,
                        &fg,
                    );
                }
            }
            // Stop button.
            let srr = D2D1_ROUNDED_RECT {
                rect: self.local_rect(layout.stop_rect),
                radiusX: 13.0,
                radiusY: 13.0,
            };
            let sbg = if hover.over_hud_stop {
                self.brush(0.94, 0.28, 0.24, 0.98)
            } else {
                self.brush(0.72, 0.20, 0.18, 0.90)
            };
            if let Some(b) = sbg {
                self.rt.FillRoundedRectangle(&srr, &b);
            }
            if let Some(fg) = self.brush(1.0, 1.0, 1.0, 0.98) {
                self.draw_text("Stop", &self.fmt_btn, srr.rect, &fg);
            }
        }
    }

    fn draw_confirm_pill(&self, cf: &ConfirmPill, smooth_pos: [f64; 2], hover: &HoverUi, now_s: f64) {
        let layout = draw::confirm_pill_layout(smooth_pos, self.viewport());
        let pill = D2D1_ROUNDED_RECT {
            rect: self.local_rect(layout.pill_rect),
            radiusX: 12.0,
            radiusY: 12.0,
        };
        let remaining = (cf.countdown_s - (now_s - cf.started_at)).clamp(0.0, cf.countdown_s);
        let summary = if cf.summary.chars().count() > 42 {
            format!("{}…", cf.summary.chars().take(41).collect::<String>())
        } else {
            cf.summary.clone()
        };
        let header = format!("Confirm ({}s): {summary}", remaining.ceil() as i32);

        unsafe {
            if let Some(bg) = self.brush(0.06, 0.08, 0.13, 0.96) {
                self.rt.FillRoundedRectangle(&pill, &bg);
            }
            if let Some(border) = self.brush(1.0, 0.78, 0.18, 0.90) {
                self.rt.DrawRoundedRectangle(&pill, &border, 1.6, None);
            }
            if let Some(fg) = self.brush(0.97, 0.98, 1.0, 1.0) {
                let tr = D2D_RECT_F {
                    left: pill.rect.left + 14.0,
                    top: pill.rect.top + 8.0,
                    right: pill.rect.right - 14.0,
                    bottom: pill.rect.top + 38.0,
                };
                self.draw_text(&header, &self.fmt_label, tr, &fg);
            }

            // Cancel button.
            let cancel_rr = D2D1_ROUNDED_RECT {
                rect: self.local_rect(layout.cancel_rect),
                radiusX: 7.0,
                radiusY: 7.0,
            };
            let cancel_bg = if hover.over_cancel {
                self.brush(0.86, 0.25, 0.25, 0.95)
            } else {
                self.brush(0.18, 0.20, 0.26, 0.95)
            };
            if let Some(b) = cancel_bg {
                self.rt.FillRoundedRectangle(&cancel_rr, &b);
            }
            if let Some(fg) = self.brush(1.0, 1.0, 1.0, 1.0) {
                self.draw_text("Cancel", &self.fmt_btn, cancel_rr.rect, &fg);
            }

            // Approve button.
            let approve_rr = D2D1_ROUNDED_RECT {
                rect: self.local_rect(layout.approve_rect),
                radiusX: 7.0,
                radiusY: 7.0,
            };
            let approve_bg = if hover.over_approve {
                self.brush(1.0, 0.44, 0.28, 1.0)
            } else {
                self.rgba_brush(Rgba::CORAL, 0.96)
            };
            if let Some(b) = approve_bg {
                self.rt.FillRoundedRectangle(&approve_rr, &b);
            }
            if let Some(fg) = self.brush(1.0, 1.0, 1.0, 1.0) {
                self.draw_text("Approve", &self.fmt_btn, approve_rr.rect, &fg);
            }
        }
    }

    fn draw_item(&self, item: &DrawItem, now_s: f64, hover: &HoverUi) {
        let opacity = item.opacity(now_s) as f32;
        if opacity <= 0.01 {
            return;
        }
        let stroke_w = item.width as f32;

        match (&item.shape, &item.geometry) {
            (DrawShape::Box | DrawShape::Highlight, ScreenGeometry::Rect(r)) => {
                let left = self.lx(r[0]);
                let top = self.ly(r[1]);
                let rect = D2D_RECT_F {
                    left,
                    top,
                    right: left + r[2] as f32,
                    bottom: top + r[3] as f32,
                };
                let rr = D2D1_ROUNDED_RECT {
                    rect,
                    radiusX: 8.0,
                    radiusY: 8.0,
                };
                unsafe {
                    if let Some(fill) = self.rgba_brush(item.color, 0.14 * opacity) {
                        self.rt.FillRoundedRectangle(&rr, &fill);
                    }
                    if let Some(glow) = self.rgba_brush(item.color, 0.28 * opacity) {
                        self.rt.DrawRoundedRectangle(&rr, &glow, stroke_w + 4.0, None);
                    }
                    if let Some(stroke) = self.rgba_brush(item.color, opacity) {
                        self.rt.DrawRoundedRectangle(&rr, &stroke, stroke_w, None);
                    }
                }
                if let Some(ref label) = item.text {
                    self.draw_pill(left, top - 32.0, label, item.color, opacity);
                }
            }
            (DrawShape::Ellipse, ScreenGeometry::Rect(r)) => {
                let ell = D2D1_ELLIPSE {
                    point: pt!(self.lx(r[0] + r[2] * 0.5), self.ly(r[1] + r[3] * 0.5)),
                    radiusX: (r[2] * 0.5) as f32,
                    radiusY: (r[3] * 0.5) as f32,
                };
                unsafe {
                    if let Some(fill) = self.rgba_brush(item.color, 0.12 * opacity) {
                        self.rt.FillEllipse(&ell, &fill);
                    }
                    if let Some(stroke) = self.rgba_brush(item.color, opacity) {
                        self.rt.DrawEllipse(&ell, &stroke, stroke_w, None);
                    }
                }
                if let Some(ref label) = item.text {
                    self.draw_pill(self.lx(r[0]), self.ly(r[1]) - 32.0, label, item.color, opacity);
                }
            }
            (DrawShape::Circle, ScreenGeometry::Circle { cx, cy, r }) => {
                let ell = D2D1_ELLIPSE {
                    point: pt!(self.lx(*cx), self.ly(*cy)),
                    radiusX: *r as f32,
                    radiusY: *r as f32,
                };
                unsafe {
                    if let Some(fill) = self.rgba_brush(item.color, 0.12 * opacity) {
                        self.rt.FillEllipse(&ell, &fill);
                    }
                    if let Some(stroke) = self.rgba_brush(item.color, opacity) {
                        self.rt.DrawEllipse(&ell, &stroke, stroke_w, None);
                    }
                }
                if let Some(ref label) = item.text {
                    self.draw_pill(self.lx(*cx - *r), self.ly(*cy - *r) - 32.0, label, item.color, opacity);
                }
            }
            (DrawShape::Line, ScreenGeometry::Line { x1, y1, x2, y2 }) => {
                let p1 = pt!(self.lx(*x1), self.ly(*y1));
                let p2 = pt!(self.lx(*x2), self.ly(*y2));
                unsafe {
                    if let Some(stroke) = self.rgba_brush(item.color, opacity) {
                        self.rt.DrawLine(p1, p2, &stroke, stroke_w, Some(&self.stroke_round));
                    }
                }
            }
            (DrawShape::Arrow, ScreenGeometry::Line { x1, y1, x2, y2 }) => {
                let p1 = pt!(self.lx(*x1), self.ly(*y1));
                let p2 = pt!(self.lx(*x2), self.ly(*y2));
                let dx = p2.X - p1.X;
                let dy = p2.Y - p1.Y;
                let dist = dx.hypot(dy).max(1.0);
                let ctrl = if item.straight {
                    pt!((p1.X + p2.X) * 0.5, (p1.Y + p2.Y) * 0.5)
                } else {
                    let bend = (dist * 0.16).min(48.0);
                    pt!(
                        (p1.X + p2.X) * 0.5 - (dy / dist) * bend,
                        (p1.Y + p2.Y) * 0.5 + (dx / dist) * bend
                    )
                };

                unsafe {
                    if let (Some(stroke), Ok(geom)) =
                        (self.rgba_brush(item.color, opacity), self.d2d.CreatePathGeometry())
                        && let Ok(sink) = geom.Open()
                    {
                        sink.BeginFigure(p1, D2D1_FIGURE_BEGIN_HOLLOW);
                        sink.AddQuadraticBezier(&D2D1_QUADRATIC_BEZIER_SEGMENT {
                            point1: ctrl,
                            point2: p2,
                        });
                        sink.EndFigure(D2D1_FIGURE_END_OPEN);
                        let _ = sink.Close();
                        self.rt.DrawGeometry(&geom, &stroke, stroke_w, Some(&self.stroke_round));

                        let angle = (p2.Y - ctrl.Y).atan2(p2.X - ctrl.X);
                        let head = (12.0 + stroke_w * 1.4).min(24.0);
                        let left_pt = pt!(p2.X - head * (angle - 0.45).cos(), p2.Y - head * (angle - 0.45).sin());
                        let right_pt = pt!(p2.X - head * (angle + 0.45).cos(), p2.Y - head * (angle + 0.45).sin());
                        if let Ok(head_geom) = self.d2d.CreatePathGeometry()
                            && let Ok(hs) = head_geom.Open()
                        {
                            hs.BeginFigure(p2, D2D1_FIGURE_BEGIN_FILLED);
                            hs.AddLine(left_pt);
                            hs.AddLine(right_pt);
                            hs.EndFigure(D2D1_FIGURE_END_CLOSED);
                            let _ = hs.Close();
                            self.rt.FillGeometry(&head_geom, &stroke, None);
                        }
                    }
                }
                if let Some(ref label) = item.text {
                    self.draw_pill(ctrl.X - 20.0, ctrl.Y - 30.0, label, item.color, opacity);
                }
            }
            (DrawShape::Stroke | DrawShape::Pen | DrawShape::Marker, ScreenGeometry::Polyline(pts))
                if pts.len() >= 2 =>
            {
                let alpha_scale = if item.shape == DrawShape::Marker {
                    0.42 * opacity
                } else {
                    opacity
                };
                let age = (now_s - item.created_at).max(0.0);
                let budget = (age * item.speed).max(24.0);
                let mut drawn = 0.0_f64;

                unsafe {
                    if let (Some(stroke), Ok(geom)) =
                        (self.rgba_brush(item.color, alpha_scale), self.d2d.CreatePathGeometry())
                        && let Ok(sink) = geom.Open()
                    {
                        let start = pt!(self.lx(pts[0][0]), self.ly(pts[0][1]));
                        sink.BeginFigure(start, D2D1_FIGURE_BEGIN_HOLLOW);
                        for seg in pts.windows(2) {
                            let dx = seg[1][0] - seg[0][0];
                            let dy = seg[1][1] - seg[0][1];
                            let seg_len = dx.hypot(dy).max(0.001);
                            if drawn + seg_len <= budget {
                                sink.AddLine(pt!(self.lx(seg[1][0]), self.ly(seg[1][1])));
                                drawn += seg_len;
                            } else {
                                let t = ((budget - drawn) / seg_len).clamp(0.0, 1.0);
                                sink.AddLine(pt!(self.lx(seg[0][0] + dx * t), self.ly(seg[0][1] + dy * t)));
                                break;
                            }
                        }
                        sink.EndFigure(D2D1_FIGURE_END_OPEN);
                        let _ = sink.Close();
                        self.rt.DrawGeometry(&geom, &stroke, stroke_w, Some(&self.stroke_round));
                    }
                }
            }
            (DrawShape::Step, ScreenGeometry::Point([px, py])) => {
                let x = self.lx(*px);
                let y = self.ly(*py);
                let ell = D2D1_ELLIPSE {
                    point: pt!(x, y),
                    radiusX: 15.0,
                    radiusY: 15.0,
                };
                unsafe {
                    if let Some(ring) = self.brush(0.05, 0.06, 0.09, 0.85 * opacity) {
                        let outer = D2D1_ELLIPSE {
                            point: pt!(x, y),
                            radiusX: 17.5,
                            radiusY: 17.5,
                        };
                        self.rt.FillEllipse(&outer, &ring);
                    }
                    if let Some(fill) = self.rgba_brush(item.color, opacity) {
                        self.rt.FillEllipse(&ell, &fill);
                    }
                    if let Some(fg) = self.brush(1.0, 1.0, 1.0, opacity) {
                        let k = item.step.unwrap_or(1).to_string();
                        let tr = D2D_RECT_F {
                            left: x - 15.0,
                            top: y - 15.0,
                            right: x + 15.0,
                            bottom: y + 15.0,
                        };
                        self.draw_text(&k, &self.fmt_badge, tr, &fg);
                    }
                }
                if let Some(ref label) = item.text {
                    self.draw_pill(x + 22.0, y - 13.0, label, item.color, opacity);
                }
            }
            (DrawShape::Label, ScreenGeometry::Point([px, py])) => {
                if let Some(ref text) = item.text {
                    self.draw_pill(self.lx(*px), self.ly(*py) - 13.0, text, item.color, opacity);
                }
            }
            (DrawShape::Text, ScreenGeometry::Point([px, py])) => {
                if let Some(ref text) = item.text {
                    let x = self.lx(*px);
                    let y = self.ly(*py);
                    let w = (text.chars().count() as f32 * 8.5 + 16.0).clamp(80.0, 500.0);
                    if let Some(shadow) = self.brush(0.0, 0.0, 0.0, 0.85 * opacity) {
                        for (dx, dy) in [(-1.5, 0.0), (1.5, 0.0), (0.0, -1.5), (0.0, 1.5)] {
                            let sr = D2D_RECT_F {
                                left: x + dx,
                                top: y + dy,
                                right: x + w + dx,
                                bottom: y + 28.0 + dy,
                            };
                            self.draw_text(text, &self.fmt_label, sr, &shadow);
                        }
                    }
                    if let Some(fg) = self.rgba_brush(item.color, opacity) {
                        let tr = D2D_RECT_F {
                            left: x,
                            top: y,
                            right: x + w,
                            bottom: y + 28.0,
                        };
                        self.draw_text(text, &self.fmt_label, tr, &fg);
                    }
                }
            }
            (DrawShape::Card | DrawShape::Answer, _) => {
                self.draw_card(item, opacity);
            }
            _ => {}
        }

        if hover.item_id == Some(item.internal_id) {
            self.draw_hover_controls(item, hover, opacity);
        }
    }

    fn draw_companion(&self, pose: &CompanionPose, smooth_pos: [f64; 2], hover: &HoverUi, anim_t: f64, now_s: f64) {
        if let Some((rp, start_s)) = pose.ripple_at {
            let k = ((now_s - start_s) / 0.65) as f32;
            if (0.0..1.0).contains(&k) {
                let ell = D2D1_ELLIPSE {
                    point: pt!(self.lx(rp[0]), self.ly(rp[1])),
                    radiusX: 10.0 + 26.0 * k,
                    radiusY: 10.0 + 26.0 * k,
                };
                unsafe {
                    if let Some(ring) = self.rgba_brush(Rgba::CORAL, (1.0 - k) * 0.75) {
                        self.rt.DrawEllipse(&ell, &ring, 2.5, None);
                    }
                }
            }
        }

        if !pose.visible {
            return;
        }

        let shake = if pose.state == CompanionState::Error {
            (anim_t * 28.0).sin() as f32 * 3.0
        } else {
            0.0
        };
        let x = self.lx(smooth_pos[0]) + shake;
        let y = self.ly(smooth_pos[1]);
        let breath = 1.0 + 0.06 * (anim_t * 3.2).sin() as f32;

        let core_color = match pose.state {
            CompanionState::Idle | CompanionState::Working => Rgba::CORAL,
            CompanionState::Listening => Rgba::from_name("cyan").unwrap_or(Rgba::CORAL),
            CompanionState::Thinking => Rgba::from_name("purple").unwrap_or(Rgba::CORAL),
            CompanionState::Paused => Rgba::from_name("yellow").unwrap_or(Rgba::CORAL),
            CompanionState::Error => Rgba::from_name("red").unwrap_or(Rgba::CORAL),
            CompanionState::Done => Rgba::from_name("green").unwrap_or(Rgba::CORAL),
        };

        unsafe {
            let halo_r = 16.0 * breath + pose.mic_level * 14.0;
            if let Some(halo) = self.rgba_brush(core_color, 0.24) {
                let ell = D2D1_ELLIPSE {
                    point: pt!(x, y),
                    radiusX: halo_r,
                    radiusY: halo_r,
                };
                self.rt.FillEllipse(&ell, &halo);
            }

            if matches!(pose.state, CompanionState::Thinking | CompanionState::Working) {
                let ang = anim_t * 4.5;
                let ox = x + (ang.cos() as f32) * 18.0;
                let oy = y + (ang.sin() as f32) * 18.0;
                if let Some(dot) = self.rgba_brush(core_color, 0.95) {
                    self.rt.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: pt!(ox, oy),
                            radiusX: 3.5,
                            radiusY: 3.5,
                        },
                        &dot,
                    );
                }
            }

            if let Some(rim) = self.brush(0.05, 0.07, 0.11, 0.92) {
                self.rt.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: pt!(x, y),
                        radiusX: 12.5 * breath,
                        radiusY: 12.5 * breath,
                    },
                    &rim,
                );
            }
            if let Some(orb) = self.rgba_brush(core_color, 0.98) {
                self.rt.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: pt!(x, y),
                        radiusX: 10.0 * breath,
                        radiusY: 10.0 * breath,
                    },
                    &orb,
                );
            }
            if let Some(glint) = self.brush(1.0, 1.0, 1.0, 0.78) {
                self.rt.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: pt!(x - 3.0, y - 3.0),
                        radiusX: 2.6,
                        radiusY: 2.6,
                    },
                    &glint,
                );
            }
        }

        if let Some(ref confirm) = pose.confirm {
            self.draw_confirm_pill(confirm, smooth_pos, hover, now_s);
        } else if let Some(ref bubble) = pose.bubble {
            let short = if bubble.chars().count() > 80 {
                format!("{}…", bubble.chars().take(79).collect::<String>())
            } else {
                bubble.clone()
            };
            self.draw_pill(x + 20.0, y - 13.0, &short, core_color, 1.0);
        } else if let Some(ref label) = pose.label {
            self.draw_pill(x + 20.0, y - 13.0, label, core_color, 0.95);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_frame(
        &mut self,
        hwnd: HWND,
        items: &[DrawItem],
        pose: &CompanionPose,
        smooth_pos: [f64; 2],
        hover: &HoverUi,
        anim_t: f64,
        now_s: f64,
    ) {
        self.surface.clear_transparent();
        let sub_rect = RECT {
            left: 0,
            top: 0,
            right: self.surface.width,
            bottom: self.surface.height,
        };
        // SAFETY: `surface.hdc` is a valid 32-bit BGRA memory DC matching `sub_rect`.
        unsafe {
            if self.rt.BindDC(self.surface.hdc, &sub_rect).is_err() {
                return;
            }
            self.rt.BeginDraw();
            self.rt.Clear(Some(&D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            }));
            for item in items {
                self.draw_item(item, now_s, hover);
            }
            self.draw_companion(pose, smooth_pos, hover, anim_t, now_s);
            if let Some(ref hud) = pose.hud {
                self.draw_hud_pill(hud, hover);
            }
            let _ = self.rt.EndDraw(None, None);

            let dst_pt = POINT {
                x: self.origin_x,
                y: self.origin_y,
            };
            let size = SIZE {
                cx: self.surface.width,
                cy: self.surface.height,
            };
            let src_pt = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let _ = UpdateLayeredWindow(
                hwnd,
                None,
                Some(&dst_pt),
                Some(&size),
                Some(self.surface.hdc),
                Some(&src_pt),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
        }
    }
}

fn overlay_thread(
    rx: Receiver<OverlayMsg>,
    action_tx: Sender<OverlayAction>,
    ready_tx: Sender<Result<(), String>>,
    initial_visible_in_capture: bool,
) {
    // SAFETY: STA COM + layered topmost transparent Win32 window created & destroyed on this thread.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }

    let (vx, vy, vw, vh) = virtual_screen_rect();
    let class_name = w!("FreefallOverlayWindowClass");
    let hwnd = unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinst.into(),
            lpszClassName: class_name,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);
        let ex_style = WS_EX_TOPMOST | WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
        match CreateWindowExW(
            ex_style,
            class_name,
            PCWSTR(w!("Freefall Overlay").as_ptr()),
            WS_POPUP,
            vx,
            vy,
            vw,
            vh,
            None,
            Some(HMENU::default()),
            Some(hinst.into()),
            None,
        ) {
            Ok(h) if !h.0.is_null() => h,
            Ok(_) => {
                let _ = ready_tx.send(Err("CreateWindowExW returned null".into()));
                CoUninitialize();
                return;
            }
            Err(e) => {
                let _ = ready_tx.send(Err(format!("CreateWindowExW: {e}")));
                CoUninitialize();
                return;
            }
        }
    };

    unsafe {
        let affinity = if initial_visible_in_capture {
            WDA_NONE
        } else {
            WDA_EXCLUDEFROMCAPTURE
        };
        let _ = SetWindowDisplayAffinity(hwnd, affinity);
    }

    let mut renderer = match Renderer::new(vx, vy, vw, vh) {
        Ok(r) => r,
        Err(e) => {
            unsafe {
                let _ = DestroyWindow(hwnd);
                CoUninitialize();
            }
            let _ = ready_tx.send(Err(e));
            return;
        }
    };

    let _ = ready_tx.send(Ok(()));

    let started = Instant::now();
    let mut items: Vec<DrawItem> = Vec::new();
    let mut anchors: HashMap<u64, WindowAnchor> = HashMap::new();
    let mut board_sync_time = Instant::now();
    let mut board_base_s = 0.0_f64;
    let mut pose = CompanionPose::default();
    let mut smooth_pos = [vx as f64 + (vw as f64) * 0.82, vy as f64 + 90.0];
    let mut hover = HoverUi::default();
    let mut shown = false;
    let mut dirty = false;

    loop {
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        let mut shutdown = false;
        loop {
            match rx.try_recv() {
                Ok(OverlayMsg::SyncBoard {
                    items: new_items,
                    now_s,
                }) => {
                    // Attach window anchors to newly added drawings (skip unanchored FloatingCards).
                    for it in &new_items {
                        if !anchors.contains_key(&it.internal_id)
                            && !matches!(it.geometry, ScreenGeometry::FloatingCard(_))
                            && let Some(anchor) = find_anchor_window(hwnd, it.geometry.anchor_point())
                        {
                            anchors.insert(it.internal_id, anchor);
                        }
                    }
                    anchors.retain(|id, _| new_items.iter().any(|it| it.internal_id == *id));
                    items = new_items;
                    board_base_s = now_s;
                    board_sync_time = Instant::now();
                    dirty = true;
                }
                Ok(OverlayMsg::SetCompanion(new_pose)) => {
                    pose = new_pose;
                    dirty = true;
                }
                Ok(OverlayMsg::SetVisibleInCapture(visible)) => unsafe {
                    let _ = SetWindowDisplayAffinity(hwnd, if visible { WDA_NONE } else { WDA_EXCLUDEFROMCAPTURE });
                },
                Ok(OverlayMsg::Shutdown) | Err(TryRecvError::Disconnected) => {
                    shutdown = true;
                    break;
                }
                Err(TryRecvError::Empty) => break,
            }
        }
        if shutdown {
            break;
        }

        let now_s = board_base_s + board_sync_time.elapsed().as_secs_f64();

        // 1. Track underlying windows so drawings glide with dragged windows & dismiss on close.
        let mut closed_ids = Vec::new();
        let mut settled_ids = Vec::new();
        for it in &mut items {
            let Some(anchor) = anchors.get_mut(&it.internal_id) else {
                continue;
            };
            // SAFETY: read-only Win32 window state & rect queries.
            let alive = unsafe {
                IsWindow(Some(anchor.hwnd)).as_bool()
                    && IsWindowVisible(anchor.hwnd).as_bool()
                    && !IsIconic(anchor.hwnd).as_bool()
            };
            if !alive {
                closed_ids.push(it.internal_id);
                continue;
            }
            let mut r = RECT::default();
            if unsafe { GetWindowRect(anchor.hwnd, &mut r).is_ok() } {
                let dx = (r.left - anchor.last_left) as f64;
                let dy = (r.top - anchor.last_top) as f64;
                if dx != 0.0 || dy != 0.0 {
                    anchor.last_left = r.left;
                    anchor.last_top = r.top;
                    anchor.moved_at = Some(Instant::now());
                    it.geometry.shift(dx, dy);
                    let _ = action_tx.send(OverlayAction::ShiftDrawing {
                        internal_id: it.internal_id,
                        dx,
                        dy,
                    });
                    dirty = true;
                } else if let Some(when) = anchor.moved_at
                    && when.elapsed() >= Duration::from_millis(MOVE_SETTLE_MS)
                {
                    anchor.moved_at = None;
                    settled_ids.push(it.internal_id);
                }
            }
        }
        if !closed_ids.is_empty() {
            items.retain(|it| !closed_ids.contains(&it.internal_id));
            for id in closed_ids {
                anchors.remove(&id);
                let _ = action_tx.send(OverlayAction::DismissDrawing {
                    internal_id: id,
                    by_user: false,
                });
            }
            dirty = true;
        }
        if !settled_ids.is_empty() {
            let _ = action_tx.send(OverlayAction::DrawingsMovedSettled {
                internal_ids: settled_ids,
            });
        }

        // 2. Expire non-kept drawings.
        let before_expire = items.len();
        items.retain(|it| !it.is_expired(now_s));
        if items.len() != before_expire {
            anchors.retain(|id, _| items.iter().any(|it| it.internal_id == *id));
            dirty = true;
        }

        // 3. Hover hit-testing & dynamic `WS_EX_TRANSPARENT` toggle.
        let vp = renderer.viewport();
        let primary_vp = primary_monitor_rect();
        hover.over_close = false;
        hover.over_copy = false;
        hover.over_approve = false;
        hover.over_cancel = false;
        hover.over_hud_mute = false;
        hover.over_hud_stop = false;
        let mut interactive = false;

        if let Some([mx, my]) = cursor_pos() {
            // Top-center floating HUD pill buttons.
            if let Some(ref hud) = pose.hud {
                let hlayout = draw::hud_pill_layout(primary_vp, hud.live);
                if let Some(mr) = hlayout.mute_rect
                    && draw::point_in_rect(mx, my, mr)
                {
                    hover.over_hud_mute = true;
                    interactive = true;
                } else if draw::point_in_rect(mx, my, hlayout.stop_rect) {
                    hover.over_hud_stop = true;
                    interactive = true;
                } else if draw::point_in_rect(mx, my, hlayout.pill_rect) {
                    interactive = true;
                }
            }
            // Confirm pill buttons take top priority.
            if pose.visible && pose.confirm.is_some() {
                let layout = draw::confirm_pill_layout(smooth_pos, vp);
                if draw::point_in_rect(mx, my, layout.approve_rect) {
                    hover.over_approve = true;
                    interactive = true;
                } else if draw::point_in_rect(mx, my, layout.cancel_rect) {
                    hover.over_cancel = true;
                    interactive = true;
                } else if draw::point_in_rect(mx, my, layout.pill_rect) {
                    interactive = true;
                }
            }

            // Check hovered drawing's `×` / `Copy` controls first (so moving onto `×` keeps hover alive).
            let mut next_hover_item = None;
            if let Some(prev_id) = hover.item_id
                && let Some(it) = items.iter().find(|it| it.internal_id == prev_id)
            {
                let close_r = draw::close_button_rect(it, vp);
                let close_pad = [close_r[0] - 4.0, close_r[1] - 4.0, close_r[2] + 8.0, close_r[3] + 8.0];
                if draw::point_in_rect(mx, my, close_pad) {
                    next_hover_item = Some(prev_id);
                    hover.over_close = true;
                    interactive = true;
                } else if let Some(copy_r) = draw::copy_button_rect(it, vp)
                    && draw::point_in_rect(mx, my, copy_r)
                {
                    next_hover_item = Some(prev_id);
                    hover.over_copy = true;
                    interactive = true;
                }
            }
            if next_hover_item.is_none() {
                for it in items.iter().rev() {
                    if it.opacity(now_s) > 0.25 && draw::hit_test_item(mx, my, it, vp) {
                        next_hover_item = Some(it.internal_id);
                        if let Some(copy_r) = draw::copy_button_rect(it, vp)
                            && draw::point_in_rect(mx, my, copy_r)
                        {
                            hover.over_copy = true;
                            interactive = true;
                        }
                        let close_r = draw::close_button_rect(it, vp);
                        if draw::point_in_rect(mx, my, close_r) {
                            hover.over_close = true;
                            interactive = true;
                        }
                        break;
                    }
                }
            }
            hover.item_id = next_hover_item;
        } else {
            hover.item_id = None;
        }

        // 4. Process user clicks captured while interactive (guaranteed non-injected).
        let clicks: Vec<(f64, f64, bool)> = PENDING_CLICKS.with(|q| std::mem::take(&mut *q.borrow_mut()));
        for (cx, cy, is_right) in clicks {
            // Floating HUD pill Pause/Resume & Stop buttons.
            if !is_right && let Some(ref hud) = pose.hud {
                let hlayout = draw::hud_pill_layout(primary_vp, hud.live);
                if let Some(mr) = hlayout.mute_rect
                    && draw::point_in_rect(cx, cy, mr)
                {
                    let _ = action_tx.send(OverlayAction::HudToggleMute);
                    dirty = true;
                    continue;
                }
                if draw::point_in_rect(cx, cy, hlayout.stop_rect) {
                    let _ = action_tx.send(OverlayAction::HudStop);
                    dirty = true;
                    continue;
                }
            }
            // Confirm pill Approve / Cancel.
            if !is_right
                && pose.visible
                && let Some(ref cf) = pose.confirm
            {
                let layout = draw::confirm_pill_layout(smooth_pos, vp);
                if draw::point_in_rect(cx, cy, layout.approve_rect) {
                    let id = cf.confirm_id.clone();
                    pose.confirm = None;
                    let _ = action_tx.send(OverlayAction::ConfirmReply {
                        confirm_id: id,
                        approved: true,
                    });
                    dirty = true;
                    continue;
                }
                if draw::point_in_rect(cx, cy, layout.cancel_rect) {
                    let id = cf.confirm_id.clone();
                    pose.confirm = None;
                    let _ = action_tx.send(OverlayAction::ConfirmReply {
                        confirm_id: id,
                        approved: false,
                    });
                    dirty = true;
                    continue;
                }
            }

            // Hover `×` dismiss or `Copy` button on card/answer.
            if let Some(hid) = hover.item_id
                && let Some(idx) = items.iter().position(|it| it.internal_id == hid)
            {
                let close_r = draw::close_button_rect(&items[idx], vp);
                let close_pad = [close_r[0] - 4.0, close_r[1] - 4.0, close_r[2] + 8.0, close_r[3] + 8.0];
                if is_right || draw::point_in_rect(cx, cy, close_pad) {
                    let removed = items.remove(idx);
                    anchors.remove(&removed.internal_id);
                    hover.item_id = None;
                    let _ = action_tx.send(OverlayAction::DismissDrawing {
                        internal_id: removed.internal_id,
                        by_user: true,
                    });
                    dirty = true;
                    continue;
                }
                if let Some(copy_r) = draw::copy_button_rect(&items[idx], vp)
                    && draw::point_in_rect(cx, cy, copy_r)
                    && let Some(ref text) = items[idx].text
                    && copy_to_clipboard(hwnd, text)
                {
                    hover.copied_flash = Some((hid, Instant::now() + Duration::from_millis(1200)));
                    dirty = true;
                }
            }
        }

        let has_ripple = pose
            .ripple_at
            .is_some_and(|(_, start_s)| (now_s - start_s) >= 0.0 && (now_s - start_s) < 0.7);
        let active = !items.is_empty() || pose.visible || pose.hud.is_some() || has_ripple;

        set_interactive(hwnd, active && interactive);

        if active {
            renderer.resize_if_needed(hwnd);
            if let Some(target) = pose.target {
                smooth_pos[0] += (target[0] - smooth_pos[0]) * 0.28;
                smooth_pos[1] += (target[1] - smooth_pos[1]) * 0.28;
            }
            if !shown {
                unsafe {
                    let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                }
                shown = true;
            }
            let anim_t = started.elapsed().as_secs_f64();
            renderer.render_frame(hwnd, &items, &pose, smooth_pos, &hover, anim_t, now_s);
            dirty = false;
            thread::sleep(Duration::from_millis(33));
        } else {
            if shown || dirty {
                renderer.render_frame(hwnd, &[], &CompanionPose::default(), smooth_pos, &hover, 0.0, now_s);
                unsafe {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                }
                shown = false;
                dirty = false;
            }
            match rx.recv_timeout(Duration::from_millis(120)) {
                Ok(OverlayMsg::SyncBoard {
                    items: new_items,
                    now_s,
                }) => {
                    for it in &new_items {
                        if !anchors.contains_key(&it.internal_id)
                            && !matches!(it.geometry, ScreenGeometry::FloatingCard(_))
                            && let Some(anchor) = find_anchor_window(hwnd, it.geometry.anchor_point())
                        {
                            anchors.insert(it.internal_id, anchor);
                        }
                    }
                    anchors.retain(|id, _| new_items.iter().any(|it| it.internal_id == *id));
                    items = new_items;
                    board_base_s = now_s;
                    board_sync_time = Instant::now();
                    dirty = true;
                }
                Ok(OverlayMsg::SetCompanion(new_pose)) => {
                    pose = new_pose;
                    dirty = true;
                }
                Ok(OverlayMsg::SetVisibleInCapture(visible)) => unsafe {
                    let _ = SetWindowDisplayAffinity(hwnd, if visible { WDA_NONE } else { WDA_EXCLUDEFROMCAPTURE });
                },
                Ok(OverlayMsg::Shutdown) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
    }

    unsafe {
        let _ = DestroyWindow(hwnd);
        CoUninitialize();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlay_window_starts_renders_and_shuts_down_cleanly() {
        let mut ov = WinOverlay::start(false).expect("start WinOverlay");
        assert_eq!(ov.capabilities(), &["draw"]);
        ov.set_visible_in_capture(true);
        assert_eq!(ov.capabilities(), &["draw", "draw.visible"]);
        ov.sync_board(&[], 0.0);
        ov.set_companion(&CompanionPose::default());
        assert!(ov.drain_actions().is_empty());
        drop(ov);
    }
}
