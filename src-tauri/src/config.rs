use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager};

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Direction {
    /// Japanese meeting: transcribe in Japanese only
    Ja,
    /// English meeting: transcribe in English + translate to Japanese
    EnJa,
}

/// What to export automatically when capture stops
#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AutoExport {
    #[default]
    Off,
    Transcript,
    Summary,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Config {
    pub direction: Direction,
    pub ollama_model: Option<String>,
    pub mic_enabled: bool,
    pub system_enabled: bool,
    pub auto_export: AutoExport,
    /// Caption text size in percent
    pub text_size: u32,
    /// Opacity of the caption bar's background in percent
    pub bar_opacity: u32,
    /// Show the English transcript above its translation
    pub show_original: bool,
    /// Shrink the caption bar to one line while nobody is speaking
    pub shrink_when_idle: bool,
    /// Show captions while an utterance is still being spoken. Turning it off
    /// leaves one inference per utterance.
    pub live_partials: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            direction: Direction::Ja,
            ollama_model: None,
            mic_enabled: true,
            system_enabled: true,
            auto_export: AutoExport::Off,
            text_size: 100,
            bar_opacity: 90,
            show_original: true,
            shrink_when_idle: true,
            live_partials: true,
        }
    }
}

impl Config {
    /// The settings the running pipelines depend on
    pub fn capture_settings(&self) -> (Direction, bool, bool) {
        (self.direction, self.mic_enabled, self.system_enabled)
    }

    /// Language code passed to whisper
    pub fn whisper_language(&self) -> &'static str {
        match self.direction {
            Direction::Ja => "ja",
            Direction::EnJa => "en",
        }
    }
}

fn config_path(app: &AppHandle) -> Result<std::path::PathBuf, String> {
    let dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(dir.join("config.json"))
}

pub fn load(app: &AppHandle) -> Config {
    config_path(app)
        .ok()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save(app: &AppHandle, config: &Config) -> Result<(), String> {
    let path = config_path(app)?;
    let json = serde_json::to_string_pretty(config).map_err(|e| e.to_string())?;
    std::fs::write(path, json).map_err(|e| e.to_string())
}
