//! Guitar-only recording, playback, and sample-accurate metronome subsystem.
//!
//! Architecture & Compliance Guarantee:
//! - Recording taps ONLY the post-DSP guitar mono buffer inside the audio callback,
//!   STRICTLY BEFORE mixing the playback track or metronome clicks.
//! - YouTube audio and Windows system loopback audio are NEVER captured.
//! - All real-time audio operations perform zero heap allocations, zero locks, and zero file I/O.

pub mod engine;
pub mod metronome;
pub mod wav;

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// Supported musical time signatures for the metronome and recording metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeSignature {
    pub beats_per_bar: u8,
    pub beat_unit: u8,
}

impl Default for TimeSignature {
    fn default() -> Self {
        Self::FOUR_FOUR
    }
}

impl TimeSignature {
    pub const FOUR_FOUR: Self = Self {
        beats_per_bar: 4,
        beat_unit: 4,
    };
    pub const THREE_FOUR: Self = Self {
        beats_per_bar: 3,
        beat_unit: 4,
    };
    pub const TWO_FOUR: Self = Self {
        beats_per_bar: 2,
        beat_unit: 4,
    };
    pub const SIX_EIGHT: Self = Self {
        beats_per_bar: 6,
        beat_unit: 8,
    };

    pub const PRESETS: &'static [Self] = &[
        Self::FOUR_FOUR,
        Self::THREE_FOUR,
        Self::TWO_FOUR,
        Self::SIX_EIGHT,
    ];

    pub fn sanitized(self) -> Self {
        let beats = self.beats_per_bar.clamp(1, 12);
        let unit = match self.beat_unit {
            2 | 4 | 8 | 16 => self.beat_unit,
            _ => 4,
        };
        Self {
            beats_per_bar: beats,
            beat_unit: unit,
        }
    }

    pub fn label(self) -> String {
        format!("{}/{}", self.beats_per_bar, self.beat_unit)
    }
}

/// Sidecar metadata stored alongside recorded `.wav` files (`<name>.amprec.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RecordingMetadata {
    pub format_version: u32,
    pub bpm: f32,
    pub time_signature: TimeSignature,
    pub sample_rate: u32,
    pub total_samples: usize,
    pub created_unix_secs: u64,
    pub youtube_video_id: Option<String>,
    pub youtube_sync_offset_ms: i32,
}

impl Default for RecordingMetadata {
    fn default() -> Self {
        Self {
            format_version: 1,
            bpm: 120.0,
            time_signature: TimeSignature::default(),
            sample_rate: 48_000,
            total_samples: 0,
            created_unix_secs: current_unix_secs(),
            youtube_video_id: None,
            youtube_sync_offset_ms: 0,
        }
    }
}

/// Immutable, audio-thread-safe playback track buffer.
///
/// Wrapped in `Arc<PlaybackTrack>` when sent to the audio thread via `DspCommand`.
/// When replaced or cleared, the audio thread returns the `Arc` through `DspTrash`
/// so deallocation always occurs off the real-time thread.
#[derive(Debug, Clone)]
pub struct PlaybackTrack {
    pub samples: Vec<f32>,
    pub sample_rate: u32,
    pub metadata: Option<RecordingMetadata>,
    pub source_path: Option<PathBuf>,
    pub display_name: String,
}

impl PlaybackTrack {
    pub fn duration_secs(&self) -> f64 {
        if self.sample_rate == 0 {
            return 0.0;
        }
        self.samples.len() as f64 / self.sample_rate as f64
    }

    pub fn bpm(&self) -> Option<f32> {
        self.metadata
            .as_ref()
            .map(|m| m.bpm)
            .filter(|b| b.is_finite() && *b >= 20.0)
    }

    pub fn time_signature(&self) -> Option<TimeSignature> {
        self.metadata.as_ref().map(|m| m.time_signature.sanitized())
    }
}

/// Recording lifecycle state shared atomically between the audio thread and UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum RecordingState {
    #[default]
    Idle = 0,
    CountIn = 1,
    Recording = 2,
}

impl RecordingState {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::CountIn,
            2 => Self::Recording,
            _ => Self::Idle,
        }
    }
}

/// Default directory for automatically saved guitar recordings.
pub fn default_recordings_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(local).join("Amp-rs").join("recordings"));
        }
        if let Some(appdata) = std::env::var_os("APPDATA").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(appdata).join("Amp-rs").join("recordings"));
        }
        None
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(|h| PathBuf::from(h).join(".local/share/Amp-rs/recordings"))
    }
}

/// Computes the sidecar metadata JSON path for a given `.wav` path.
/// Example: `take_01.wav` -> `take_01.amprec.json`.
pub fn sidecar_metadata_path(wav_path: &Path) -> PathBuf {
    wav_path.with_extension("amprec.json")
}

/// Generates a unique timestamped filename for a new recording inside `dir`.
pub fn generate_recording_path(dir: &Path) -> PathBuf {
    let secs = current_unix_secs();
    let mut candidate = dir.join(format!("guitar_take_{secs}.wav"));
    let mut suffix = 1u32;
    while candidate.exists() {
        candidate = dir.join(format!("guitar_take_{secs}_{suffix}.wav"));
        suffix += 1;
    }
    candidate
}

pub fn current_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Formats seconds as `MM:SS.d` for compact recording/playback time displays.
pub fn format_time_mmss_tenths(secs: f64) -> String {
    let clamped = if secs.is_finite() && secs > 0.0 {
        secs
    } else {
        0.0
    };
    let total_tenths = (clamped * 10.0).floor() as u64;
    let tenths = total_tenths % 10;
    let total_secs = total_tenths / 10;
    let minutes = total_secs / 60;
    let seconds = total_secs % 60;
    format!("{minutes:02}:{seconds:02}.{tenths}")
}
