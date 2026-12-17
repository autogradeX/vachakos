# VachakOS for Windows: the tray app

`VachakOS.exe` is what a person uses on Windows. It sits in the notification
area (next to the clock), starts the brain by itself, and stops it when you
quit. The command-line client (`vachakos-windows`, `../windows`) is still
there for scripts; both share the same capture, UI Automation and input
backends and the same safety rules.

## What you get

| | |
|---|---|
| Push to talk | Hold **Ctrl+Space** and talk; let go and VachakOS starts. The tray dot turns green while it hears you. |
| Type instead | Click the tray dot, type the request, press Enter. |
| The companion | A caption at the bottom of the screen says what VachakOS is doing and shows its reply; a ring shows where it is about to act. It never takes clicks and is left out of the frames the model sees. |
| Four modes | Tray menu > Mode: **Dry run** (the default: shows the plan, touches nothing), **Background** (works inside one app, your pointer stays put), **Drive** (your mouse and keyboard, after you agree once), **Guide** (explains and points, never acts). |
| It asks first | Before sending, deleting, paying or entering a password, a Yes/No box appears. No is the default. |
| Stop | **Esc twice** stops everything at once. So does Stop in the tray menu. |
| Any model | Settings: OpenRouter, OpenAI, Anthropic, Gemini, DeepSeek, a local Ollama model, or the scripted Demo model (no key, no network). |
| Keys | Saved in Windows Credential Manager (`VachakOS/<NAME>`), handed to the brain in its environment only. Never in a file, a log or the settings. |
| Private mode | Settings > "Only this app": name a program (for example `notepad`) and only its windows are captured and read. |

Nothing is captured between requests: a session opens when you ask and closes
20 seconds after the task ends. While it is open, Windows draws its yellow
border around what is shared.

## First start

The first start opens the Welcome window: pick a model, paste its key, pick a
mode, Save. With the Demo model you can look around without a key; it only
ever shows a plan. Settings are in `%APPDATA%\VachakOS\settings.json`, the
brain's log in `%LOCALAPPDATA%\VachakOS\brain.log` (tray menu > Open the log
folder).

## Build and test

```
make test-windows      # settings, brain launcher and session worker, on any OS
make check-windows     # the Win32 code type-checks for x86_64-pc-windows-msvc
```

On Windows:

```powershell
cargo run --manifest-path clients/Cargo.toml -p vachakos-windows-app
```

From a checkout the app finds the brain in `.venv` at the repository root
(`python -m venv .venv; .venv\Scripts\pip install -e .`), or in the Python
named by `VACHAKOS_PYTHON`. The installer (`../windows/packaging`) ships a
standalone Python with the brain next to `VachakOS.exe`.

## How it is built

| Module | What it does | Tested |
|---|---|---|
| `settings.rs` | what is remembered; which mode a session really gets (Demo never acts, Drive needs consent, Background needs an app); which keys go to the brain; the disclosure text | any OS |
| `brain.rs` | finds the Python, builds the `serve` command, starts it without a console window, waits until it listens, explains a failure in one sentence, redacts keys from anything shown | any OS |
| `worker.rs` | the session thread: opens a session on the first request, streams push-to-talk audio, runs commands through the shared client core, asks before risky actions, closes when idle | any OS, with fake backends, an in-memory socket, and the real brain with the Demo model |
| `win/mod.rs` | the tray icon and menu, Ctrl+Space, the message loop | type-checked |
| `win/dialogs.rs` | the request box and Settings | type-checked |
| `win/overlay.rs` | the companion (layered, click-through, excluded from capture) | type-checked |
| `win/mic.rs` | the microphone (waveIn, PCM16 24 kHz mono) | type-checked |
| `win/creds.rs` | keys in Credential Manager | type-checked |
| `win/platform.rs` | the real backends of `vachakos-windows` for the worker | type-checked |

## What has not run on real Windows yet

Everything under `src/win/` was written and type-checked from Linux
(`cargo clippy --target x86_64-pc-windows-msvc`, warnings denied). It has
not been run on a Windows desktop. The first run there is the real test of
the tray icon, the windows' layout, the microphone, the overlay and Drive
mode (which the command-line client still refuses for the same reason).
The `rust-windows` CI job builds, links and tests the crate on
`windows-latest`. Please report what you find.

Not built yet, compared with the macOS app: spoken replies, Live mode,
drawing in Guide mode (the brain's `ink.draw`), saved routines, the history
view, a custom talk shortcut, start at sign-in, and an update check.
