//! Starting the local brain from the app: which Python, which arguments,
//! which keys, and what to tell the user when it fails.
//!
//! The brain is the Python server shipped inside the installer
//! (`<install>\brain\python\python.exe`). The app starts it on loopback,
//! hands it the keys in its environment only (never arguments, files or the
//! WebSocket), keeps its stdin open, and the brain exits when that closes: a
//! crashed app never leaves a brain with keys behind.

use std::collections::BTreeMap;
use std::fs::File;
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use vachakos_client_core::transport::loopback_addr;

#[derive(Debug, Clone, PartialEq)]
pub struct Launch {
    pub program: PathBuf,
    pub args: Vec<String>,
    /// The brain shipped inside the installer (run isolated from any other Python).
    pub bundled: bool,
}

pub const NOT_INSTALLED: &str = "VachakOS could not find its brain. Install VachakOS again, or set VACHAKOS_PYTHON to a \
                                 Python that has the brain installed.";

/// Pick the Python: the one bundled next to the app (`<install>\brain\python`,
/// the app is in `<install>\bin`), then `VACHAKOS_PYTHON`, then a `.venv` in
/// a source checkout above the app. `exists` is injected for tests.
pub fn launch(
    exe_dir: &Path,
    env_python: Option<&str>,
    host: &str,
    port: u16,
    provider_spec: &str,
    extra: &[String],
    exists: impl Fn(&Path) -> bool,
) -> Result<Launch, String> {
    let mut serve: Vec<String> = ["-m", "vachakos.cli", "serve", "--host", host, "--port"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    serve.extend([port.to_string(), "--provider".into(), provider_spec.into()]);
    serve.extend(extra.iter().cloned());

    let python = |root: &Path| root.join("brain").join("python").join("python.exe");
    for root in [exe_dir.parent(), Some(exe_dir)].into_iter().flatten() {
        let bundled = python(root);
        if exists(&bundled) {
            // -I: no PYTHON* variables, user site-packages or current folder
            // on the path. -B: never write bytecode into Program Files.
            // -u: an unbuffered log.
            let mut args: Vec<String> = ["-I", "-B", "-u"].iter().map(|s| s.to_string()).collect();
            args.extend(serve);
            return Ok(Launch {
                program: bundled,
                args,
                bundled: true,
            });
        }
    }
    if let Some(p) = env_python.map(str::trim).filter(|p| !p.is_empty()) {
        let mut args = vec!["-u".to_string()];
        args.extend(serve);
        return Ok(Launch {
            program: PathBuf::from(p),
            args,
            bundled: false,
        });
    }
    // A source checkout: clients\target\<profile>\app.exe -> <root>\.venv.
    for root in exe_dir.ancestors().skip(1).take(5) {
        for venv in [
            root.join(".venv").join("Scripts").join("python.exe"),
            root.join(".venv").join("bin").join("python"),
        ] {
            if exists(&root.join("pyproject.toml")) && exists(&venv) {
                let mut args = vec!["-u".to_string()];
                args.extend(serve);
                return Ok(Launch {
                    program: venv,
                    args,
                    bundled: false,
                });
            }
        }
    }
    Err(NOT_INSTALLED.into())
}

/// Environment additions for the brain: the keys (empty ones left out), the
/// key names (never values) so the brain can say where its key came from,
/// and the exit-with-app switch.
pub fn child_env(keys: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut env: BTreeMap<String, String> = keys
        .iter()
        .filter(|(_, v)| !v.trim().is_empty())
        .map(|(k, v)| (k.clone(), v.trim().to_string()))
        .collect();
    let names: Vec<&str> = env.keys().map(String::as_str).collect();
    env.insert("VACHAKOS_APP_KEYS".into(), names.join(","));
    env.insert("VACHAKOS_EXIT_WITH_APP".into(), "1".into());
    env.insert("PYTHONUNBUFFERED".into(), "1".into());
    env
}

/// What decides whether a running brain must be restarted: the provider
/// spec, the extra arguments and the keys. Never persisted or logged.
pub fn fingerprint(spec: &str, extra: &[String], keys: &BTreeMap<String, String>) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    spec.hash(&mut h);
    extra.hash(&mut h);
    for (k, v) in keys.iter().filter(|(_, v)| !v.trim().is_empty()) {
        k.hash(&mut h);
        v.trim().hash(&mut h);
    }
    h.finish()
}

/// Scrub key values and common token shapes from text shown in the UI.
pub fn redact(text: &str, secrets: &[&str]) -> String {
    let mut t = text.to_string();
    for s in secrets.iter().filter(|s| s.len() >= 8) {
        t = t.replace(s, "[redacted]");
    }
    let mut out = String::with_capacity(t.len());
    for word in t.split_inclusive(char::is_whitespace) {
        let w = word.trim_end();
        let tail = &word[w.len()..];
        let looks_secret = (w.starts_with("sk-") && w.len() >= 11)
            || (w.starts_with("AIza") && w.len() >= 34)
            || (w.len() >= 40 && w.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)));
        out.push_str(if looks_secret { "[redacted]" } else { w });
        out.push_str(tail);
    }
    out
}

/// One plain sentence from the tail of the brain's log.
pub fn explain(log_tail: &str, port: u16, bundled: bool, log_path: &Path) -> String {
    let t = log_tail;
    let has = |needle: &str| t.contains(needle);
    if has("No module named") || has("ModuleNotFoundError") {
        return if bundled {
            "VachakOS's built-in brain is damaged. Install VachakOS again.".into()
        } else {
            "The brain's Python setup is incomplete. In the VachakOS folder, run: pip install -e .".into()
        };
    }
    if has("already in use") || has("10048") || has("Only one usage of each socket address") {
        return format!("Port {port} is taken by another program. Close it, or change the brain address in Settings.");
    }
    if has("requires a different Python") || has("SyntaxError") {
        return "The brain needs Python 3.11 or newer.".into();
    }
    match t.lines().map(str::trim).rfind(|l| !l.is_empty()) {
        Some(last) => format!("The brain stopped: {}", last.chars().take(160).collect::<String>()),
        None => format!("The brain did not start. See {}", log_path.display()),
    }
}

/// The last `max` bytes of a log file, as text.
pub fn tail(path: &Path, max: usize) -> String {
    let bytes = std::fs::read(path).unwrap_or_default();
    let start = bytes.len().saturating_sub(max);
    String::from_utf8_lossy(&bytes[start..]).into_owned()
}

/// Is something accepting connections on the brain's address?
pub fn listening(addr: SocketAddr) -> bool {
    TcpStream::connect_timeout(&addr, Duration::from_millis(300)).is_ok()
}

/// A brain the app started. Dropping it closes the brain's stdin (it exits
/// by itself) and then makes sure it is gone.
pub struct Brain {
    child: Child,
    pub fingerprint: u64,
    pub bundled: bool,
    pub log: PathBuf,
}

impl Brain {
    /// Start the brain and wait until it listens (or explain why it does not).
    pub fn start(
        launch: &Launch,
        env: &BTreeMap<String, String>,
        log: &Path,
        addr: SocketAddr,
        fingerprint: u64,
        wait: Duration,
    ) -> Result<Brain, String> {
        if let Some(dir) = log.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("log folder: {e}"))?;
        }
        let out = File::create(log).map_err(|e| format!("brain log: {e}"))?;
        let err = out.try_clone().map_err(|e| format!("brain log: {e}"))?;
        let mut cmd = Command::new(&launch.program);
        cmd.args(&launch.args)
            .envs(env)
            .stdin(Stdio::piped())
            .stdout(out)
            .stderr(err);
        if let Some(dir) = launch.program.parent() {
            cmd.current_dir(dir);
        }
        no_console(&mut cmd);
        let child = cmd
            .spawn()
            .map_err(|e| format!("could not start the brain ({}): {e}", launch.program.display()))?;
        let mut brain = Brain {
            child,
            fingerprint,
            bundled: launch.bundled,
            log: log.to_path_buf(),
        };
        let deadline = Instant::now() + wait;
        loop {
            if listening(addr) {
                return Ok(brain);
            }
            let exited = matches!(brain.child.try_wait(), Ok(Some(_)));
            if exited || Instant::now() >= deadline {
                let why = explain(&tail(log, 4000), addr.port(), launch.bundled, log);
                return Err(if exited {
                    why
                } else {
                    format!("The brain took too long to start. {why}")
                });
            }
            std::thread::sleep(Duration::from_millis(150));
        }
    }

    pub fn running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }
}

impl Drop for Brain {
    fn drop(&mut self) {
        drop(self.child.stdin.take()); // the brain exits when its stdin closes
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if !matches!(self.child.try_wait(), Ok(None)) {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// No console window flashing up behind a tray app.
#[cfg(windows)]
fn no_console(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn no_console(_: &mut Command) {}

/// Host and port when the brain URL points at this PC: the only case the app
/// starts a brain (and the only one the client connects to).
pub fn local_endpoint(url: &str) -> Result<SocketAddr, String> {
    loopback_addr(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn the_bundled_python_wins_and_runs_isolated() {
        let install = Path::new("C:/Program Files/VachakOS");
        let bundled = install.join("brain").join("python").join("python.exe");
        let l = launch(
            &install.join("bin"),
            Some("C:/other/python.exe"),
            "127.0.0.1",
            8765,
            "openai:gpt-6-luna",
            &["--stt-language".into(), "hi".into()],
            |p| p == bundled,
        )
        .unwrap();
        assert!(l.bundled);
        assert_eq!(l.program, bundled);
        assert_eq!(&l.args[..3], ["-I", "-B", "-u"]);
        assert!(l.args.ends_with(&[
            "--provider".to_string(),
            "openai:gpt-6-luna".to_string(),
            "--stt-language".to_string(),
            "hi".to_string()
        ]));
        assert!(l.args.windows(2).any(|w| w == ["--host", "127.0.0.1"]));
    }

    #[test]
    fn then_the_named_python_then_a_checkout_then_nothing() {
        let dir = Path::new("/repo/clients/target/debug");
        let l = launch(
            dir,
            Some(" /usr/bin/python3 "),
            "127.0.0.1",
            1,
            "fake:demo",
            &[],
            |_| false,
        )
        .unwrap();
        assert_eq!((l.program.as_path(), l.bundled), (Path::new("/usr/bin/python3"), false));
        let venv = Path::new("/repo/.venv/bin/python");
        let l = launch(dir, None, "127.0.0.1", 1, "fake:demo", &[], |p| {
            p == venv || p == Path::new("/repo/pyproject.toml")
        })
        .unwrap();
        assert_eq!(l.program, venv);
        assert_eq!(
            launch(dir, None, "127.0.0.1", 1, "fake:demo", &[], |_| false).unwrap_err(),
            NOT_INSTALLED
        );
    }

    #[test]
    fn keys_go_in_the_environment_by_name_and_empty_ones_stay_out() {
        let env = child_env(&keys(&[("OPENAI_API_KEY", " sk-abc "), ("GEMINI_API_KEY", "  ")]));
        assert_eq!(env["OPENAI_API_KEY"], "sk-abc");
        assert!(!env.contains_key("GEMINI_API_KEY"));
        assert_eq!(env["VACHAKOS_APP_KEYS"], "OPENAI_API_KEY");
        assert_eq!(env["VACHAKOS_EXIT_WITH_APP"], "1");
    }

    #[test]
    fn a_changed_key_or_model_changes_the_fingerprint() {
        let a = fingerprint("openai:x", &[], &keys(&[("OPENAI_API_KEY", "one")]));
        assert_eq!(
            a,
            fingerprint("openai:x", &[], &keys(&[("OPENAI_API_KEY", "one"), ("B", "")]))
        );
        assert_ne!(a, fingerprint("openai:x", &[], &keys(&[("OPENAI_API_KEY", "two")])));
        assert_ne!(a, fingerprint("openai:y", &[], &keys(&[("OPENAI_API_KEY", "one")])));
    }

    #[test]
    fn secrets_never_reach_the_ui() {
        let r = redact(
            "401 for key sk-abcdefgh12345 and mysecretvalue1 again\nAIzaSyA1234567890123456789012345678901",
            &["mysecretvalue1"],
        );
        assert!(!r.contains("sk-abcdefgh12345") && !r.contains("mysecretvalue1") && !r.contains("AIza"));
        assert!(r.contains("401 for key") && r.contains('\n'));
    }

    #[test]
    fn failures_are_explained_in_plain_words() {
        let log = Path::new("brain.log");
        assert!(
            explain("ModuleNotFoundError: No module named 'x'", 8765, true, log).contains("Install VachakOS again")
        );
        assert!(explain("OSError: [WinError 10048] Only one usage", 8765, false, log).contains("Port 8765 is taken"));
        assert!(explain("boom\nlast line\n\n", 8765, false, log).ends_with("last line"));
        assert!(explain("", 8765, false, log).contains("brain.log"));
    }

    #[test]
    fn only_a_loopback_brain_is_local() {
        assert_eq!(local_endpoint("ws://127.0.0.1:8765/v1/session").unwrap().port(), 8765);
        assert!(local_endpoint("ws://example.com:8765/v1/session").is_err());
    }
}
