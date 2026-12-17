//! What the app remembers between runs, and the pure rules around it: which
//! providers it offers, which mode a session really gets, which keys the
//! brain is handed. Keys themselves are never in this file: they live in
//! Windows Credential Manager (`win::creds`).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use vachakos_client_core::protocol::{DEFAULT_BRAIN_URL, Mode};

/// A model provider the app offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Provider {
    /// Shown in Settings and stored in the settings file.
    pub name: &'static str,
    /// The brain's `vendor:model` prefix.
    pub vendor: &'static str,
    /// Credential Manager entry and the environment variable the brain reads.
    pub key_account: Option<&'static str>,
    pub default_model: &'static str,
    /// Where to get a key, in plain words.
    pub key_hint: &'static str,
}

impl Provider {
    /// Replays a fixed script without looking at the screen: dry run only.
    pub fn scripted(&self) -> bool {
        self.vendor == "fake"
    }
}

pub const PROVIDERS: [Provider; 7] = [
    Provider {
        name: "OpenRouter",
        vendor: "openrouter",
        key_account: Some("OPENROUTER_API_KEY"),
        default_model: "google/gemini-3.1-flash-lite",
        key_hint: "One key for many models: openrouter.ai/keys",
    },
    Provider {
        name: "OpenAI",
        vendor: "openai",
        key_account: Some("OPENAI_API_KEY"),
        default_model: "gpt-6-luna",
        key_hint: "platform.openai.com/api-keys",
    },
    Provider {
        name: "Anthropic",
        vendor: "anthropic",
        key_account: Some("ANTHROPIC_API_KEY"),
        default_model: "claude-haiku-5-5",
        key_hint: "console.anthropic.com/settings/keys",
    },
    Provider {
        name: "Gemini",
        vendor: "gemini",
        key_account: Some("GEMINI_API_KEY"),
        default_model: "gemini-3.1-flash-lite",
        key_hint: "aistudio.google.com/apikey",
    },
    Provider {
        name: "DeepSeek",
        vendor: "deepseek",
        key_account: Some("DEEPSEEK_API_KEY"),
        default_model: "deepseek-flash",
        key_hint: "platform.deepseek.com/api_keys",
    },
    Provider {
        name: "Local",
        vendor: "ollama",
        key_account: None,
        default_model: "qwen2.5vl:7b",
        key_hint: "Runs on this PC with Ollama, no key needed",
    },
    Provider {
        name: "Demo",
        vendor: "fake",
        key_account: None,
        default_model: "demo",
        key_hint: "A scripted model for a first look: no key, no network",
    },
];

/// The provider with this name; the Demo model for anything unknown, so a
/// damaged settings file can never select a paid model by accident.
pub fn provider(name: &str) -> &'static Provider {
    PROVIDERS
        .iter()
        .find(|p| p.name.eq_ignore_ascii_case(name.trim()))
        .unwrap_or(&PROVIDERS[PROVIDERS.len() - 1])
}

/// "OpenRouter" + "" -> "openrouter:google/gemini-3.1-flash-lite".
pub fn spec(provider_name: &str, model: &str) -> String {
    let p = provider(provider_name);
    let m = model.trim();
    format!("{}:{}", p.vendor, if m.is_empty() { p.default_model } else { m })
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub provider: String,
    /// "" = the provider's default model.
    pub model: String,
    /// dry-run, background, drive or guide.
    pub mode: String,
    /// Private mode: the executable name of the one app to share ("" = full screen).
    pub private_app: String,
    pub brain_url: String,
    /// The user read and accepted what Drive mode does.
    pub drive_consent: bool,
    /// The first-run window was completed.
    pub onboarded: bool,
    /// ISO 639-1 code for speech-to-text, "" = detect.
    pub voice_language: String,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            provider: "Demo".into(),
            model: String::new(),
            mode: Mode::DryRun.as_str().into(),
            private_app: String::new(),
            brain_url: DEFAULT_BRAIN_URL.into(),
            drive_consent: false,
            onboarded: false,
            voice_language: String::new(),
        }
    }
}

/// Speech-to-text languages offered in Settings (code, English name).
pub const LANGUAGES: [(&str, &str); 12] = [
    ("", "Detect automatically"),
    ("en", "English"),
    ("es", "Spanish"),
    ("fr", "French"),
    ("de", "German"),
    ("pt", "Portuguese"),
    ("ar", "Arabic"),
    ("hi", "Hindi"),
    ("zh", "Chinese"),
    ("ja", "Japanese"),
    ("ko", "Korean"),
    ("ru", "Russian"),
];

impl Settings {
    pub fn load(path: &Path) -> Settings {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("settings folder: {e}"))?;
        }
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        // Write then rename, so a crash never leaves half a file.
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, text).map_err(|e| format!("settings: {e}"))?;
        std::fs::rename(&tmp, path).map_err(|e| format!("settings: {e}"))
    }

    pub fn requested_mode(&self) -> Mode {
        Mode::parse(&self.mode).unwrap_or(Mode::DryRun)
    }

    pub fn private(&self) -> Option<String> {
        let name = self.private_app.trim().trim_end_matches(".exe").trim();
        (!name.is_empty()).then(|| name.to_string())
    }

    /// The mode a session really gets, and one plain sentence when it is not
    /// the one asked for. The Demo model is always a dry run (its script
    /// would click blindly) or Guide; Drive needs consent; Background needs
    /// one app to work in.
    pub fn effective_mode(&self) -> (Mode, Option<&'static str>) {
        let asked = self.requested_mode();
        if provider(&self.provider).scripted() {
            return match asked {
                Mode::Guide => (Mode::Guide, None),
                Mode::DryRun => (Mode::DryRun, None),
                _ => (
                    Mode::DryRun,
                    Some("The Demo model only shows a plan. Pick a real model in Settings to act."),
                ),
            };
        }
        match asked {
            Mode::Drive if !self.drive_consent => (
                Mode::DryRun,
                Some("Drive mode needs your consent first. Choose it again from the tray menu."),
            ),
            Mode::Background if self.private().is_none() => (
                Mode::DryRun,
                Some("Background mode works inside one app. Name the app in Settings first."),
            ),
            m => (m, None),
        }
    }

    /// Extra `serve` arguments for the voice language. Only known codes
    /// pass, so a stored value can never inject another flag.
    pub fn voice_arguments(&self) -> Vec<String> {
        match LANGUAGES
            .iter()
            .find(|(c, _)| !c.is_empty() && *c == self.voice_language)
        {
            Some((code, _)) => vec!["--stt-language".into(), (*code).into()],
            None => Vec::new(),
        }
    }
}

/// The key entries handed to the brain the app starts: the selected
/// provider's key and the OpenAI key (the brain uses it for push-to-talk
/// speech-to-text and the safety checker). Other saved keys stay in
/// Credential Manager.
pub fn brain_key_accounts(provider_name: &str) -> Vec<&'static str> {
    let mut out = Vec::new();
    for a in [provider(provider_name).key_account, Some("OPENAI_API_KEY")]
        .into_iter()
        .flatten()
    {
        if !out.contains(&a) {
            out.push(a);
        }
    }
    out
}

/// True when the selected provider cannot do real work as it stands.
pub fn needs_real_model(provider_name: &str, key_saved: impl Fn(&str) -> bool) -> bool {
    let p = provider(provider_name);
    p.scripted() || p.key_account.is_some_and(|a| !key_saved(a))
}

/// `%APPDATA%\VachakOS` (settings) and `%LOCALAPPDATA%\VachakOS` (logs).
/// `env` is injected for tests.
pub fn data_dirs(env: impl Fn(&str) -> Option<String>) -> (PathBuf, PathBuf) {
    let home = || env("USERPROFILE").or_else(|| env("HOME")).unwrap_or_else(|| ".".into());
    let roaming = env("APPDATA").map_or_else(|| PathBuf::from(home()).join(".vachakos"), PathBuf::from);
    let local = env("LOCALAPPDATA").map_or_else(|| PathBuf::from(home()).join(".vachakos"), PathBuf::from);
    (roaming.join("VachakOS"), local.join("VachakOS"))
}

/// Plain words shown before the first frame and in Settings: what is shared,
/// with whom, and how to stop.
pub fn disclosure(s: &Settings) -> String {
    let p = provider(&s.provider);
    let what = match s.private() {
        Some(app) => format!("only the windows of {app}"),
        None => "your whole primary screen".to_string(),
    };
    let whom = if p.scripted() {
        "nobody (the Demo model runs on this PC)".to_string()
    } else if p.key_account.is_none() {
        "a model running on this PC".to_string()
    } else {
        format!("{} (the model you picked)", p.name)
    };
    format!(
        "While a request runs, VachakOS sends {what} to {whom}. Your voice is sent only while you hold \
         Ctrl+Space. Windows draws a yellow border around what is shared. Press Esc twice to stop everything."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn specs_and_unknown_providers() {
        assert_eq!(spec("OpenRouter", ""), "openrouter:google/gemini-3.1-flash-lite");
        assert_eq!(spec("openai", " gpt-x "), "openai:gpt-x");
        assert_eq!(provider("nonsense").name, "Demo", "unknown never selects a paid model");
    }

    #[test]
    fn the_mode_a_session_really_gets() {
        let mut s = Settings {
            mode: "drive".into(),
            ..Default::default()
        };
        assert_eq!(s.effective_mode().0, Mode::DryRun, "Demo never acts");
        s.provider = "OpenAI".into();
        assert_eq!(s.effective_mode().0, Mode::DryRun, "drive without consent");
        assert!(s.effective_mode().1.is_some());
        s.drive_consent = true;
        assert_eq!(s.effective_mode(), (Mode::Drive, None));
        s.mode = "background".into();
        assert_eq!(s.effective_mode().0, Mode::DryRun, "background without an app");
        s.private_app = " Notepad.exe ".into();
        assert_eq!(s.private().as_deref(), Some("Notepad"));
        assert_eq!(s.effective_mode(), (Mode::Background, None));
        s.mode = "garbage".into();
        assert_eq!(s.effective_mode(), (Mode::DryRun, None));
        s.mode = "guide".into();
        s.provider = "Demo".into();
        assert_eq!(s.effective_mode(), (Mode::Guide, None));
    }

    #[test]
    fn only_the_needed_keys_go_to_the_brain() {
        assert_eq!(brain_key_accounts("Anthropic"), ["ANTHROPIC_API_KEY", "OPENAI_API_KEY"]);
        assert_eq!(brain_key_accounts("OpenAI"), ["OPENAI_API_KEY"]);
        assert_eq!(brain_key_accounts("Demo"), ["OPENAI_API_KEY"]);
        assert!(needs_real_model("Demo", |_| true));
        assert!(needs_real_model("OpenAI", |_| false));
        assert!(!needs_real_model("OpenAI", |_| true));
        assert!(!needs_real_model("Local", |_| false));
    }

    #[test]
    fn settings_round_trip_and_survive_damage() {
        let dir = std::env::temp_dir().join(format!("vachakos-settings-{}", std::process::id()));
        let path = dir.join("settings.json");
        let s = Settings {
            provider: "Gemini".into(),
            onboarded: true,
            ..Default::default()
        };
        s.save(&path).unwrap();
        assert_eq!(Settings::load(&path), s);
        std::fs::write(&path, "{ not json").unwrap();
        assert_eq!(Settings::load(&path), Settings::default());
        std::fs::write(&path, r#"{"provider":"OpenAI"}"#).unwrap();
        assert_eq!(Settings::load(&path).provider, "OpenAI", "missing fields take defaults");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn voice_language_never_injects_a_flag() {
        let mut s = Settings {
            voice_language: "--provider".into(),
            ..Default::default()
        };
        assert!(s.voice_arguments().is_empty());
        s.voice_language = "hi".into();
        assert_eq!(s.voice_arguments(), ["--stt-language", "hi"]);
    }

    #[test]
    fn the_disclosure_names_what_and_whom() {
        let mut s = Settings::default();
        assert!(disclosure(&s).contains("whole primary screen"));
        assert!(disclosure(&s).contains("nobody"));
        s.provider = "Anthropic".into();
        s.private_app = "notepad".into();
        let d = disclosure(&s);
        assert!(d.contains("only the windows of notepad") && d.contains("Anthropic") && d.contains("Esc twice"));
    }

    #[test]
    fn data_dirs_follow_the_windows_folders() {
        let (roaming, local) = data_dirs(|k| match k {
            "APPDATA" => Some("R".into()),
            "LOCALAPPDATA" => Some("L".into()),
            _ => None,
        });
        assert_eq!(roaming, PathBuf::from("R").join("VachakOS"));
        assert_eq!(local, PathBuf::from("L").join("VachakOS"));
    }
}
