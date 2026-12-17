//! The Win32 side of the app: one hidden window that owns the tray icon,
//! the talk shortcut, the microphone messages and the menu; the companion
//! overlay; the request box and Settings. The session runs on the worker
//! thread ([`crate::worker`]) and talks to this thread with posted messages.

pub mod creds;
pub mod dialogs;
pub mod mic;
pub mod overlay;
pub mod platform;

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};

use vachakos_client_core::protocol::Mode;
use vachakos_windows::hooks::{Pumped, pumped};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, CreateFontW, DIB_RGB_COLORS, DeleteObject, HFONT,
    HGDIOBJ,
};
use windows::Win32::Media::Audio::WAVEHDR;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForSystem, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, MOD_CONTROL, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey, VK_CONTROL, VK_SPACE,
};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
    Shell_NotifyIconW, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyMenu,
    DestroyWindow, DispatchMessageW, FindWindowW, GetCursorPos, GetMessageW, HICON, ICONINFO, IDYES, IsDialogMessageW,
    IsWindow, KillTimer, MB_DEFBUTTON2, MB_ICONWARNING, MB_YESNO, MF_CHECKED, MF_GRAYED, MF_POPUP, MF_SEPARATOR,
    MF_STRING, MSG, MessageBoxW, PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW, SW_SHOWNORMAL,
    SetForegroundWindow, SetTimer, TPM_BOTTOMALIGN, TPM_RIGHTBUTTON, TrackPopupMenu, TranslateMessage, WINDOW_EX_STYLE,
    WM_APP, WM_COMMAND, WM_DESTROY, WM_HOTKEY, WM_LBUTTONUP, WM_RBUTTONUP, WM_TIMER, WNDCLASSW, WS_OVERLAPPED,
};
use windows::core::{PCWSTR, w};

use crate::audio;
use crate::brain;
use crate::settings::{self, Settings};
use crate::worker::{BrainStart, Plan, Request, Update, Worker, status};

/// The tray icon's callback.
const WM_APP_TRAY: u32 = WM_APP + 1;
/// The worker has updates waiting.
const WM_APP_UPDATE: u32 = WM_APP + 2;
/// The request box has a request (`dialogs::ASKED`).
pub(crate) const WM_APP_ASK: u32 = WM_APP + 3;
/// Settings were saved (`dialogs::SAVED`).
pub(crate) const WM_APP_SETTINGS: u32 = WM_APP + 4;

const HOTKEY_TALK: i32 = 1;
const TIMER_TALK: usize = 1;
const TIMER_OVERLAY: usize = 2;

const CMD_ASK: usize = 100;
const CMD_STOP: usize = 101;
const CMD_MODE: usize = 110; // + index into MODES
const CMD_SETTINGS: usize = 120;
const CMD_LOGS: usize = 121;
const CMD_QUIT: usize = 130;

const MODES: [(Mode, &str); 4] = [
    (Mode::DryRun, "Dry run (show the plan only)"),
    (Mode::Background, "Background (inside one app)"),
    (Mode::Drive, "Drive (your mouse and keyboard)"),
    (Mode::Guide, "Guide (explain and point)"),
];

const DRIVE_CONSENT: &str = "In Drive mode VachakOS moves your pointer and types on your keyboard, in whatever window \
                             is in front, to do what you ask.\n\nIt still asks before sending, deleting, paying or \
                             entering a password. Press Esc twice to stop everything at once; moving the mouse or \
                             typing pauses it.\n\nTurn Drive mode on?";

pub(crate) fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// Segoe UI at `points`, scaled for the display.
pub(crate) fn make_font(scale: f64, points: f64, bold: bool) -> HFONT {
    let height = -((points * scale).round() as i32);
    // SAFETY: plain GDI; the font lives as long as the app.
    unsafe {
        CreateFontW(
            height,
            0,
            0,
            0,
            if bold { 600 } else { 400 },
            0,
            0,
            0,
            windows::Win32::Graphics::Gdi::DEFAULT_CHARSET,
            windows::Win32::Graphics::Gdi::OUT_DEFAULT_PRECIS,
            windows::Win32::Graphics::Gdi::CLIP_DEFAULT_PRECIS,
            windows::Win32::Graphics::Gdi::CLEARTYPE_QUALITY,
            0,
            w!("Segoe UI"),
        )
    }
}

/// A round tray icon in one colour (0xRRGGBB), drawn in memory: no icon file.
fn dot_icon(rgb: u32) -> Option<HICON> {
    const N: i32 = 32;
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: N,
            biHeight: -N,
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        },
        ..Default::default()
    };
    // SAFETY: the DIB section is N*N BGRA pixels, written within bounds; the
    // bitmaps are deleted once the icon owns its own copies.
    unsafe {
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let color = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        if bits.is_null() {
            return None;
        }
        let pixels = std::slice::from_raw_parts_mut(bits as *mut u32, (N * N) as usize);
        let centre = (N as f32 - 1.0) / 2.0;
        for y in 0..N {
            for x in 0..N {
                let d = ((x as f32 - centre).powi(2) + (y as f32 - centre).powi(2)).sqrt();
                // Soft edge: alpha falls off over the last pixel of the radius.
                let alpha = (14.5 - d).clamp(0.0, 1.0);
                let a = (alpha * 255.0) as u32;
                let ch = |shift: u32| (((rgb >> shift) & 0xFF) * a / 255) << shift;
                pixels[(y * N + x) as usize] = (a << 24) | ch(16) | ch(8) | ch(0);
            }
        }
        let mask = CreateBitmap(N, N, 1, 1, None);
        let icon = CreateIconIndirect(&ICONINFO {
            fIcon: true.into(),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask,
            hbmColor: color,
        })
        .ok();
        let _ = DeleteObject(HGDIOBJ(mask.0));
        let _ = DeleteObject(HGDIOBJ(color.0));
        icon
    }
}

/// Icon colours (0xRRGGBB): idle, listening, working, stopped.
const GREY: u32 = 0x007A_7F87;
const GREEN: u32 = 0x0028_B463;
const BLUE: u32 = 0x002B_8AF2;
const RED: u32 = 0x00D6_4541;

struct App {
    hwnd: HWND,
    scale: f64,
    font: HFONT,
    settings: Settings,
    settings_path: PathBuf,
    logs: PathBuf,
    tx: Sender<Request>,
    updates: Receiver<Update>,
    overlay: Option<overlay::Overlay>,
    ask: Option<HWND>,
    settings_window: Option<HWND>,
    mic: Option<mic::Mic>,
    status: String,
    sharing: bool,
    icon: Option<HICON>,
    hotkey: bool,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

/// The message Explorer broadcasts when the taskbar is created again (after
/// it restarts): the tray icon must be added again. 0 until registered.
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

/// Run `f` on the app state. Skipped (None) when the state is already in
/// use further up the stack: a window procedure can be re-entered while a
/// menu or a message box is open, and those calls must not touch it.
fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|a| a.try_borrow_mut().ok().and_then(|mut a| a.as_mut().map(f)))
}

impl App {
    fn tray(&mut self, action: windows::Win32::UI::Shell::NOTIFY_ICON_MESSAGE, balloon: Option<&str>) {
        let mut data = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: 1,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_APP_TRAY,
            hIcon: self.icon.unwrap_or_default(),
            ..Default::default()
        };
        let tip = format!("VachakOS: {}. Hold Ctrl+Space to talk.", self.status);
        copy_into(&mut data.szTip, &tip);
        if let Some(text) = balloon {
            data.uFlags |= NIF_INFO;
            data.dwInfoFlags = NIIF_INFO;
            copy_into(&mut data.szInfoTitle, "VachakOS");
            copy_into(&mut data.szInfo, text);
        }
        // SAFETY: `data` is fully initialised and outlives the call.
        unsafe {
            let _ = Shell_NotifyIconW(action, &data);
        }
    }

    fn set_icon(&mut self, rgb: u32) {
        let old = self.icon.take();
        self.icon = dot_icon(rgb);
        self.tray(NIM_MODIFY, None);
        if let Some(old) = old {
            // SAFETY: an icon this app created, no longer shown.
            unsafe {
                let _ = DestroyIcon(old);
            }
        }
    }

    fn notice(&mut self, text: &str) {
        let key_values: Vec<String> = settings::PROVIDERS
            .iter()
            .filter_map(|p| p.key_account)
            .filter_map(creds::read)
            .collect();
        let secrets: Vec<&str> = key_values.iter().map(String::as_str).collect();
        let text = brain::redact(text, &secrets);
        self.tray(NIM_MODIFY, Some(&text));
    }

    /// The plan for the worker from the settings and the saved keys.
    fn plan(&self) -> (Plan, Option<&'static str>) {
        let s = &self.settings;
        let (mode, note) = s.effective_mode();
        let spec = settings::spec(&s.provider, &s.model);
        let extra = s.voice_arguments();
        let keys: BTreeMap<String, String> = settings::brain_key_accounts(&s.provider)
            .into_iter()
            .filter_map(|a| creds::read(a).map(|k| (a.to_string(), k)))
            .collect();
        let brain = brain::local_endpoint(&s.brain_url).and_then(|addr| {
            let exe_dir = std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(PathBuf::from))
                .unwrap_or_default();
            let python = std::env::var("VACHAKOS_PYTHON").ok();
            let launch = brain::launch(
                &exe_dir,
                python.as_deref(),
                &addr.ip().to_string(),
                addr.port(),
                &spec,
                &extra,
                |p| p.exists(),
            )?;
            Ok(BrainStart {
                launch,
                env: brain::child_env(&keys),
                log: self.logs.join("brain.log"),
                fingerprint: brain::fingerprint(&spec, &extra, &keys),
            })
        });
        let plan = Plan {
            brain_url: s.brain_url.clone(),
            mode,
            private: s.private(),
            drive_consent: s.drive_consent,
            brain,
        };
        (plan, note)
    }

    fn apply(&mut self) {
        let (plan, note) = self.plan();
        let _ = self.tx.send(Request::Apply(Box::new(plan)));
        if let Some(note) = note {
            self.notice(note);
        }
    }

    fn save(&mut self) {
        if let Err(e) = self.settings.save(&self.settings_path) {
            self.notice(&e);
        }
    }

    fn start_talking(&mut self) {
        if self.mic.is_some() {
            return;
        }
        match mic::Mic::start(self.hwnd) {
            Ok(m) => {
                self.mic = Some(m);
                let _ = self.tx.send(Request::TalkStart);
                // SAFETY: a timer on our own window, polling the talk key.
                unsafe {
                    SetTimer(Some(self.hwnd), TIMER_TALK, 30, None);
                }
            }
            Err(e) => self.notice(&e),
        }
    }

    fn talk_ended(&mut self) {
        self.mic = None;
        let _ = self.tx.send(Request::TalkEnd);
    }

    fn on_update(&mut self, update: Update) {
        match update {
            Update::Status(s) => {
                // The brain's own "Listening" and "Paused" labels mean the task is over.
                let idle = matches!(s.as_str(), status::READY | "Listening" | "Paused");
                let colour = match s.as_str() {
                    _ if idle => GREY,
                    status::LISTENING => GREEN,
                    status::STOPPED => RED,
                    _ => BLUE,
                };
                if let Some(o) = &self.overlay {
                    match s.as_str() {
                        _ if idle => o.clear_status(),
                        status::STOPPED => o.say("Stopped."),
                        other => o.status(&format!("{other}\u{2026}")),
                    }
                }
                self.status = s;
                self.set_icon(colour);
            }
            Update::Say(text) => match &self.overlay {
                Some(o) => o.say(&text),
                None => self.notice(&text),
            },
            Update::Point { x, y, .. } => {
                if let Some(o) = &self.overlay {
                    o.point(x, y);
                }
            }
            Update::Notice(text) => self.notice(&text),
            Update::Sharing(on) => self.sharing = on,
        }
    }
}

fn copy_into(dst: &mut [u16], text: &str) {
    let mut n = 0;
    for unit in text.encode_utf16().take(dst.len().saturating_sub(1)) {
        dst[n] = unit;
        n += 1;
    }
    // Never end on half a surrogate pair.
    if n > 0 && (0xD800..0xDC00).contains(&dst[n - 1]) {
        n -= 1;
    }
    dst[n] = 0;
}

fn message_box(owner: HWND, text: &str, flags: windows::Win32::UI::WindowsAndMessaging::MESSAGEBOX_STYLE) -> bool {
    let (t, title) = (wide(text), wide("VachakOS"));
    // SAFETY: both strings outlive the call.
    unsafe { MessageBoxW(Some(owner), PCWSTR(t.as_ptr()), PCWSTR(title.as_ptr()), flags) == IDYES }
}

/// Set the mode from the tray menu. Drive asks for consent first, outside
/// any borrow of the app state (the message box runs its own message loop).
fn choose_mode(hwnd: HWND, mode: Mode) {
    let needs_consent = with_app(|a| mode == Mode::Drive && !a.settings.drive_consent).unwrap_or(false);
    if needs_consent && !message_box(hwnd, DRIVE_CONSENT, MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2) {
        return;
    }
    with_app(|a| {
        if mode == Mode::Drive {
            a.settings.drive_consent = true;
        }
        a.settings.mode = mode.as_str().into();
        a.save();
        a.apply();
    });
}

fn show_menu(hwnd: HWND) {
    let Some((mode, sharing)) = with_app(|a| (a.settings.requested_mode(), a.sharing)) else {
        return;
    };
    // SAFETY: a popup menu built, shown and destroyed here; the strings are
    // static. TrackPopupMenu runs its own loop, so no app state is borrowed.
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let Ok(modes) = CreatePopupMenu() else { return };
        for (i, (m, label)) in MODES.iter().enumerate() {
            let label = wide(label);
            let flags = if *m == mode { MF_STRING | MF_CHECKED } else { MF_STRING };
            let _ = AppendMenuW(modes, flags, CMD_MODE + i, PCWSTR(label.as_ptr()));
        }
        let _ = AppendMenuW(menu, MF_STRING, CMD_ASK, w!("Ask VachakOS\u{2026}"));
        let stop = if sharing { MF_STRING } else { MF_STRING | MF_GRAYED };
        let _ = AppendMenuW(menu, stop, CMD_STOP, w!("Stop (or press Esc twice)"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_POPUP, modes.0 as usize, w!("Mode"));
        let _ = AppendMenuW(menu, MF_STRING, CMD_SETTINGS, w!("Settings\u{2026}"));
        let _ = AppendMenuW(menu, MF_STRING, CMD_LOGS, w!("Open the log folder"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, CMD_QUIT, w!("Quit VachakOS"));
        let mut at = POINT::default();
        let _ = GetCursorPos(&mut at);
        // Needed so the menu closes when the user clicks elsewhere.
        let _ = SetForegroundWindow(hwnd);
        let _ = TrackPopupMenu(menu, TPM_RIGHTBUTTON | TPM_BOTTOMALIGN, at.x, at.y, None, hwnd, None);
        let _ = DestroyMenu(menu);
    }
}

fn open_settings(hwnd: HWND) {
    let Some((existing, scale, font, current)) = with_app(|a| (a.settings_window, a.scale, a.font, a.settings.clone()))
    else {
        return;
    };
    // SAFETY: a window handle of this thread.
    if let Some(w) = existing.filter(|w| unsafe { IsWindow(Some(*w)).as_bool() }) {
        // SAFETY: as above.
        unsafe {
            let _ = SetForegroundWindow(w);
        }
        return;
    }
    let window = dialogs::open_settings(hwnd, scale, font, &current);
    with_app(|a| a.settings_window = window);
}

fn on_command(hwnd: HWND, id: usize) {
    match id {
        CMD_ASK => {
            if let Some(Some(ask)) = with_app(|a| a.ask) {
                dialogs::show_ask(ask);
            }
        }
        CMD_STOP => {
            with_app(|a| {
                let _ = a.tx.send(Request::Stop);
            });
        }
        CMD_SETTINGS => open_settings(hwnd),
        CMD_LOGS => {
            if let Some(dir) = with_app(|a| a.logs.clone()) {
                let _ = std::fs::create_dir_all(&dir);
                let path = wide(&dir.to_string_lossy());
                // SAFETY: opens our own log folder in Explorer.
                unsafe {
                    ShellExecuteW(Some(hwnd), w!("open"), PCWSTR(path.as_ptr()), None, None, SW_SHOWNORMAL);
                }
            }
        }
        CMD_QUIT => {
            // SAFETY: our own window; WM_DESTROY ends the loop.
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
        id if (CMD_MODE..CMD_MODE + MODES.len()).contains(&id) => choose_mode(hwnd, MODES[id - CMD_MODE].0),
        _ => {}
    }
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_APP_TRAY => {
            match (lparam.0 as u32) & 0xFFFF {
                WM_RBUTTONUP => show_menu(hwnd),
                WM_LBUTTONUP => on_command(hwnd, CMD_ASK),
                _ => {}
            }
            LRESULT(0)
        }
        WM_APP_UPDATE => {
            with_app(|a| {
                while let Ok(u) = a.updates.try_recv() {
                    a.on_update(u);
                }
            });
            LRESULT(0)
        }
        WM_APP_ASK => {
            if let Some(text) = dialogs::ASKED.with(|a| a.borrow_mut().take()) {
                with_app(|a| {
                    let _ = a.tx.send(Request::Ask(text));
                });
            }
            LRESULT(0)
        }
        WM_APP_SETTINGS => {
            if let Some(saved) = dialogs::SAVED.with(|s| s.borrow_mut().take()) {
                let wants_drive = saved.settings.requested_mode() == Mode::Drive;
                with_app(|a| {
                    if let Some((account, key)) = &saved.key
                        && let Err(e) = creds::write(account, key)
                    {
                        a.notice(&e);
                    }
                    let consent = a.settings.drive_consent;
                    a.settings = saved.settings;
                    a.settings.drive_consent = consent;
                    a.settings_window = None;
                    a.save();
                    a.apply();
                });
                if wants_drive {
                    choose_mode(hwnd, Mode::Drive); // asks for consent if it was never given
                }
            }
            LRESULT(0)
        }
        WM_HOTKEY if wparam.0 as i32 == HOTKEY_TALK => {
            with_app(App::start_talking);
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_TALK => {
            // SAFETY: reads the key state; the high bit is "down now".
            let down = unsafe { GetAsyncKeyState(VK_SPACE.0 as i32) < 0 && GetAsyncKeyState(VK_CONTROL.0 as i32) < 0 };
            if !down {
                // SAFETY: our own timer.
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_TALK);
                }
                with_app(|a| {
                    if a.mic.as_mut().is_some_and(mic::Mic::finish) {
                        a.talk_ended();
                    }
                });
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_OVERLAY => {
            with_app(|a| {
                if let Some(o) = &a.overlay {
                    o.tick();
                }
            });
            LRESULT(0)
        }
        mic::MM_WIM_DATA => {
            with_app(|a| {
                let Some(m) = a.mic.as_mut() else { return };
                let (pcm, finished) = m.on_data(lparam.0 as *mut WAVEHDR);
                if !pcm.is_empty() {
                    let _ = audio::level(&pcm);
                    let _ = a.tx.send(Request::Audio(pcm));
                }
                if finished {
                    a.talk_ended();
                }
            });
            LRESULT(0)
        }
        WM_COMMAND => {
            on_command(hwnd, wparam.0 & 0xFFFF);
            LRESULT(0)
        }
        WM_DESTROY => {
            let app = APP.with(|a| a.try_borrow_mut().ok().and_then(|mut a| a.take()));
            if let Some(mut app) = app {
                let _ = app.tx.send(Request::Quit);
                app.mic = None;
                if let Some(o) = &app.overlay {
                    o.hide();
                }
                app.tray(NIM_DELETE, None);
                // SAFETY: our own hot key and icon.
                unsafe {
                    if app.hotkey {
                        let _ = UnregisterHotKey(Some(hwnd), HOTKEY_TALK);
                    }
                    if let Some(icon) = app.icon.take() {
                        let _ = DestroyIcon(icon);
                    }
                }
            }
            // SAFETY: ends this thread's message loop.
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ if msg != 0 && msg == TASKBAR_CREATED.load(Ordering::Relaxed) => {
            with_app(|a| a.tray(NIM_ADD, None));
            LRESULT(0)
        }
        // SAFETY: default handling for everything else.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// The app: returns the process exit code.
pub fn run() -> i32 {
    match start() {
        Ok(code) => code,
        Err(e) => {
            message_box(HWND::default(), &e, Default::default());
            1
        }
    }
}

fn start() -> Result<i32, String> {
    let class = w!("VachakOSTray");
    // SAFETY: Win32 setup and the message loop of this thread.
    unsafe {
        // One app per desktop: a second start just ends.
        if FindWindowW(class, PCWSTR::null()).is_ok_and(|h| !h.is_invalid()) {
            return Ok(0);
        }
        // Before any window: every coordinate is a physical pixel.
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let instance = GetModuleHandleW(None).map_err(|e| e.to_string())?;
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            w!("VachakOS"),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance.into()),
            None,
        )
        .map_err(|e| format!("VachakOS could not start: {e}"))?;

        TASKBAR_CREATED.store(RegisterWindowMessageW(w!("TaskbarCreated")), Ordering::Relaxed);

        let scale = GetDpiForSystem() as f64 / 96.0;
        let font = make_font(scale, 12.0, false);
        let (config_dir, logs) = settings::data_dirs(|k| std::env::var(k).ok());
        let settings_path = config_dir.join("settings.json");
        let settings = Settings::load(&settings_path);

        // The worker thread and the two channels.
        let (tx, rx) = channel::<Request>();
        let (update_tx, updates) = channel::<Update>();
        let window = hwnd.0 as isize;

        let mut app = App {
            hwnd,
            scale,
            font,
            settings,
            settings_path,
            logs,
            tx,
            updates,
            overlay: overlay::Overlay::new(scale).ok(),
            ask: None,
            settings_window: None,
            mic: None,
            status: status::READY.into(),
            sharing: false,
            icon: dot_icon(GREY),
            hotkey: false,
        };
        app.ask = dialogs::create_ask(hwnd, scale, font);
        app.tray(NIM_ADD, None);
        app.hotkey = RegisterHotKey(Some(hwnd), HOTKEY_TALK, MOD_CONTROL | MOD_NOREPEAT, VK_SPACE.0 as u32).is_ok();
        SetTimer(Some(hwnd), TIMER_OVERLAY, 500, None);

        let (plan, _) = app.plan();
        let session = std::thread::Builder::new()
            .name("vachakos-session".into())
            .spawn(move || {
                let emit = Rc::new(move |u: Update| {
                    if update_tx.send(u).is_ok() {
                        // SAFETY: posting to the app window; fails harmlessly once it is gone.
                        let _ = PostMessageW(Some(HWND(window as *mut _)), WM_APP_UPDATE, WPARAM(0), LPARAM(0));
                    }
                });
                Worker::new(platform::WinPlatform::default(), rx, emit, plan).run();
            })
            .map_err(|e| format!("VachakOS could not start its session thread: {e}"))?;

        let first_run = !app.settings.onboarded;
        if !app.hotkey {
            app.notice(
                "Ctrl+Space is used by another program, so push to talk is off. You can still type: click this icon.",
            );
        } else if !first_run {
            app.notice("VachakOS is ready. Hold Ctrl+Space and talk, or click this icon to type.");
        }
        APP.with(|a| *a.borrow_mut() = Some(app));
        if first_run {
            open_settings(hwnd);
        }

        let mut msg = MSG::default();
        // 0 is WM_QUIT and -1 an error: both end the loop (never spin on -1).
        while pumped(GetMessageW(&mut msg, None, 0, 0).0) == Pumped::Message {
            // Tab, Enter and Esc in the request box and in Settings.
            let dialogs: [Option<HWND>; 2] = with_app(|a| [a.ask, a.settings_window]).unwrap_or_default();
            let handled = dialogs
                .into_iter()
                .flatten()
                .any(|d| IsWindow(Some(d)).as_bool() && IsDialogMessageW(d, &msg).as_bool());
            if !handled {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        // Let the session let go of anything it holds and close the brain
        // before the process ends; never wait long on a stuck thread.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
        while !session.is_finished() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        Ok(msg.wParam.0 as i32)
    }
}
