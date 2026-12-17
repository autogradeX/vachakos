//! The on-screen companion: a click-through, always-on-top window over the
//! whole desktop that shows where the agent is about to act (a ring) and
//! what it is doing or saying (a caption at the bottom of the primary
//! screen). It never takes focus or input, and it is excluded from capture,
//! so the model never sees it.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreatePen, CreateSolidBrush, DT_CENTER, DT_NOPREFIX, DT_WORDBREAK, DeleteObject, DrawTextW, Ellipse,
    EndPaint, FillRect, GetStockObject, HFONT, HGDIOBJ, InvalidateRect, NULL_BRUSH, PAINTSTRUCT, PS_SOLID, RoundRect,
    SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, GetSystemMetrics, LWA_COLORKEY, RegisterClassW, SM_CXSCREEN, SM_CXVIRTUALSCREEN,
    SM_CYSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SW_HIDE, SW_SHOWNOACTIVATE,
    SetLayeredWindowAttributes, SetWindowDisplayAffinity, ShowWindow, WDA_EXCLUDEFROMCAPTURE, WM_PAINT, WNDCLASSW,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::w;

use super::make_font;

/// Pixels of this colour are see-through.
const KEY: COLORREF = COLORREF(0x00FF_00FF);
const ACCENT: COLORREF = COLORREF(0x00F2_8A2B); // BGR: a clear blue
const PILL: COLORREF = COLORREF(0x0020_2020);
const TEXT: COLORREF = COLORREF(0x00FF_FFFF);
const POINT_FOR: Duration = Duration::from_secs(3);
const CAPTION_FOR: Duration = Duration::from_secs(9);

#[derive(Default)]
struct State {
    /// Top-left of the window (the virtual screen) in global pixels.
    origin: (i32, i32),
    point: Option<(i32, i32, Instant)>,
    caption: Option<(String, Instant)>,
    /// A caption that stays while the agent works (the status).
    sticky: bool,
    font: HFONT,
    scale: f64,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

pub struct Overlay {
    hwnd: HWND,
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_PAINT {
        paint(hwnd);
        return LRESULT(0);
    }
    // SAFETY: default handling for everything else.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn paint(hwnd: HWND) {
    STATE.with(|s| {
        let s = s.borrow();
        // SAFETY: GDI on our own window between BeginPaint and EndPaint;
        // every object created here is deleted here.
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            let key = CreateSolidBrush(KEY);
            FillRect(dc, &ps.rcPaint, key);
            let _ = DeleteObject(HGDIOBJ(key.0));
            let px = |v: f64| (v * s.scale).round() as i32;

            if let Some((x, y, _)) = s.point {
                let (x, y) = (x - s.origin.0, y - s.origin.1);
                let pen = CreatePen(PS_SOLID, px(4.0), ACCENT);
                let old_pen = SelectObject(dc, HGDIOBJ(pen.0));
                let old_brush = SelectObject(dc, GetStockObject(NULL_BRUSH));
                let r = px(18.0);
                let _ = Ellipse(dc, x - r, y - r, x + r, y + r);
                let dot = CreateSolidBrush(ACCENT);
                SelectObject(dc, HGDIOBJ(dot.0));
                let d = px(4.0);
                let _ = Ellipse(dc, x - d, y - d, x + d, y + d);
                SelectObject(dc, old_brush);
                SelectObject(dc, old_pen);
                let _ = DeleteObject(HGDIOBJ(dot.0));
                let _ = DeleteObject(HGDIOBJ(pen.0));
            }

            if let Some((text, _)) = &s.caption {
                // Bottom centre of the primary screen (its origin is 0,0).
                let (sw, sh) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
                let width = px(560.0).min(sw - px(40.0));
                let left = (sw - width) / 2 - s.origin.0;
                let mut words: Vec<u16> = text.encode_utf16().collect();
                let old_font = SelectObject(dc, HGDIOBJ(s.font.0));
                let pad = px(14.0);
                let mut measure = RECT {
                    left: 0,
                    top: 0,
                    right: width - 2 * pad,
                    bottom: 0,
                };
                let flags = DT_CENTER | DT_WORDBREAK | DT_NOPREFIX;
                DrawTextW(
                    dc,
                    &mut words,
                    &mut measure,
                    flags | windows::Win32::Graphics::Gdi::DT_CALCRECT,
                );
                let height = (measure.bottom - measure.top).min(px(220.0)) + 2 * pad;
                let top = sh - px(96.0) - height - s.origin.1;
                let brush = CreateSolidBrush(PILL);
                let pen = CreatePen(PS_SOLID, 1, PILL);
                let old_brush = SelectObject(dc, HGDIOBJ(brush.0));
                let old_pen = SelectObject(dc, HGDIOBJ(pen.0));
                let _ = RoundRect(dc, left, top, left + width, top + height, px(18.0), px(18.0));
                SetBkMode(dc, TRANSPARENT);
                SetTextColor(dc, TEXT);
                let mut area = RECT {
                    left: left + pad,
                    top: top + pad,
                    right: left + width - pad,
                    bottom: top + height - pad,
                };
                DrawTextW(dc, &mut words, &mut area, flags);
                SelectObject(dc, old_pen);
                SelectObject(dc, old_brush);
                SelectObject(dc, old_font);
                let _ = DeleteObject(HGDIOBJ(pen.0));
                let _ = DeleteObject(HGDIOBJ(brush.0));
            }
            let _ = EndPaint(hwnd, &ps);
        }
    });
}

impl Overlay {
    pub fn new(scale: f64) -> Result<Overlay, String> {
        // SAFETY: a window of our own class on this thread.
        unsafe {
            let instance = GetModuleHandleW(None).map_err(|e| e.to_string())?;
            let class = w!("VachakOSOverlay");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wndproc),
                hInstance: instance.into(),
                lpszClassName: class,
                ..Default::default()
            };
            RegisterClassW(&wc);
            let origin = (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN));
            let hwnd = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                class,
                w!("VachakOS companion"),
                WS_POPUP,
                origin.0,
                origin.1,
                GetSystemMetrics(SM_CXVIRTUALSCREEN),
                GetSystemMetrics(SM_CYVIRTUALSCREEN),
                None,
                None,
                Some(instance.into()),
                None,
            )
            .map_err(|e| format!("companion window: {e}"))?;
            SetLayeredWindowAttributes(hwnd, KEY, 0, LWA_COLORKEY).map_err(|e| e.to_string())?;
            // Never in a frame the model sees (Windows 10 2004 and later;
            // on older systems the call fails and the companion stays hidden
            // from nothing, so it is not shown at all).
            let hidden_from_capture = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE).is_ok();
            STATE.with(|s| {
                let mut s = s.borrow_mut();
                s.origin = origin;
                s.scale = if hidden_from_capture { scale } else { 0.0 };
                s.font = make_font(scale, 15.0, true);
            });
            Ok(Overlay { hwnd })
        }
    }

    fn refresh(&self) {
        let (show, usable) = STATE.with(|s| {
            let s = s.borrow();
            (s.point.is_some() || s.caption.is_some(), s.scale > 0.0)
        });
        // SAFETY: our own window.
        unsafe {
            let _ = ShowWindow(self.hwnd, if show && usable { SW_SHOWNOACTIVATE } else { SW_HIDE });
            let _ = InvalidateRect(Some(self.hwnd), None, true);
        }
    }

    /// Where the agent is about to act, in global pixels.
    pub fn point(&self, x: f64, y: f64) {
        STATE.with(|s| s.borrow_mut().point = Some((x.round() as i32, y.round() as i32, Instant::now())));
        self.refresh();
    }

    /// A reply or note: shown for a few seconds.
    pub fn say(&self, text: &str) {
        self.caption(text, false);
    }

    /// The status while the agent works: stays until replaced or cleared.
    pub fn status(&self, text: &str) {
        self.caption(text, true);
    }

    fn caption(&self, text: &str, sticky: bool) {
        let text: String = text.trim().chars().take(600).collect();
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.sticky = sticky;
            s.caption = (!text.is_empty()).then(|| (text, Instant::now()));
        });
        self.refresh();
    }

    /// The status is over; a reply on screen stays for its own time.
    pub fn clear_status(&self) {
        let changed = STATE.with(|s| {
            let mut s = s.borrow_mut();
            let was = s.sticky && s.caption.is_some();
            if was {
                s.caption = None;
            }
            s.sticky = false;
            was
        });
        if changed {
            self.refresh();
        }
    }

    /// Called on a timer: drop what has been on screen long enough.
    pub fn tick(&self) {
        let changed = STATE.with(|s| {
            let mut s = s.borrow_mut();
            let mut changed = false;
            if s.point.is_some_and(|(_, _, t)| t.elapsed() >= POINT_FOR) {
                s.point = None;
                changed = true;
            }
            if !s.sticky && s.caption.as_ref().is_some_and(|(_, t)| t.elapsed() >= CAPTION_FOR) {
                s.caption = None;
                changed = true;
            }
            changed
        });
        if changed {
            self.refresh();
        }
    }

    pub fn hide(&self) {
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.point = None;
            s.caption = None;
        });
        self.refresh();
    }
}
