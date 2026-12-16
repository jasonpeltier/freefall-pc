//! Native Windows transparent click-through overlay (Direct2D + DirectWrite
//! rendered into a premultiplied 32-bit BGRA DIB and presented atomically via
//! `UpdateLayeredWindow`).
//!
//! Window properties:
//! - `WS_EX_TOPMOST | WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW`
//!   so mouse clicks pass straight through to underlying apps, Freefall never
//!   steals focus, and the overlay never appears in Alt+Tab or the taskbar.
//! - `SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)` when `draw.visible` is
//!   off, and `WDA_NONE` when `draw.visible` is on so the model sees its own
//!   Guide drawings.
//! - Zero CPU / hidden (`SW_HIDE`) whenever there are no drawings and the
//!   companion cursor is idle/hidden.

use std::ffi::c_void;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use freefall_client_core::backend::Overlay;
use freefall_client_core::draw::{CompanionPose, CompanionState, DrawItem, DrawShape, Rgba, ScreenGeometry};
use freefall_client_core::privacy::CaptureScope;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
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

macro_rules! pt {
    ($x:expr, $y:expr) => {{
        let mut p = D2D1_ELLIPSE::default().point;
        p.X = $x;
        p.Y = $y;
        p
    }};
}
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
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetSystemMetrics, HMENU,
    MSG, PM_REMOVE, PeekMessageW, PostQuitMessage, RegisterClassW, SM_CXSCREEN, SM_CXVIRTUALSCREEN, SM_CYSCREEN,
    SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SW_HIDE, SW_SHOWNOACTIVATE, SetWindowDisplayAffinity,
    SetWindowPos, ShowWindow, TranslateMessage, ULW_ALPHA, UpdateLayeredWindow, WDA_EXCLUDEFROMCAPTURE, WDA_NONE,
    WM_DESTROY, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
    WS_POPUP,
};
use windows::core::{PCWSTR, w};

use super::ax;

enum OverlayMsg {
    SyncBoard { items: Vec<DrawItem>, now_s: f64 },
    SetCompanion(CompanionPose),
    SetVisibleInCapture(bool),
    Shutdown,
}

/// Handle to the background Win32 click-through overlay thread.
pub struct WinOverlay {
    tx: Sender<OverlayMsg>,
    advertise_visible: bool,
    thread: Option<JoinHandle<()>>,
}

impl WinOverlay {
    pub fn start(visible_in_capture: bool) -> Result<Self, String> {
        let (tx, rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
        let thread = thread::Builder::new()
            .name("freefall-win-overlay".into())
            .spawn(move || overlay_thread(rx, ready_tx, visible_in_capture))
            .map_err(|e| format!("overlay thread: {e}"))?;
        match ready_rx.recv_timeout(Duration::from_secs(3)) {
            Ok(Ok(())) => Ok(WinOverlay {
                tx,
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

    /// Push a quick visual demo (box, curved arrow, step badge, marker stroke,
    /// card, and companion cursor) so the user can preview the overlay locally.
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
                life_s: 5.0,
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
                life_s: 5.0,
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
                life_s: 5.0,
            },
            DrawItem {
                internal_id: 4,
                name: Some("demo_card".into()),
                shape: DrawShape::Answer,
                geometry: ScreenGeometry::FloatingCard([cx + 70.0, cy - 85.0, 340.0, 118.0]),
                step: None,
                text: Some(
                    "Freefall Transparent Overlay Active\n• 100% click-through (never steals focus)\n• Press Esc once to clear all drawings".into(),
                ),
                color: Rgba::from_name("green").unwrap_or(Rgba::CORAL),
                width: 3.0,
                keep: false,
                straight: false,
                speed: 700.0,
                created_at: now,
                life_s: 5.0,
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
            confirm_summary: None,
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
}

impl Drop for WinOverlay {
    fn drop(&mut self) {
        let _ = self.tx.send(OverlayMsg::Shutdown);
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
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

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_DESTROY {
        unsafe { PostQuitMessage(0) };
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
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

struct Renderer {
    d2d: ID2D1Factory,
    rt: ID2D1DCRenderTarget,
    stroke_round: ID2D1StrokeStyle,
    fmt_label: IDWriteTextFormat,
    fmt_badge: IDWriteTextFormat,
    fmt_card: IDWriteTextFormat,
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

            let surface = DibSurface::new(width, height)?;
            Ok(Renderer {
                d2d,
                rt,
                stroke_round,
                fmt_label,
                fmt_badge,
                fmt_card,
                surface,
                origin_x,
                origin_y,
            })
        }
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

    fn draw_card(&self, rect_screen: [f64; 4], text: &str, accent: Rgba, opacity: f32) {
        let w = (rect_screen[2] as f32).clamp(220.0, 440.0);
        let lines = text.lines().map(|l| (l.chars().count() / 46) + 1).sum::<usize>().max(1);
        let h = ((lines as f32) * 20.0 + 28.0).clamp(64.0, 380.0);
        let x = self
            .lx(rect_screen[0])
            .clamp(12.0, (self.surface.width as f32 - w - 12.0).max(12.0));
        let y = self
            .ly(rect_screen[1])
            .clamp(12.0, (self.surface.height as f32 - h - 12.0).max(12.0));

        let rect = D2D_RECT_F {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        };
        let rr = D2D1_ROUNDED_RECT {
            rect,
            radiusX: 12.0,
            radiusY: 12.0,
        };
        unsafe {
            if let Some(bg) = self.brush(0.06, 0.08, 0.12, 0.93 * opacity) {
                self.rt.FillRoundedRectangle(&rr, &bg);
            }
            if let Some(border) = self.rgba_brush(accent, 0.55 * opacity) {
                self.rt.DrawRoundedRectangle(&rr, &border, 1.5, None);
            }
            // Left accent stripe.
            let stripe = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: x + 6.0,
                    top: y + 10.0,
                    right: x + 10.0,
                    bottom: y + h - 10.0,
                },
                radiusX: 2.0,
                radiusY: 2.0,
            };
            if let Some(bar) = self.rgba_brush(accent, opacity) {
                self.rt.FillRoundedRectangle(&stripe, &bar);
            }
            if let Some(fg) = self.brush(0.95, 0.96, 0.99, opacity) {
                let tr = D2D_RECT_F {
                    left: x + 20.0,
                    top: y + 12.0,
                    right: x + w - 14.0,
                    bottom: y + h - 12.0,
                };
                self.draw_text(text, &self.fmt_card, tr, &fg);
            }
        }
    }

    fn draw_item(&self, item: &DrawItem, now_s: f64) {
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

                        // Arrowhead tangent from `ctrl` -> `p2`.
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
                // Paced ink reveal along the polyline length.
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
                    // High-contrast halo behind plain text.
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
            (DrawShape::Card | DrawShape::Answer, ScreenGeometry::FloatingCard(r)) => {
                if let Some(ref text) = item.text {
                    self.draw_card(*r, text, item.color, opacity);
                }
            }
            (DrawShape::Card | DrawShape::Answer, ScreenGeometry::Point([px, py])) => {
                if let Some(ref text) = item.text {
                    self.draw_card([*px + 12.0, *py + 12.0, 340.0, 140.0], text, item.color, opacity);
                }
            }
            _ => {}
        }
    }

    fn draw_companion(&self, pose: &CompanionPose, smooth_pos: [f64; 2], anim_t: f64, now_s: f64) {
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
            // Outer reactive halo (mic level when listening, breathing otherwise).
            let halo_r = 16.0 * breath + pose.mic_level * 14.0;
            if let Some(halo) = self.rgba_brush(core_color, 0.24) {
                let ell = D2D1_ELLIPSE {
                    point: pt!(x, y),
                    radiusX: halo_r,
                    radiusY: halo_r,
                };
                self.rt.FillEllipse(&ell, &halo);
            }

            // Orbiting indicator dot when Thinking or Working.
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

            // Dark backing rim + coral companion orb.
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
            // Inner highlight glint.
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

        // Status / confirmation / speech pill anchored cleanly beside the orb.
        if let Some(ref confirm) = pose.confirm_summary {
            self.draw_pill(x + 20.0, y - 13.0, &format!("Confirm: {confirm}"), core_color, 1.0);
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

    fn render_frame(
        &mut self,
        hwnd: HWND,
        items: &[DrawItem],
        pose: &CompanionPose,
        smooth_pos: [f64; 2],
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
                self.draw_item(item, now_s);
            }
            self.draw_companion(pose, smooth_pos, anim_t, now_s);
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

fn overlay_thread(rx: Receiver<OverlayMsg>, ready_tx: Sender<Result<(), String>>, initial_visible_in_capture: bool) {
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
    let mut board_sync_time = Instant::now();
    let mut board_base_s = 0.0_f64;
    let mut pose = CompanionPose::default();
    let mut smooth_pos = [vx as f64 + (vw as f64) * 0.82, vy as f64 + 90.0];
    let mut shown = false;
    let mut dirty = false;

    loop {
        // Pump Win32 messages without blocking.
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        // Drain overlay commands from the session thread.
        let mut shutdown = false;
        loop {
            match rx.try_recv() {
                Ok(OverlayMsg::SyncBoard {
                    items: new_items,
                    now_s,
                }) => {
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
        let before_expire = items.len();
        items.retain(|it| !it.is_expired(now_s));
        if items.len() != before_expire {
            dirty = true;
        }

        let has_ripple = pose
            .ripple_at
            .is_some_and(|(_, start_s)| (now_s - start_s) >= 0.0 && (now_s - start_s) < 0.7);
        let active = !items.is_empty() || pose.visible || has_ripple;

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
            renderer.render_frame(hwnd, &items, &pose, smooth_pos, anim_t, now_s);
            dirty = false;
            thread::sleep(Duration::from_millis(33));
        } else {
            if shown || dirty {
                renderer.render_frame(hwnd, &[], &CompanionPose::default(), smooth_pos, 0.0, now_s);
                unsafe {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                }
                shown = false;
                dirty = false;
            }
            // Idle: wait cleanly for the next overlay command without burning CPU.
            match rx.recv_timeout(Duration::from_millis(120)) {
                Ok(OverlayMsg::SyncBoard {
                    items: new_items,
                    now_s,
                }) => {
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
        drop(ov);
    }
}
