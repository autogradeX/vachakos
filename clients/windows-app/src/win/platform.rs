//! The worker's OS seams on Windows: the real capture, UI Automation and
//! input backends of `vachakos-windows`, the low-level hooks for Esc twice,
//! the WebSocket to the brain, and a message box for confirmations.

use std::time::Duration;

use vachakos_client_core::protocol::Mode;
use vachakos_client_core::session::ConfirmHandler;
use vachakos_client_core::transport::WsTransport;
use vachakos_windows::win as os;
use windows::Win32::UI::WindowsAndMessaging::{
    IDYES, MB_DEFBUTTON2, MB_ICONWARNING, MB_SETFOREGROUND, MB_TOPMOST, MB_YESNO, MessageBoxW,
};
use windows::core::PCWSTR;

use super::wide;
use crate::worker::{Parts, Platform};

#[derive(Default)]
pub struct WinPlatform {
    ready: bool,
}

impl Platform for WinPlatform {
    type Transport = WsTransport;

    fn parts(&mut self, private: Option<&str>, mode: Mode) -> Result<Parts, String> {
        if !self.ready {
            os::init()?;
            self.ready = true;
        }
        let target = match private {
            Some(name) => Some(
                os::find_target(name)
                    .map_err(|e| format!("Private mode: {e}. Open {name} first, or clear the app name in Settings."))?,
            ),
            None => None,
        };
        let backends = os::backends(target, mode == Mode::Background)?;
        let monitor = os::monitor::Monitor::start()?;
        Ok(Parts {
            backends,
            target,
            monitor: Box::new(move || monitor.drain()),
        })
    }

    fn connect(&mut self, url: &str) -> Result<WsTransport, String> {
        WsTransport::connect(url, Duration::from_secs(5))
    }

    fn confirm(&mut self) -> ConfirmHandler {
        Box::new(|request| {
            let text = wide(&format!(
                "{}\n\nAllow this? Choose No if you are not sure.",
                request.summary.trim()
            ));
            let title = wide("VachakOS asks before it acts");
            // SAFETY: both strings outlive the call. No is the default button.
            let answer = unsafe {
                MessageBoxW(
                    None,
                    PCWSTR(text.as_ptr()),
                    PCWSTR(title.as_ptr()),
                    MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2 | MB_TOPMOST | MB_SETFOREGROUND,
                )
            };
            answer == IDYES
        })
    }

    fn client_name(&self) -> &'static str {
        vachakos_windows::CLIENT_NAME
    }
}
