use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::dsp::effects::{DelayParams, EqParams, NoiseGateParams, ReverbParams};
use crate::dsp::processor::{MAX_PEDAL_SLOTS, PedalSlotParams};

pub const PRESET_FORMAT_VERSION: u32 = 2;

/// Serializable configuration for a single pre-amp pedal/effector slot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PedalPresetSlot {
    pub path: Option<PathBuf>,
    pub enabled: bool,
    pub level_db: f32,
    pub mix: f32,
}

impl Default for PedalPresetSlot {
    fn default() -> Self {
        let p = PedalSlotParams::default();
        Self {
            path: None,
            enabled: p.enabled,
            level_db: p.level_db,
            mix: p.mix,
        }
    }
}

/// Serializable amp/effects preset stored as human-readable JSON (`.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Preset {
    pub version: u32,
    pub nam_path: Option<PathBuf>,
    pub ir_path: Option<PathBuf>,
    pub input_gain_db: f32,
    pub output_volume_db: f32,
    pub amp_bypass: bool,
    pub ir_bypass: bool,

    // Phase 5 External Pedal / Effector slots & library folder
    pub pedals: Vec<PedalPresetSlot>,
    pub pedal_folder: Option<PathBuf>,

    // Noise Gate
    pub gate_enabled: bool,
    pub gate_threshold_db: f32,

    // 3-Band EQ
    pub eq_enabled: bool,
    pub eq_bass_db: f32,
    pub eq_mid_db: f32,
    pub eq_treble_db: f32,

    // Delay
    pub delay_enabled: bool,
    pub delay_time_ms: f32,
    pub delay_feedback: f32,
    pub delay_mix: f32,

    // Reverb
    pub reverb_enabled: bool,
    pub reverb_room_size: f32,
    pub reverb_damping: f32,
    pub reverb_mix: f32,
}

impl Default for Preset {
    fn default() -> Self {
        let gate = NoiseGateParams::default();
        let eq = EqParams::default();
        let delay = DelayParams::default();
        let reverb = ReverbParams::default();

        Self {
            version: PRESET_FORMAT_VERSION,
            nam_path: None,
            ir_path: None,
            input_gain_db: 0.0,
            output_volume_db: 0.0,
            amp_bypass: false,
            ir_bypass: false,
            pedals: vec![PedalPresetSlot::default(); MAX_PEDAL_SLOTS],
            pedal_folder: None,
            gate_enabled: gate.enabled,
            gate_threshold_db: gate.threshold_db,
            eq_enabled: eq.enabled,
            eq_bass_db: eq.bass_db,
            eq_mid_db: eq.mid_db,
            eq_treble_db: eq.treble_db,
            delay_enabled: delay.enabled,
            delay_time_ms: delay.time_ms,
            delay_feedback: delay.feedback,
            delay_mix: delay.mix,
            reverb_enabled: reverb.enabled,
            reverb_room_size: reverb.room_size,
            reverb_damping: reverb.damping,
            reverb_mix: reverb.mix,
        }
    }
}

impl Preset {
    pub fn to_json_pretty(&self) -> Result<String> {
        serde_json::to_string_pretty(self).context("Failed to serialize preset to JSON")
    }

    pub fn from_json_str(json: &str) -> Result<Self> {
        serde_json::from_str(json).context("Failed to parse preset JSON")
    }

    pub fn save_to_file(&self, path: &Path) -> Result<()> {
        let json = self.to_json_pretty()?;
        std::fs::write(path, json)
            .with_context(|| format!("Failed to write preset file '{}'", path.display()))
    }

    pub fn load_from_file(path: &Path) -> Result<Self> {
        let json = std::fs::read_to_string(path)
            .with_context(|| format!("Failed to read preset file '{}'", path.display()))?;
        Self::from_json_str(&json)
            .with_context(|| format!("Invalid preset format in '{}'", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preset_round_trip_json() {
        let orig = Preset {
            version: PRESET_FORMAT_VERSION,
            nam_path: Some(PathBuf::from("assets/high_gain.nam")),
            ir_path: Some(PathBuf::from("assets/v30_4x12.wav")),
            input_gain_db: 6.5,
            output_volume_db: -3.0,
            amp_bypass: false,
            ir_bypass: true,
            pedals: vec![
                PedalPresetSlot {
                    path: Some(PathBuf::from("assets/pedals/od.nam")),
                    enabled: true,
                    level_db: 3.0,
                    mix: 0.85,
                },
                PedalPresetSlot::default(),
                PedalPresetSlot::default(),
            ],
            pedal_folder: Some(PathBuf::from("assets/pedals")),
            gate_enabled: true,
            gate_threshold_db: -42.0,
            eq_enabled: true,
            eq_bass_db: 2.5,
            eq_mid_db: -1.5,
            eq_treble_db: 3.0,
            delay_enabled: true,
            delay_time_ms: 420.0,
            delay_feedback: 0.45,
            delay_mix: 0.30,
            reverb_enabled: true,
            reverb_room_size: 0.65,
            reverb_damping: 0.40,
            reverb_mix: 0.22,
        };

        let json = orig.to_json_pretty().expect("serialize");
        let parsed = Preset::from_json_str(&json).expect("deserialize");
        assert_eq!(orig, parsed);
    }

    #[test]
    fn partial_preset_json_fills_defaults() {
        let json = r#"{ "input_gain_db": 4.0, "gate_enabled": true }"#;
        let parsed = Preset::from_json_str(json).expect("deserialize partial");
        assert_eq!(parsed.input_gain_db, 4.0);
        assert!(parsed.gate_enabled);
        assert_eq!(parsed.delay_time_ms, DelayParams::default().time_ms);
        assert_eq!(parsed.reverb_room_size, ReverbParams::default().room_size);
        assert_eq!(parsed.pedals.len(), MAX_PEDAL_SLOTS);
        assert!(parsed.pedals.iter().all(|p| p.path.is_none() && p.enabled));
        assert!(parsed.pedal_folder.is_none());
    }
}
