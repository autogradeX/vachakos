// No console window behind the tray app.
#![cfg_attr(windows, windows_subsystem = "windows")]

fn main() {
    std::process::exit(vachakos_windows_app::main());
}
