/// Analysis window size (in samples) for the guitar tuner.
/// At 48 kHz, 2048 samples (~42.7 ms) allows lag up to 1024 samples (~46.9 Hz minimum),
/// comfortably covering standard E2 (82.4 Hz), Drop D, and 7-string B1 (61.7 Hz).
pub const TUNER_WINDOW_SIZE: usize = 2048;

/// Pitch detection result for the UI tuner display.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TunerReading {
    /// Detected fundamental frequency in Hz.
    pub frequency_hz: f32,
    /// Nearest MIDI note number (A4 = 69).
    pub midi_note: i32,
    /// Note name without octave (e.g. `"E"`, `"F#"`).
    pub note_name: &'static str,
    /// Scientific pitch octave (e.g. `2` for E2).
    pub octave: i32,
    /// Deviation from the nearest equal-temperament note in cents (`-50.0..=+50.0`).
    pub cents: f32,
    /// YIN clarity/confidence (`0.0..=1.0`, higher is cleaner).
    pub confidence: f32,
}

/// Pitch-class names (sharps), index 0 = C.
pub const NOTE_NAMES: [&str; 12] = [
    "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B",
];

/// Stateful UI-side tuner that collects raw mono samples and runs YIN pitch detection.
///
/// Always run on the UI thread (never on the real-time audio thread).
pub struct GuitarTuner {
    ring: Vec<f32>,
    write_pos: usize,
    filled: usize,
    analysis_buf: Vec<f32>,
    diff_buf: Vec<f32>,
    smoothed_freq: Option<f32>,
}

impl Default for GuitarTuner {
    fn default() -> Self {
        Self::new()
    }
}

impl GuitarTuner {
    pub fn new() -> Self {
        Self {
            ring: vec![0.0_f32; TUNER_WINDOW_SIZE],
            write_pos: 0,
            filled: 0,
            analysis_buf: vec![0.0_f32; TUNER_WINDOW_SIZE],
            diff_buf: vec![0.0_f32; TUNER_WINDOW_SIZE / 2],
            smoothed_freq: None,
        }
    }

    pub fn clear(&mut self) {
        self.ring.fill(0.0);
        self.write_pos = 0;
        self.filled = 0;
        self.smoothed_freq = None;
    }

    /// Pushes new dry input samples into the rolling window.
    pub fn push_samples(&mut self, samples: &[f32]) {
        for &s in samples {
            self.ring[self.write_pos] = if s.is_finite() { s } else { 0.0 };
            self.write_pos += 1;
            if self.write_pos >= TUNER_WINDOW_SIZE {
                self.write_pos = 0;
            }
            if self.filled < TUNER_WINDOW_SIZE {
                self.filled += 1;
            }
        }
    }

    /// Runs YIN pitch detection on the latest window at `sample_rate` Hz.
    pub fn detect(&mut self, sample_rate: u32) -> Option<TunerReading> {
        if self.filled < TUNER_WINDOW_SIZE || sample_rate < 8_000 {
            return None;
        }

        // Linearize circular buffer into contiguous analysis_buf.
        let tail_len = TUNER_WINDOW_SIZE - self.write_pos;
        self.analysis_buf[..tail_len].copy_from_slice(&self.ring[self.write_pos..]);
        self.analysis_buf[tail_len..].copy_from_slice(&self.ring[..self.write_pos]);

        let raw = detect_pitch_yin(&self.analysis_buf, sample_rate, &mut self.diff_buf)?;

        // Light exponential smoothing when pitch stays within ~1 semitone to steady the needle.
        let freq = match self.smoothed_freq {
            Some(prev) if (raw.frequency_hz / prev - 1.0).abs() < 0.06 => {
                let f = prev * 0.65 + raw.frequency_hz * 0.35;
                self.smoothed_freq = Some(f);
                f
            }
            _ => {
                self.smoothed_freq = Some(raw.frequency_hz);
                raw.frequency_hz
            }
        };

        Some(freq_to_reading(freq, raw.confidence))
    }
}

/// Core YIN pitch detection algorithm (de Cheveigné & Kawahara, 2002).
pub fn detect_pitch_yin(
    samples: &[f32],
    sample_rate: u32,
    cmndf_scratch: &mut [f32],
) -> Option<TunerReading> {
    let n = samples.len();
    let half = n / 2;
    if half < 64 || cmndf_scratch.len() < half {
        return None;
    }

    // 1. RMS gate: ignore silence / noise floor (< -54 dBFS)
    let mean_sq: f32 = samples.iter().map(|&s| s * s).sum::<f32>() / n as f32;
    if mean_sq.sqrt() < 0.002 {
        return None;
    }

    // Guitar pitch range: 55 Hz .. 1400 Hz
    let sr = sample_rate as f32;
    let min_tau = ((sr / 1400.0).floor() as usize).max(2);
    let max_tau = ((sr / 55.0).ceil() as usize).min(half - 1);
    if min_tau >= max_tau {
        return None;
    }

    // 2. Difference function + Cumulative Mean Normalized Difference Function (CMNDF)
    cmndf_scratch[0] = 1.0;
    let mut running_sum = 0.0_f32;
    for tau in 1..=max_tau {
        let mut diff = 0.0_f32;
        for i in 0..half {
            let delta = samples[i] - samples[i + tau];
            diff += delta * delta;
        }
        running_sum += diff;
        cmndf_scratch[tau] = if running_sum > 1e-12 {
            diff * (tau as f32) / running_sum
        } else {
            1.0
        };
    }

    // 3. Absolute threshold search (find first local minimum below threshold)
    const YIN_THRESHOLD: f32 = 0.15;
    let mut best_tau = None;
    let mut tau = min_tau;
    while tau <= max_tau {
        if cmndf_scratch[tau] < YIN_THRESHOLD {
            while tau < max_tau && cmndf_scratch[tau + 1] < cmndf_scratch[tau] {
                tau += 1;
            }
            best_tau = Some(tau);
            break;
        }
        tau += 1;
    }

    let tau_idx = best_tau?;
    let min_val = cmndf_scratch[tau_idx];

    // 4. Parabolic interpolation around tau_idx for sub-sample precision
    let refined_tau = if tau_idx > min_tau && tau_idx < max_tau {
        let s0 = cmndf_scratch[tau_idx - 1];
        let s1 = cmndf_scratch[tau_idx];
        let s2 = cmndf_scratch[tau_idx + 1];
        let denom = 2.0 * (s0 - 2.0 * s1 + s2);
        if denom.abs() > 1e-9 {
            tau_idx as f32 + (s0 - s2) / denom
        } else {
            tau_idx as f32
        }
    } else {
        tau_idx as f32
    };

    if refined_tau <= 0.0 {
        return None;
    }

    let freq_hz = sr / refined_tau;
    if !(50.0..=1500.0).contains(&freq_hz) {
        return None;
    }

    let confidence = (1.0 - min_val).clamp(0.0, 1.0);
    Some(freq_to_reading(freq_hz, confidence))
}

/// Converts a frequency in Hz to nearest equal-temperament note and cent deviation (A4 = 440 Hz).
pub fn freq_to_reading(frequency_hz: f32, confidence: f32) -> TunerReading {
    let midi_float = 69.0 + 12.0 * (frequency_hz / 440.0).log2();
    let midi_note = midi_float.round() as i32;
    let cents = ((midi_float - midi_note as f32) * 100.0).clamp(-50.0, 50.0);
    let note_index = midi_note.rem_euclid(12) as usize;
    let octave = midi_note.div_euclid(12) - 1;

    TunerReading {
        frequency_hz,
        midi_note,
        note_name: NOTE_NAMES[note_index],
        octave,
        cents,
        confidence,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_sine(freq_hz: f32, sample_rate: u32, len: usize) -> Vec<f32> {
        (0..len)
            .map(|i| {
                0.3 * (2.0 * std::f32::consts::PI * freq_hz * i as f32 / sample_rate as f32).sin()
            })
            .collect()
    }

    #[test]
    fn yin_detects_standard_guitar_e2_and_a4() {
        let sr = 48_000;
        let mut scratch = vec![0.0_f32; TUNER_WINDOW_SIZE / 2];

        // Low E2 (82.4069 Hz)
        let e2 = make_sine(82.4069, sr, TUNER_WINDOW_SIZE);
        let reading = detect_pitch_yin(&e2, sr, &mut scratch).expect("should detect E2");
        assert_eq!(reading.note_name, "E");
        assert_eq!(reading.octave, 2);
        assert!(
            reading.cents.abs() < 2.0,
            "expected near 0 cents for E2, got {:.2}",
            reading.cents
        );

        // A4 (440.0 Hz)
        let a4 = make_sine(440.0, sr, TUNER_WINDOW_SIZE);
        let reading = detect_pitch_yin(&a4, sr, &mut scratch).expect("should detect A4");
        assert_eq!(reading.note_name, "A");
        assert_eq!(reading.octave, 4);
        assert!(
            reading.cents.abs() < 1.5,
            "expected near 0 cents for A4, got {:.2}",
            reading.cents
        );
    }

    #[test]
    fn yin_detects_sharp_cent_offset_and_ignores_silence() {
        let sr = 48_000;
        let mut scratch = vec![0.0_f32; TUNER_WINDOW_SIZE / 2];

        // A4 + 25 cents (~446.40 Hz)
        let sharp_freq = 440.0 * 2.0_f32.powf(25.0 / 1200.0);
        let sharp = make_sine(sharp_freq, sr, TUNER_WINDOW_SIZE);
        let reading = detect_pitch_yin(&sharp, sr, &mut scratch).expect("should detect sharp A4");
        assert_eq!(reading.note_name, "A");
        assert!(
            (reading.cents - 25.0).abs() < 2.0,
            "expected ~+25 cents, got {:.2}",
            reading.cents
        );

        let silence = vec![0.0_f32; TUNER_WINDOW_SIZE];
        assert!(detect_pitch_yin(&silence, sr, &mut scratch).is_none());
    }
}
