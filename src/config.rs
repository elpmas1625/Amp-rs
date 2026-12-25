use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::audio::asio_host::{
    AsioConfig, DEFAULT_ASIO_DEVICE_HINT, DEFAULT_INPUT_CHANNEL_INDEX, OutputMode,
};
use crate::dsp::note_detector::TuningPreset;
use crate::dsp::processor::DEFAULT_IR_PARTITION_SIZE;
use crate::preset::Preset;
use crate::recorder::TimeSignature;
use crate::youtube::session::YoutubeEntry;

pub const APP_CONFIG_VERSION: u32 = 1;

const APP_DIR_NAME: &str = "Amp-rs";
const CONFIG_FILE_NAME: &str = "config.json";

/// Persisted audio I/O preferences.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioIoConfig {
    pub device_hint: Option<String>,
    pub input_channel: usize,
    pub output_mode: OutputMode,
    pub output_device_hint: Option<String>,
}

impl Default for AudioIoConfig {
    fn default() -> Self {
        Self {
            device_hint: Some(DEFAULT_ASIO_DEVICE_HINT.to_string()),
            input_channel: DEFAULT_INPUT_CHANNEL_INDEX,
            output_mode: OutputMode::Asio,
            output_device_hint: None,
        }
    }
}

impl From<&AsioConfig> for AudioIoConfig {
    fn from(asio: &AsioConfig) -> Self {
        Self {
            device_hint: asio.device_hint.clone(),
            input_channel: asio.input_channel,
            output_mode: asio.output_mode,
            output_device_hint: asio.output_device_hint.clone(),
        }
    }
}

impl From<&AudioIoConfig> for AsioConfig {
    fn from(audio: &AudioIoConfig) -> Self {
        Self {
            device_hint: audio.device_hint.clone(),
            input_channel: audio.input_channel,
            output_mode: audio.output_mode,
            output_device_hint: audio.output_device_hint.clone(),
        }
    }
}

/// How the tuner card shows the detected pitch.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TunerView {
    /// Note name and cent needle for one string.
    #[default]
    Needle,
    /// Note or chord name with its positions on the fretboard.
    Fretboard,
}

/// Persisted UI layout and panel state.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiConfig {
    pub window_size: Option<[f32; 2]>,
    pub show_tuner: bool,
    pub tuner_view: TunerView,
    /// Tuning used to place detected pitches on the fretboard.
    pub tuner_tuning: TuningPreset,
    /// Fret of the capo (0 = none).
    pub tuner_capo: u8,
    pub show_io_settings: bool,
    pub show_pedal_library: Option<bool>,
    pub show_optional_fx: bool,
    pub show_youtube_panel: bool,
    pub show_recorder_panel: bool,
    /// Tab reopened together with the Tab Player window.
    pub last_tab_path: Option<PathBuf>,
}

/// Persisted Recorder, Playback & Metronome preferences.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RecorderConfig {
    pub bpm: f32,
    pub time_signature: TimeSignature,
    pub metronome_volume: f32,
    pub count_in_bars: u8,
    pub metronome_sync_to_track: bool,
    pub playback_volume: f32,
    pub playback_loop: bool,
    pub youtube_sync_enabled: bool,
    pub youtube_sync_offset_ms: i32,
    pub recordings_dir: Option<PathBuf>,
}

impl Default for RecorderConfig {
    fn default() -> Self {
        Self {
            bpm: 120.0,
            time_signature: TimeSignature::FOUR_FOUR,
            metronome_volume: 0.65,
            count_in_bars: 1,
            metronome_sync_to_track: true,
            playback_volume: 0.85,
            playback_loop: false,
            youtube_sync_enabled: false,
            youtube_sync_offset_ms: 0,
            recordings_dir: None,
        }
    }
}

/// Persisted YouTube practice session preferences (metadata only — never stores media data).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct YoutubeConfig {
    pub last_url: Option<String>,
    pub history: Vec<YoutubeEntry>,
    pub bookmarks: Vec<YoutubeEntry>,
    pub playback_rate: f32,
    pub volume: u8,
}

impl Default for YoutubeConfig {
    fn default() -> Self {
        Self {
            last_url: None,
            history: Vec::new(),
            bookmarks: Vec::new(),
            playback_rate: 1.0,
            volume: 80,
        }
    }
}

impl UiConfig {
    /// Returns a sanitized window size clamped to sensible desktop bounds, if present.
    pub fn sanitized_window_size(&self) -> Option<[f32; 2]> {
        let [w, h] = self.window_size?;
        if !w.is_finite() || !h.is_finite() || w < 100.0 || h < 100.0 {
            return None;
        }
        Some([w.clamp(600.0, 3840.0), h.clamp(520.0, 2160.0)])
    }
}

/// Persistent application settings and last session state saved to `%APPDATA%\Amp-rs\config.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub version: u32,
    pub audio: AudioIoConfig,
    pub tone: Preset,
    pub active_preset_name: Option<String>,
    pub ir_partition_size: usize,
    pub ir_normalize: bool,
    pub ui: UiConfig,
    pub youtube: YoutubeConfig,
    pub recorder: RecorderConfig,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            version: APP_CONFIG_VERSION,
            audio: AudioIoConfig::default(),
            tone: Preset::default(),
            active_preset_name: None,
            ir_partition_size: DEFAULT_IR_PARTITION_SIZE,
            ir_normalize: false,
            ui: UiConfig::default(),
            youtube: YoutubeConfig::default(),
            recorder: RecorderConfig::default(),
        }
    }
}

impl AppConfig {
    /// Resolves the default platform config file path:
    /// - Windows: `%APPDATA%\Amp-rs\config.json` (fallback: `%LOCALAPPDATA%\Amp-rs\config.json`)
    /// - Other platforms: `$XDG_CONFIG_HOME/Amp-rs/config.json` or `$HOME/.config/Amp-rs/config.json`
    pub fn default_config_path() -> Option<PathBuf> {
        #[cfg(windows)]
        {
            if let Some(appdata) = std::env::var_os("APPDATA").filter(|v| !v.is_empty()) {
                return Some(
                    PathBuf::from(appdata)
                        .join(APP_DIR_NAME)
                        .join(CONFIG_FILE_NAME),
                );
            }
            if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
                return Some(
                    PathBuf::from(local)
                        .join(APP_DIR_NAME)
                        .join(CONFIG_FILE_NAME),
                );
            }
            None
        }
        #[cfg(not(windows))]
        {
            if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
                return Some(PathBuf::from(xdg).join(APP_DIR_NAME).join(CONFIG_FILE_NAME));
            }
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|home| {
                    PathBuf::from(home)
                        .join(".config")
                        .join(APP_DIR_NAME)
                        .join(CONFIG_FILE_NAME)
                })
        }
    }

    pub fn to_json_pretty(&self) -> Result<String> {
        serde_json::to_string_pretty(self).context("Failed to serialize app config to JSON")
    }

    pub fn from_json_str(json: &str) -> Result<Self> {
        let mut cfg: Self =
            serde_json::from_str(json).context("Failed to parse app config JSON")?;
        if cfg.ir_partition_size < 16 {
            cfg.ir_partition_size = DEFAULT_IR_PARTITION_SIZE;
        }
        Ok(cfg)
    }

    /// Saves the config file, creating parent directories if needed.
    /// Uses a temp file + rename strategy to avoid leaving a truncated config on crash.
    pub fn save_to_file(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).with_context(|| {
                format!("Failed to create config directory '{}'", parent.display())
            })?;
        }

        let json = self.to_json_pretty()?;
        let tmp_path = path.with_extension("json.tmp");
        std::fs::write(&tmp_path, &json)
            .with_context(|| format!("Failed to write temp config '{}'", tmp_path.display()))?;

        // On Windows `fs::rename` fails if the destination already exists on some filesystems;
        // fall back to direct write if rename fails, then clean up the temp file.
        if std::fs::rename(&tmp_path, path).is_err() {
            std::fs::write(path, &json)
                .with_context(|| format!("Failed to write config file '{}'", path.display()))?;
            let _ = std::fs::remove_file(&tmp_path);
        }

        Ok(())
    }

    /// Loads config from `path`. Returns `Ok(None)` if the file does not exist yet.
    pub fn load_from_file(path: &Path) -> Result<Option<Self>> {
        if !path.exists() {
            return Ok(None);
        }
        let json = std::fs::read_to_string(path)
            .with_context(|| format!("Failed to read config file '{}'", path.display()))?;
        let cfg = Self::from_json_str(&json)
            .with_context(|| format!("Invalid config format in '{}'", path.display()))?;
        Ok(Some(cfg))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preset::PedalPresetSlot;

    #[test]
    fn app_config_round_trip_json() {
        let mut orig = AppConfig::default();
        orig.audio.device_hint = Some("Yamaha Steinberg USB ASIO".to_string());
        orig.audio.input_channel = 3;
        orig.audio.output_mode = OutputMode::Wasapi;
        orig.audio.output_device_hint = Some("INZONE H9".to_string());
        orig.tone.nam_path = Some(PathBuf::from("assets/amp.nam"));
        orig.tone.ir_path = Some(PathBuf::from("assets/cab.wav"));
        orig.tone.input_gain_db = 4.5;
        orig.tone.output_volume_db = -2.0;
        orig.tone.amp_bypass = true;
        orig.tone.pedals[0] = PedalPresetSlot {
            path: Some(PathBuf::from("assets/pedals/ts9.nam")),
            enabled: true,
            level_db: 1.5,
            mix: 0.9,
        };
        orig.tone.gate_enabled = true;
        orig.tone.delay_enabled = true;
        orig.active_preset_name = Some("Crunch".to_string());
        orig.ir_partition_size = 256;
        orig.ir_normalize = true;
        orig.ui.window_size = Some([820.0, 900.0]);
        orig.ui.show_tuner = true;
        orig.ui.tuner_view = TunerView::Fretboard;
        orig.ui.tuner_tuning = TuningPreset::HalfStepDown;
        orig.ui.tuner_capo = 3;
        orig.ui.show_io_settings = true;
        orig.ui.show_pedal_library = Some(false);
        orig.ui.show_optional_fx = true;
        orig.ui.show_youtube_panel = true;
        orig.ui.show_recorder_panel = true;
        orig.ui.last_tab_path = Some(PathBuf::from("C:/tabs/song.atex"));
        orig.recorder.bpm = 135.0;
        orig.recorder.time_signature = TimeSignature::THREE_FOUR;
        orig.recorder.count_in_bars = 2;
        orig.recorder.playback_volume = 0.75;
        orig.recorder.playback_loop = true;
        orig.recorder.youtube_sync_enabled = true;
        orig.recorder.youtube_sync_offset_ms = -35;
        orig.youtube.last_url = Some("https://www.youtube.com/watch?v=dQw4w9WgXcQ".to_string());
        orig.youtube.playback_rate = 0.75;
        orig.youtube.volume = 65;
        orig.youtube.bookmarks.push(YoutubeEntry::new(
            "dQw4w9WgXcQ",
            Some("Blues Backing Track in Am".to_string()),
        ));

        let json = orig.to_json_pretty().expect("serialize");
        let parsed = AppConfig::from_json_str(&json).expect("deserialize");
        assert_eq!(orig, parsed);
    }

    #[test]
    fn partial_app_config_fills_defaults() {
        let json = r#"{ "audio": { "output_mode": "wasapi" }, "tone": { "input_gain_db": 3.0 } }"#;
        let parsed = AppConfig::from_json_str(json).expect("deserialize partial");
        assert_eq!(parsed.version, APP_CONFIG_VERSION);
        assert_eq!(parsed.audio.output_mode, OutputMode::Wasapi);
        assert_eq!(parsed.audio.input_channel, DEFAULT_INPUT_CHANNEL_INDEX);
        assert_eq!(
            parsed.audio.device_hint.as_deref(),
            Some(DEFAULT_ASIO_DEVICE_HINT)
        );
        assert_eq!(parsed.tone.input_gain_db, 3.0);
        assert_eq!(parsed.ir_partition_size, DEFAULT_IR_PARTITION_SIZE);
        assert!(!parsed.ui.show_tuner);
        assert_eq!(parsed.ui.tuner_view, TunerView::Needle);
        assert_eq!(parsed.ui.tuner_tuning, TuningPreset::Standard);
        assert_eq!(parsed.ui.tuner_capo, 0);
        assert!(!parsed.ui.show_optional_fx);
        assert_eq!(parsed.ui.last_tab_path, None);
    }

    #[test]
    fn invalid_ir_partition_in_json_falls_back_to_default() {
        let json = r#"{ "ir_partition_size": 0 }"#;
        let parsed = AppConfig::from_json_str(json).expect("deserialize");
        assert_eq!(parsed.ir_partition_size, DEFAULT_IR_PARTITION_SIZE);
    }

    #[test]
    fn save_and_load_file_round_trip() {
        let tmp_dir =
            std::env::temp_dir().join(format!("amp_rs_config_test_{}", std::process::id()));
        let path = tmp_dir.join("nested").join("config.json");
        let _ = std::fs::remove_dir_all(&tmp_dir);

        assert!(AppConfig::load_from_file(&path).unwrap().is_none());

        let mut cfg = AppConfig::default();
        cfg.tone.output_volume_db = -4.5;
        cfg.audio.output_mode = OutputMode::Wasapi;
        cfg.save_to_file(&path).expect("save config");

        let loaded = AppConfig::load_from_file(&path)
            .expect("load config")
            .expect("config exists");
        assert_eq!(cfg, loaded);

        // Overwrite existing file cleanly
        cfg.tone.output_volume_db = 1.0;
        cfg.save_to_file(&path).expect("overwrite config");
        let reloaded = AppConfig::load_from_file(&path)
            .expect("reload config")
            .expect("config exists");
        assert_eq!(cfg, reloaded);

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn sanitized_window_size_clamps_and_rejects_invalid() {
        let mut ui = UiConfig::default();
        assert_eq!(ui.sanitized_window_size(), None);

        ui.window_size = Some([f32::NAN, 700.0]);
        assert_eq!(ui.sanitized_window_size(), None);

        ui.window_size = Some([50.0, 50.0]);
        assert_eq!(ui.sanitized_window_size(), None);

        ui.window_size = Some([400.0, 300.0]);
        assert_eq!(ui.sanitized_window_size(), Some([600.0, 520.0]));

        ui.window_size = Some([900.0, 860.0]);
        assert_eq!(ui.sanitized_window_size(), Some([900.0, 860.0]));
    }
}
