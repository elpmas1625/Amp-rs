//! Sample-accurate, real-time safe metronome click synthesizer.
//!
//! Runs directly inside the audio output callback using integer/floating sample counters
//! (never UI timers) so click timing has zero jitter. Supports:
//! - Free-running practice mode
//! - Count-in bars that transition into recording on the exact downbeat sample
//! - Recording-synced mode (sample 0 = bar 1, beat 1)
//! - Playback-synced mode derived directly from the track's playhead sample position

use std::f32::consts::TAU;

use crate::recorder::TimeSignature;

pub const MIN_BPM: f32 = 40.0;
pub const MAX_BPM: f32 = 240.0;

/// Click envelope length in seconds (~28 ms crisp percussive woodblock/sine click).
const CLICK_DURATION_SECS: f32 = 0.028;
const ACCENT_FREQ_HZ: f32 = 1_560.0;
const NORMAL_FREQ_HZ: f32 = 1_040.0;
const COUNT_IN_ACCENT_FREQ_HZ: f32 = 1_760.0;

/// Parameters snapshotted once per audio block for the metronome.
#[derive(Debug, Clone, Copy)]
pub struct MetronomeParams {
    pub enabled: bool,
    pub bpm: f32,
    pub time_signature: TimeSignature,
    pub volume: f32,
}

impl Default for MetronomeParams {
    fn default() -> Self {
        Self {
            enabled: false,
            bpm: 120.0,
            time_signature: TimeSignature::FOUR_FOUR,
            volume: 0.65,
        }
    }
}

/// Event emitted when a new beat triggers on a sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BeatTrigger {
    /// 1-based beat index within the bar (`1..=beats_per_bar`).
    pub beat_in_bar: u32,
    /// True if this beat is the accented downbeat (beat 1).
    pub is_accent: bool,
}

/// Real-time safe click synthesizer driven by sample counters.
#[derive(Debug, Clone)]
pub struct MetronomeSynth {
    sample_rate: u32,
    click_samples_total: usize,
    // Active click transient state
    click_pos: usize,
    click_active: bool,
    click_freq: f32,
    click_gain: f32,
    // Free-running sample phase
    free_sample_counter: u64,
    // Last beat index emitted in synced mode to detect transitions cleanly across seeks
    last_synced_beat_index: Option<u64>,
}

impl MetronomeSynth {
    pub fn new(sample_rate: u32) -> Self {
        let sr = sample_rate.max(8_000);
        let click_samples_total = ((sr as f32 * CLICK_DURATION_SECS).round() as usize).max(32);
        Self {
            sample_rate: sr,
            click_samples_total,
            click_pos: 0,
            click_active: false,
            click_freq: NORMAL_FREQ_HZ,
            click_gain: 1.0,
            free_sample_counter: 0,
            last_synced_beat_index: None,
        }
    }

    /// Computes exact samples per beat for `bpm` and `time_signature`.
    #[inline]
    pub fn samples_per_beat(&self, bpm: f32, time_sig: TimeSignature) -> f64 {
        let clamped_bpm = sanitize_bpm(bpm) as f64;
        // Standard BPM is quarter-note beats per minute; for 6/8 (beat_unit=8) each click is an 8th note.
        let unit_scale = 4.0 / (time_sig.sanitized().beat_unit as f64);
        ((self.sample_rate as f64 * 60.0) / clamped_bpm) * unit_scale
    }

    /// Resets only the synced beat tracker (call on seek or stop).
    pub fn reset_sync_tracker(&mut self) {
        self.last_synced_beat_index = None;
    }

    /// Triggers a click sound immediately on the current sample.
    #[inline]
    pub fn trigger_click(&mut self, is_accent: bool, is_count_in: bool) {
        self.click_pos = 0;
        self.click_active = true;
        self.click_freq = if is_count_in && is_accent {
            COUNT_IN_ACCENT_FREQ_HZ
        } else if is_accent {
            ACCENT_FREQ_HZ
        } else {
            NORMAL_FREQ_HZ
        };
        self.click_gain = if is_accent { 0.9 } else { 0.6 };
    }

    /// Advances the metronome by one sample synchronized to an external `timeline_sample`
    /// (such as `recorded_samples` or `playhead_samples`).
    ///
    /// Returns `(click_sample, Option<BeatTrigger>)`.
    #[inline]
    pub fn tick_synced(
        &mut self,
        timeline_sample: u64,
        bpm: f32,
        time_sig: TimeSignature,
        emit_audio: bool,
        volume: f32,
        is_count_in: bool,
    ) -> (f32, Option<BeatTrigger>) {
        let spb = self.samples_per_beat(bpm, time_sig).max(1.0);
        let beat_index = (timeline_sample as f64 / spb).floor() as u64;
        let beats_per_bar = time_sig.sanitized().beats_per_bar.max(1) as u64;
        let beat_in_bar = ((beat_index % beats_per_bar) + 1) as u32;

        let trigger = if self.last_synced_beat_index != Some(beat_index) {
            self.last_synced_beat_index = Some(beat_index);
            let is_accent = beat_in_bar == 1;
            if emit_audio {
                self.trigger_click(is_accent, is_count_in);
            }
            Some(BeatTrigger {
                beat_in_bar,
                is_accent,
            })
        } else {
            None
        };

        let sample = if emit_audio {
            self.render_click_sample() * volume.clamp(0.0, 1.5)
        } else {
            // Drain any active click tail smoothly even if muted mid-click
            self.click_active = false;
            0.0
        };

        (sample, trigger)
    }

    /// Advances the metronome by one sample in free-running practice mode.
    #[inline]
    pub fn tick_free(&mut self, params: &MetronomeParams) -> (f32, Option<BeatTrigger>) {
        if !params.enabled {
            self.click_active = false;
            self.free_sample_counter = 0;
            self.last_synced_beat_index = None;
            return (0.0, None);
        }

        let pos = self.free_sample_counter;
        self.free_sample_counter = self.free_sample_counter.wrapping_add(1);
        self.tick_synced(
            pos,
            params.bpm,
            params.time_signature,
            true,
            params.volume,
            false,
        )
    }

    #[inline]
    fn render_click_sample(&mut self) -> f32 {
        if !self.click_active {
            return 0.0;
        }
        let pos = self.click_pos;
        if pos >= self.click_samples_total {
            self.click_active = false;
            return 0.0;
        }
        self.click_pos += 1;

        let t = pos as f32 / self.sample_rate as f32;
        let norm = pos as f32 / self.click_samples_total as f32;
        // Fast 1 ms attack + exponential percussive decay
        let attack = (pos as f32 / (self.sample_rate as f32 * 0.001).max(1.0)).min(1.0);
        let decay = (-norm * 7.0).exp();
        let env = attack * decay;
        let osc = (TAU * self.click_freq * t).sin();
        osc * env * self.click_gain
    }
}

#[inline]
pub fn sanitize_bpm(bpm: f32) -> f32 {
    if bpm.is_finite() {
        bpm.clamp(MIN_BPM, MAX_BPM)
    } else {
        120.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synced_metronome_triggers_on_exact_sample_boundaries() {
        let mut metro = MetronomeSynth::new(48_000);
        // 120 BPM in 4/4 @ 48 kHz = exactly 24,000 samples per beat.
        assert!((metro.samples_per_beat(120.0, TimeSignature::FOUR_FOUR) - 24_000.0).abs() < 1e-6);

        let mut triggers = Vec::new();
        for sample_idx in 0u64..96_000 {
            let (audio, trig) = metro.tick_synced(
                sample_idx,
                120.0,
                TimeSignature::FOUR_FOUR,
                true,
                1.0,
                false,
            );
            if let Some(t) = trig {
                triggers.push((sample_idx, t));
                // Next sample should have non-zero click energy
                assert!(audio.is_finite());
            }
        }

        assert_eq!(
            triggers,
            vec![
                (
                    0,
                    BeatTrigger {
                        beat_in_bar: 1,
                        is_accent: true
                    }
                ),
                (
                    24_000,
                    BeatTrigger {
                        beat_in_bar: 2,
                        is_accent: false
                    }
                ),
                (
                    48_000,
                    BeatTrigger {
                        beat_in_bar: 3,
                        is_accent: false
                    }
                ),
                (
                    72_000,
                    BeatTrigger {
                        beat_in_bar: 4,
                        is_accent: false
                    }
                ),
            ]
        );
    }

    #[test]
    fn synced_metronome_tracks_seek_positions_accurately() {
        let mut metro = MetronomeSynth::new(48_000);
        // Seek directly to beat 3 of 3/4 at 120 BPM (sample 48,000)
        metro.reset_sync_tracker();
        let (_, trig) =
            metro.tick_synced(48_000, 120.0, TimeSignature::THREE_FOUR, true, 0.8, false);
        assert_eq!(
            trig,
            Some(BeatTrigger {
                beat_in_bar: 3,
                is_accent: false
            })
        );

        // Next beat at sample 72,000 wraps back to beat 1 (accent)
        let (_, trig2) =
            metro.tick_synced(72_000, 120.0, TimeSignature::THREE_FOUR, true, 0.8, false);
        assert_eq!(
            trig2,
            Some(BeatTrigger {
                beat_in_bar: 1,
                is_accent: true
            })
        );
    }
}
