//! The two small windows: the box to type a request, and Settings (which is
//! also the first-run window). Each hands its result to the app window with
//! a posted message, so no state is shared across window procedures.

use std::cell::RefCell;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{COLOR_BTNFACE, HBRUSH, HFONT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    BS_DEFPUSHBUTTON, BS_PUSHBUTTON, CB_ADDSTRING, CB_GETCURSEL, CB_SETCURSEL, CBN_SELCHANGE, CBS_DROPDOWNLIST,
    CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DestroyWindow, ES_AUTOHSCROLL, ES_PASSWORD, GetDlgItem,
    GetSystemMetrics, GetWindowTextLengthW, GetWindowTextW, HMENU, IDC_ARROW, IDCANCEL, IDOK, LoadCursorW,
    PostMessageW, RegisterClassW, SM_CXSCREEN, SM_CYSCREEN, SW_HIDE, SW_SHOW, SWP_NOSIZE, SWP_NOZORDER, SendMessageW,
    SetForegroundWindow, SetWindowPos, SetWindowTextW, ShowWindow, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE, WM_COMMAND,
    WM_SETFONT, WNDCLASSW, WS_BORDER, WS_CAPTION, WS_CHILD, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_SYSMENU,
    WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::{PCWSTR, w};

use super::{WM_APP_ASK, WM_APP_SETTINGS, creds, wide};
use crate::settings::{self, LANGUAGES, PROVIDERS, Settings};

/// What Settings hands back on Save.
pub struct Saved {
    pub settings: Settings,
    /// A key typed into the field: (account, key).
    pub key: Option<(&'static str, String)>,
}

struct Ctx {
    main: HWND,
    current: Settings,
}

thread_local! {
    static CTX: RefCell<Option<Ctx>> = const { RefCell::new(None) };
    /// The typed request, picked up by the app window on WM_APP_ASK.
    pub static ASKED: RefCell<Option<String>> = const { RefCell::new(None) };
    /// The saved settings, picked up on WM_APP_SETTINGS.
    pub static SAVED: RefCell<Option<Saved>> = const { RefCell::new(None) };
}

const ASK_EDIT: i32 = 10;
const S_INTRO: i32 = 20;
const S_PROVIDER: i32 = 21;
const S_MODEL: i32 = 22;
const S_KEY: i32 = 23;
const S_KEY_HINT: i32 = 24;
const S_MODE: i32 = 25;
const S_APP: i32 = 26;
const S_LANGUAGE: i32 = 27;
const S_MODEL_HINT: i32 = 28;

const MODES: [(&str, &str); 4] = [
    ("dry-run", "Dry run: show the plan, touch nothing"),
    ("background", "Background: work inside one app, your pointer stays put"),
    ("drive", "Drive: use the mouse and keyboard like you do"),
    ("guide", "Guide: explain and point, never act"),
];

fn text_of(hwnd: HWND, id: i32) -> String {
    // SAFETY: a child of our own window; the buffer is as long as the text.
    unsafe {
        let Ok(child) = GetDlgItem(Some(hwnd), id) else {
            return String::new();
        };
        let len = GetWindowTextLengthW(child).max(0) as usize;
        let mut buf = vec![0u16; len + 1];
        let n = GetWindowTextW(child, &mut buf).max(0) as usize;
        String::from_utf16_lossy(&buf[..n.min(len)]).trim().to_string()
    }
}

fn set_text(hwnd: HWND, id: i32, text: &str) {
    let t = wide(text);
    // SAFETY: a child of our own window; the string outlives the call.
    unsafe {
        if let Ok(child) = GetDlgItem(Some(hwnd), id) {
            let _ = SetWindowTextW(child, PCWSTR(t.as_ptr()));
        }
    }
}

fn selected(hwnd: HWND, id: i32) -> usize {
    // SAFETY: a combo box of our own window.
    unsafe {
        match GetDlgItem(Some(hwnd), id) {
            Ok(c) => SendMessageW(c, CB_GETCURSEL, None, None).0.max(0) as usize,
            Err(_) => 0,
        }
    }
}

struct Builder {
    parent: HWND,
    scale: f64,
    font: HFONT,
}

impl Builder {
    fn add(&self, class: PCWSTR, text: &str, style: u32, id: i32, rect: [i32; 4]) -> HWND {
        let px = |v: i32| (v as f64 * self.scale).round() as i32;
        let t = wide(text);
        // SAFETY: a child of our own top-level window; the font outlives it.
        unsafe {
            let h = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                PCWSTR(t.as_ptr()),
                WS_CHILD | WS_VISIBLE | WINDOW_STYLE(style),
                px(rect[0]),
                px(rect[1]),
                px(rect[2]),
                px(rect[3]),
                Some(self.parent),
                Some(HMENU(id as isize as *mut _)),
                None,
                None,
            )
            .unwrap_or_default();
            SendMessageW(h, WM_SETFONT, Some(WPARAM(self.font.0 as usize)), Some(LPARAM(1)));
            h
        }
    }
    fn label(&self, text: &str, id: i32, rect: [i32; 4]) -> HWND {
        self.add(w!("STATIC"), text, 0, id, rect)
    }
    fn edit(&self, text: &str, id: i32, rect: [i32; 4], password: bool) -> HWND {
        let mut style = (WS_BORDER | WS_TABSTOP).0 | ES_AUTOHSCROLL as u32;
        if password {
            style |= ES_PASSWORD as u32;
        }
        self.add(w!("EDIT"), text, style, id, rect)
    }
    fn combo(&self, id: i32, rect: [i32; 4], items: &[&str], select: usize) -> HWND {
        let h = self.add(
            w!("COMBOBOX"),
            "",
            (WS_TABSTOP | WS_VSCROLL).0 | CBS_DROPDOWNLIST as u32,
            id,
            rect,
        );
        for item in items {
            let t = wide(item);
            // SAFETY: the string outlives the call; the box copies it.
            unsafe {
                SendMessageW(h, CB_ADDSTRING, None, Some(LPARAM(t.as_ptr() as isize)));
            }
        }
        // SAFETY: our own combo box.
        unsafe {
            SendMessageW(
                h,
                CB_SETCURSEL,
                Some(WPARAM(select.min(items.len().saturating_sub(1)))),
                None,
            );
        }
        h
    }
    fn button(&self, text: &str, id: i32, rect: [i32; 4], default: bool) -> HWND {
        let kind = if default { BS_DEFPUSHBUTTON } else { BS_PUSHBUTTON };
        self.add(w!("BUTTON"), text, WS_TABSTOP.0 | kind as u32, id, rect)
    }
}

fn register(class: PCWSTR, proc: extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT) {
    // SAFETY: a window class of this process; registering twice is harmless.
    unsafe {
        let Ok(instance) = GetModuleHandleW(None) else { return };
        let wc = WNDCLASSW {
            lpfnWndProc: Some(proc),
            hInstance: instance.into(),
            lpszClassName: class,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: HBRUSH((COLOR_BTNFACE.0 + 1) as isize as *mut _),
            ..Default::default()
        };
        RegisterClassW(&wc);
    }
}

fn top_level(class: PCWSTR, title: PCWSTR, size: (i32, i32), scale: f64, topmost: bool) -> Option<HWND> {
    let px = |v: i32| (v as f64 * scale).round() as i32;
    let ex = if topmost {
        WS_EX_TOPMOST | WS_EX_TOOLWINDOW
    } else {
        WINDOW_EX_STYLE(0)
    };
    // SAFETY: a top-level window of our own class, centred on the primary screen.
    unsafe {
        let instance = GetModuleHandleW(None).ok()?;
        let hwnd = CreateWindowExW(
            ex,
            class,
            title,
            WS_POPUP | WS_CAPTION | WS_SYSMENU,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            px(size.0),
            px(size.1),
            None,
            None,
            Some(instance.into()),
            None,
        )
        .ok()?;
        let x = (GetSystemMetrics(SM_CXSCREEN) - px(size.0)) / 2;
        let y = (GetSystemMetrics(SM_CYSCREEN) - px(size.1)) / 3;
        let _ = SetWindowPos(hwnd, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER);
        Some(hwnd)
    }
}

fn command(wparam: WPARAM) -> (i32, u32) {
    ((wparam.0 & 0xFFFF) as i32, ((wparam.0 >> 16) & 0xFFFF) as u32)
}

// ---- the box to type a request ----

extern "system" fn ask_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_COMMAND => {
            let (id, _) = command(wparam);
            if id == IDOK.0 {
                let text = text_of(hwnd, ASK_EDIT);
                // Hide first: the box must not be in the frame the model sees.
                // SAFETY: our own window.
                unsafe {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                }
                set_text(hwnd, ASK_EDIT, "");
                if !text.is_empty() {
                    ASKED.with(|a| *a.borrow_mut() = Some(text));
                    let main = CTX.with(|c| c.borrow().as_ref().map(|c| c.main));
                    if let Some(main) = main {
                        // SAFETY: the app window of this thread.
                        unsafe {
                            let _ = PostMessageW(Some(main), WM_APP_ASK, WPARAM(0), LPARAM(0));
                        }
                    }
                }
                return LRESULT(0);
            }
            if id == IDCANCEL.0 {
                // SAFETY: our own window.
                unsafe {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                }
                return LRESULT(0);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            // SAFETY: our own window; kept for the next request.
            unsafe {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            LRESULT(0)
        }
        // SAFETY: default handling for everything else.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Create the (hidden) request box.
pub fn create_ask(main: HWND, scale: f64, font: HFONT) -> Option<HWND> {
    CTX.with(|c| {
        let mut c = c.borrow_mut();
        if c.is_none() {
            *c = Some(Ctx {
                main,
                current: Settings::default(),
            });
        }
    });
    let class = w!("VachakOSAsk");
    register(class, ask_proc);
    let hwnd = top_level(class, w!("Ask VachakOS"), (520, 96), scale, true)?;
    let b = Builder {
        parent: hwnd,
        scale,
        font,
    };
    b.edit("", ASK_EDIT, [12, 14, 396, 26], false);
    b.button("Send", IDOK.0, [416, 13, 84, 28], true);
    Some(hwnd)
}

pub fn show_ask(hwnd: HWND) {
    // SAFETY: our own window and its field.
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        if let Ok(edit) = GetDlgItem(Some(hwnd), ASK_EDIT) {
            let _ = SetFocus(Some(edit));
        }
    }
}

// ---- Settings ----

fn provider_changed(hwnd: HWND) {
    let p = &PROVIDERS[selected(hwnd, S_PROVIDER).min(PROVIDERS.len() - 1)];
    let hint = match p.key_account {
        None => p.key_hint.to_string(),
        Some(account) if creds::saved(account) => {
            format!("A key is saved. Leave this empty to keep it. ({})", p.key_hint)
        }
        Some(_) => format!(
            "Paste your key. It is saved in Windows Credential Manager. {}",
            p.key_hint
        ),
    };
    set_text(hwnd, S_KEY_HINT, &hint);
    set_text(hwnd, S_MODEL_HINT, &format!("Empty uses {}", p.default_model));
    let mut preview = CTX
        .with(|c| c.borrow().as_ref().map(|c| c.current.clone()))
        .unwrap_or_default();
    preview.provider = p.name.into();
    preview.private_app = text_of(hwnd, S_APP);
    set_text(hwnd, S_INTRO, &settings::disclosure(&preview));
}

fn save(hwnd: HWND) {
    let Some(mut s) = CTX.with(|c| c.borrow().as_ref().map(|c| c.current.clone())) else {
        return;
    };
    let p = &PROVIDERS[selected(hwnd, S_PROVIDER).min(PROVIDERS.len() - 1)];
    s.provider = p.name.into();
    s.model = text_of(hwnd, S_MODEL);
    s.mode = MODES[selected(hwnd, S_MODE).min(MODES.len() - 1)].0.into();
    s.private_app = text_of(hwnd, S_APP);
    s.voice_language = LANGUAGES[selected(hwnd, S_LANGUAGE).min(LANGUAGES.len() - 1)].0.into();
    s.onboarded = true;
    let typed = text_of(hwnd, S_KEY);
    let key = p.key_account.filter(|_| !typed.is_empty()).map(|a| (a, typed));
    SAVED.with(|v| *v.borrow_mut() = Some(Saved { settings: s, key }));
    let main = CTX.with(|c| c.borrow().as_ref().map(|c| c.main));
    // SAFETY: our own windows on this thread.
    unsafe {
        if let Some(main) = main {
            let _ = PostMessageW(Some(main), WM_APP_SETTINGS, WPARAM(0), LPARAM(0));
        }
        let _ = DestroyWindow(hwnd);
    }
}

extern "system" fn settings_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_COMMAND => {
            let (id, code) = command(wparam);
            if id == IDOK.0 {
                save(hwnd);
            } else if id == IDCANCEL.0 {
                // SAFETY: our own window.
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
            } else if id == S_PROVIDER && code == CBN_SELCHANGE {
                provider_changed(hwnd);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            // SAFETY: our own window.
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        // SAFETY: default handling for everything else.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Open Settings (the first-run window when `current.onboarded` is false).
pub fn open_settings(main: HWND, scale: f64, font: HFONT, current: &Settings) -> Option<HWND> {
    CTX.with(|c| {
        *c.borrow_mut() = Some(Ctx {
            main,
            current: current.clone(),
        })
    });
    let class = w!("VachakOSSettings");
    register(class, settings_proc);
    let title = if current.onboarded {
        w!("VachakOS settings")
    } else {
        w!("Welcome to VachakOS")
    };
    let hwnd = top_level(class, title, (500, 470), scale, false)?;
    let b = Builder {
        parent: hwnd,
        scale,
        font,
    };
    let (lx, fx, fw) = (16, 150, 320);
    b.label("", S_INTRO, [lx, 12, 456, 70]);

    b.label("Model", 0, [lx, 96, 130, 20]);
    let names: Vec<&str> = PROVIDERS.iter().map(|p| p.name).collect();
    let at = PROVIDERS
        .iter()
        .position(|p| p.name == settings::provider(&current.provider).name)
        .unwrap_or(0);
    b.combo(S_PROVIDER, [fx, 92, fw, 240], &names, at);

    b.label("Model name", 0, [lx, 132, 130, 20]);
    b.edit(&current.model, S_MODEL, [fx, 128, fw, 24], false);
    b.label("", S_MODEL_HINT, [fx, 154, fw, 18]);

    b.label("API key", 0, [lx, 182, 130, 20]);
    b.edit("", S_KEY, [fx, 178, fw, 24], true);
    b.label("", S_KEY_HINT, [fx, 206, fw, 48]);

    b.label("Mode", 0, [lx, 266, 130, 20]);
    let modes: Vec<&str> = MODES.iter().map(|m| m.1).collect();
    let at = MODES.iter().position(|m| m.0 == current.mode).unwrap_or(0);
    b.combo(S_MODE, [fx, 262, fw, 200], &modes, at);

    b.label("Only this app", 0, [lx, 302, 130, 20]);
    b.edit(&current.private_app, S_APP, [fx, 298, fw, 24], false);
    b.label(
        "Private mode: a program name such as notepad. Empty shares the whole screen.",
        0,
        [fx, 324, fw, 34],
    );

    b.label("Voice language", 0, [lx, 366, 130, 20]);
    let languages: Vec<&str> = LANGUAGES.iter().map(|l| l.1).collect();
    let at = LANGUAGES
        .iter()
        .position(|l| l.0 == current.voice_language)
        .unwrap_or(0);
    b.combo(S_LANGUAGE, [fx, 362, fw, 240], &languages, at);

    b.button("Save", IDOK.0, [fx + fw - 190, 398, 90, 28], true);
    b.button("Cancel", IDCANCEL.0, [fx + fw - 90, 398, 90, 28], false);
    provider_changed(hwnd);
    // SAFETY: our own window.
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
    }
    Some(hwnd)
}
