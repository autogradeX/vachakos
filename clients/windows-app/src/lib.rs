//! VachakOS tray app for Windows.
//!
//! The headless client (`vachakos-windows`) runs one request from a
//! terminal. This app is what a person uses: an icon in the notification
//! area, push to talk (hold Ctrl+Space), a box to type a request, Settings
//! with the model and its key, the on-screen companion that shows where the
//! agent acts, a question before anything risky, and the brain started and
//! stopped with the app.
//!
//! - [`settings`]: what is remembered, and the rules around it (pure).
//! - [`brain`]: finding and starting the bundled Python brain.
//! - [`worker`]: the session thread, OS-neutral and tested with fakes.
//! - [`audio`]: the push-to-talk format.
//! - `win`: the Win32 parts (tray, windows, microphone, Credential Manager),
//!   compiled on Windows only.

pub mod audio;
pub mod brain;
pub mod settings;
pub mod worker;

#[cfg(windows)]
pub mod win;

/// The binary's entry: the app on Windows, a plain sentence anywhere else.
pub fn main() -> i32 {
    #[cfg(windows)]
    {
        win::run()
    }
    #[cfg(not(windows))]
    {
        eprintln!("The VachakOS tray app runs on Windows only.");
        2
    }
}
