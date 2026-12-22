use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub const DEFAULT_FONT_SIZE: f32 = 16.0;
pub const MIN_FONT_SIZE: f32 = 10.0;
pub const MAX_FONT_SIZE: f32 = 36.0;
pub const DEFAULT_LINE_HEIGHT: f32 = 1.15;
pub const MIN_LINE_HEIGHT: f32 = 1.0;
pub const MAX_LINE_HEIGHT: f32 = 1.6;
/// Scrollback rows kept per terminal pane. Each row is `cols` cells wide, so this is the main
/// lever on terminal memory use: 10k rows keeps memory modest while still covering long logs.
pub const DEFAULT_SCROLLBACK_LINES: usize = 10_000;
pub const MIN_SCROLLBACK_LINES: usize = 1_000;
pub const MAX_SCROLLBACK_LINES: usize = 50_000;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub theme_id: String,
    pub font_size: f32,
    pub line_height: f32,
    pub mono_font: Option<String>,
    pub cjk_font: Option<String>,
    pub default_shell: Option<String>,
    pub transcript_dir: Option<String>,
    pub sidebar_open: bool,
    pub language: String,
    pub auto_record: bool,
    pub log_highlight: bool,
    pub ssh_auto_reconnect: bool,
    pub scrollback_lines: usize,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme_id: "vscode-dark".to_owned(),
            font_size: DEFAULT_FONT_SIZE,
            line_height: DEFAULT_LINE_HEIGHT,
            mono_font: None,
            cjk_font: None,
            default_shell: None,
            transcript_dir: None,
            sidebar_open: true,
            language: "zh".to_owned(),
            auto_record: false,
            log_highlight: true,
            ssh_auto_reconnect: true,
            scrollback_lines: DEFAULT_SCROLLBACK_LINES,
        }
    }
}

impl Settings {
    pub fn sanitize(&mut self) {
        if !self.font_size.is_finite() {
            self.font_size = DEFAULT_FONT_SIZE;
        }
        self.font_size = self.font_size.clamp(MIN_FONT_SIZE, MAX_FONT_SIZE);

        if !self.line_height.is_finite() {
            self.line_height = DEFAULT_LINE_HEIGHT;
        }
        self.line_height = self.line_height.clamp(MIN_LINE_HEIGHT, MAX_LINE_HEIGHT);

        if self.mono_font.as_deref().is_some_and(|s| s.trim().is_empty()) {
            self.mono_font = None;
        }
        if self.cjk_font.as_deref().is_some_and(|s| s.trim().is_empty()) {
            self.cjk_font = None;
        }
        if self
            .default_shell
            .as_deref()
            .is_some_and(|s| s.trim().is_empty())
        {
            self.default_shell = None;
        }
        if self
            .transcript_dir
            .as_deref()
            .is_some_and(|s| s.trim().is_empty())
        {
            self.transcript_dir = None;
        }
        if !self.language.eq_ignore_ascii_case("en") {
            self.language = "zh".to_owned();
        } else {
            self.language = "en".to_owned();
        }
        self.scrollback_lines = self
            .scrollback_lines
            .clamp(MIN_SCROLLBACK_LINES, MAX_SCROLLBACK_LINES);
    }
}

pub fn settings_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("rust-term")
        .join("settings.json")
}

pub fn load_settings() -> Settings {
    let path = settings_path();
    let Ok(text) = fs::read_to_string(&path) else {
        return Settings::default();
    };
    let mut settings = serde_json::from_str::<Settings>(&text).unwrap_or_default();
    settings.sanitize();
    settings
}

pub fn save_settings(settings: &Settings) -> Result<(), String> {
    let path = settings_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("创建配置目录失败: {e}"))?;
    }
    let json =
        serde_json::to_string_pretty(settings).map_err(|e| format!("序列化设置失败: {e}"))?;
    fs::write(&path, json).map_err(|e| format!("写入设置文件失败: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_json_roundtrip_and_sanitize() {
        let mut s = Settings {
            theme_id: "tokyo-night".to_owned(),
            font_size: 99.0,
            line_height: 0.2,
            mono_font: Some("   ".to_owned()),
            cjk_font: Some("Microsoft YaHei".to_owned()),
            default_shell: Some("pwsh.exe".to_owned()),
            transcript_dir: None,
            sidebar_open: false,
            language: "EN".to_owned(),
            auto_record: true,
            log_highlight: true,
            ssh_auto_reconnect: false,
            scrollback_lines: 999_999,
        };
        s.sanitize();
        assert_eq!(s.font_size, MAX_FONT_SIZE);
        assert_eq!(s.line_height, MIN_LINE_HEIGHT);
        assert_eq!(s.mono_font, None);
        assert_eq!(s.language, "en");
        assert_eq!(s.scrollback_lines, MAX_SCROLLBACK_LINES);

        let json = serde_json::to_string(&s).unwrap();
        let decoded: Settings = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, s);
    }
}
