use std::f64::consts::PI;

use crate::dsp::processor::db_to_linear;

/// Maximum supported delay time in milliseconds (pre-allocated once off the audio thread).
pub const MAX_DELAY_MS: f32 = 1200.0;

// ============================================================================
// 1. Noise Gate (Pre-Amp)
// ============================================================================

/// Parameters for the pre-amp [`NoiseGate`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NoiseGateParams {
    pub enabled: bool,
    /// Open threshold in dBFS (typical range: `-80.0..=-10.0`).
    pub threshold_db: f32,
}

impl Default for NoiseGateParams {
    fn default() -> Self {
        Self {
            enabled: false,
            threshold_db: -50.0,
        }
    }
}

/// Real-time safe pre-amp noise gate with hysteresis, hold, and smooth attack/release.
pub struct NoiseGate {
    envelope: f32,
    gain: f32,
    is_open: bool,
    hold_samples_remaining: usize,
    env_attack_coeff: f32,
    env_release_coeff: f32,
    gain_attack_coeff: f32,
    gain_release_coeff: f32,
    hold_samples: usize,
}

impl NoiseGate {
    /// Creates a new noise gate configured for `sample_rate` Hz.
    pub fn new(sample_rate: u32) -> Self {
        let sr = (sample_rate.max(8_000)) as f32;
        Self {
            envelope: 0.0,
            gain: 1.0,
            is_open: true,
            hold_samples_remaining: 0,
            env_attack_coeff: time_constant_coeff(0.0005, sr), // 0.5 ms
            env_release_coeff: time_constant_coeff(0.040, sr), // 40 ms
            gain_attack_coeff: time_constant_coeff(0.0015, sr), // 1.5 ms
            gain_release_coeff: time_constant_coeff(0.060, sr), // 60 ms
            hold_samples: (0.035 * sr) as usize,               // 35 ms hold
        }
    }

    /// Returns the current gate attenuation gain (`0.0` = closed, `1.0` = open).
    #[inline]
    pub fn current_gain(&self) -> f32 {
        self.gain
    }

    /// Processes a mono block in-place with zero allocations.
    pub fn process_block(&mut self, samples: &mut [f32], params: NoiseGateParams) {
        if !params.enabled {
            self.is_open = true;
            self.gain = 1.0;
            return;
        }

        let open_thresh = db_to_linear(params.threshold_db.clamp(-80.0, -6.0));
        // 4 dB hysteresis prevents rapid chatter near the threshold.
        let close_thresh = open_thresh * 0.630_957_36;

        for s in samples.iter_mut() {
            let abs = s.abs();

            // Envelope follower
            if abs > self.envelope {
                self.envelope = abs + self.env_attack_coeff * (self.envelope - abs);
            } else {
                self.envelope = abs + self.env_release_coeff * (self.envelope - abs);
            }
            if self.envelope < 1e-12 {
                self.envelope = 0.0;
            }

            // State machine with hysteresis + hold
            if self.envelope >= open_thresh {
                self.is_open = true;
                self.hold_samples_remaining = self.hold_samples;
            } else if self.is_open {
                if self.envelope >= close_thresh {
                    self.hold_samples_remaining = self.hold_samples;
                } else if self.hold_samples_remaining > 0 {
                    self.hold_samples_remaining -= 1;
                } else {
                    self.is_open = false;
                }
            }

            // Smooth gain interpolation
            let target_gain = if self.is_open { 1.0 } else { 0.0 };
            let coeff = if target_gain > self.gain {
                self.gain_attack_coeff
            } else {
                self.gain_release_coeff
            };
            self.gain = target_gain + coeff * (self.gain - target_gain);
            if self.gain < 1e-6 {
                self.gain = 0.0;
            }

            *s *= self.gain;
        }
    }
}

#[inline]
fn time_constant_coeff(time_secs: f32, sample_rate: f32) -> f32 {
    if time_secs <= 0.0 || sample_rate <= 0.0 {
        0.0
    } else {
        (-1.0 / (time_secs * sample_rate)).exp()
    }
}

// ============================================================================
// 2. 3-Band Tone Stack / Biquad EQ (Bass / Mid / Treble)
// ============================================================================

/// Parameters for the 3-band [`ToneStackEq`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EqParams {
    pub enabled: bool,
    /// Low-shelf gain in dB (`-12.0..=+12.0`) @ 120 Hz.
    pub bass_db: f32,
    /// Mid peaking gain in dB (`-12.0..=+12.0`) @ 800 Hz.
    pub mid_db: f32,
    /// High-shelf gain in dB (`-12.0..=+12.0`) @ 3200 Hz.
    pub treble_db: f32,
}

impl Default for EqParams {
    fn default() -> Self {
        Self {
            enabled: false,
            bass_db: 0.0,
            mid_db: 0.0,
            treble_db: 0.0,
        }
    }
}

/// Direct Form II Transposed biquad filter in `f64` for numerical stability at low frequencies.
#[derive(Debug, Clone, Copy)]
struct Biquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    z1: f64,
    z2: f64,
}

impl Biquad {
    fn identity() -> Self {
        Self {
            b0: 1.0,
            b1: 0.0,
            b2: 0.0,
            a1: 0.0,
            a2: 0.0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    fn reset(&mut self) {
        self.z1 = 0.0;
        self.z2 = 0.0;
    }

    fn set_low_shelf(&mut self, sample_rate: f64, freq_hz: f64, q: f64, gain_db: f64) {
        if gain_db.abs() < 1e-4 {
            self.set_identity_coeffs();
            return;
        }
        let a = 10.0_f64.powf(gain_db / 40.0);
        let w0 = 2.0 * PI * (freq_hz / sample_rate).clamp(0.0001, 0.45);
        let cos_w0 = w0.cos();
        let sin_w0 = w0.sin();
        let alpha = sin_w0 / (2.0 * q);
        let two_sqrt_a_alpha = 2.0 * a.sqrt() * alpha;

        let b0 = a * ((a + 1.0) - (a - 1.0) * cos_w0 + two_sqrt_a_alpha);
        let b1 = 2.0 * a * ((a - 1.0) - (a + 1.0) * cos_w0);
        let b2 = a * ((a + 1.0) - (a - 1.0) * cos_w0 - two_sqrt_a_alpha);
        let a0 = (a + 1.0) + (a - 1.0) * cos_w0 + two_sqrt_a_alpha;
        let a1 = -2.0 * ((a - 1.0) + (a + 1.0) * cos_w0);
        let a2 = (a + 1.0) + (a - 1.0) * cos_w0 - two_sqrt_a_alpha;

        self.set_normalized(b0, b1, b2, a0, a1, a2);
    }

    fn set_peaking(&mut self, sample_rate: f64, freq_hz: f64, q: f64, gain_db: f64) {
        if gain_db.abs() < 1e-4 {
            self.set_identity_coeffs();
            return;
        }
        let a = 10.0_f64.powf(gain_db / 40.0);
        let w0 = 2.0 * PI * (freq_hz / sample_rate).clamp(0.0001, 0.45);
        let cos_w0 = w0.cos();
        let sin_w0 = w0.sin();
        let alpha = sin_w0 / (2.0 * q);

        let b0 = 1.0 + alpha * a;
        let b1 = -2.0 * cos_w0;
        let b2 = 1.0 - alpha * a;
        let a0 = 1.0 + alpha / a;
        let a1 = -2.0 * cos_w0;
        let a2 = 1.0 - alpha / a;

        self.set_normalized(b0, b1, b2, a0, a1, a2);
    }

    fn set_high_shelf(&mut self, sample_rate: f64, freq_hz: f64, q: f64, gain_db: f64) {
        if gain_db.abs() < 1e-4 {
            self.set_identity_coeffs();
            return;
        }
        let a = 10.0_f64.powf(gain_db / 40.0);
        let w0 = 2.0 * PI * (freq_hz / sample_rate).clamp(0.0001, 0.45);
        let cos_w0 = w0.cos();
        let sin_w0 = w0.sin();
        let alpha = sin_w0 / (2.0 * q);
        let two_sqrt_a_alpha = 2.0 * a.sqrt() * alpha;

        let b0 = a * ((a + 1.0) + (a - 1.0) * cos_w0 + two_sqrt_a_alpha);
        let b1 = -2.0 * a * ((a - 1.0) + (a + 1.0) * cos_w0);
        let b2 = a * ((a + 1.0) + (a - 1.0) * cos_w0 - two_sqrt_a_alpha);
        let a0 = (a + 1.0) - (a - 1.0) * cos_w0 + two_sqrt_a_alpha;
        let a1 = 2.0 * ((a - 1.0) - (a + 1.0) * cos_w0);
        let a2 = (a + 1.0) - (a - 1.0) * cos_w0 - two_sqrt_a_alpha;

        self.set_normalized(b0, b1, b2, a0, a1, a2);
    }

    fn set_identity_coeffs(&mut self) {
        self.b0 = 1.0;
        self.b1 = 0.0;
        self.b2 = 0.0;
        self.a1 = 0.0;
        self.a2 = 0.0;
    }

    fn set_normalized(&mut self, b0: f64, b1: f64, b2: f64, a0: f64, a1: f64, a2: f64) {
        let inv_a0 = 1.0 / a0;
        self.b0 = b0 * inv_a0;
        self.b1 = b1 * inv_a0;
        self.b2 = b2 * inv_a0;
        self.a1 = a1 * inv_a0;
        self.a2 = a2 * inv_a0;
    }

    #[inline]
    fn process(&mut self, x: f64) -> f64 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        if self.z1.abs() < 1e-24 {
            self.z1 = 0.0;
        }
        if self.z2.abs() < 1e-24 {
            self.z2 = 0.0;
        }
        y
    }
}

/// 3-Band guitar tone stack EQ (Bass 120 Hz, Mid 800 Hz, Treble 3.2 kHz).
pub struct ToneStackEq {
    sample_rate: f64,
    bass: Biquad,
    mid: Biquad,
    treble: Biquad,
    last_bass_db: f32,
    last_mid_db: f32,
    last_treble_db: f32,
    was_enabled: bool,
}

impl ToneStackEq {
    pub fn new(sample_rate: u32) -> Self {
        Self {
            sample_rate: sample_rate.max(8_000) as f64,
            bass: Biquad::identity(),
            mid: Biquad::identity(),
            treble: Biquad::identity(),
            last_bass_db: 0.0,
            last_mid_db: 0.0,
            last_treble_db: 0.0,
            was_enabled: false,
        }
    }

    /// Processes a mono block in-place with zero allocations.
    pub fn process_block(&mut self, samples: &mut [f32], params: EqParams) {
        if !params.enabled {
            if self.was_enabled {
                self.bass.reset();
                self.mid.reset();
                self.treble.reset();
                self.was_enabled = false;
            }
            return;
        }
        self.was_enabled = true;

        let bass_db = params.bass_db.clamp(-12.0, 12.0);
        let mid_db = params.mid_db.clamp(-12.0, 12.0);
        let treble_db = params.treble_db.clamp(-12.0, 12.0);

        if (bass_db - self.last_bass_db).abs() > 1e-4 {
            self.bass
                .set_low_shelf(self.sample_rate, 120.0, 0.707, bass_db as f64);
            self.last_bass_db = bass_db;
        }
        if (mid_db - self.last_mid_db).abs() > 1e-4 {
            self.mid
                .set_peaking(self.sample_rate, 800.0, 0.9, mid_db as f64);
            self.last_mid_db = mid_db;
        }
        if (treble_db - self.last_treble_db).abs() > 1e-4 {
            self.treble
                .set_high_shelf(self.sample_rate, 3200.0, 0.707, treble_db as f64);
            self.last_treble_db = treble_db;
        }

        // Fast-path when all bands are flat.
        if bass_db.abs() < 1e-4 && mid_db.abs() < 1e-4 && treble_db.abs() < 1e-4 {
            return;
        }

        for s in samples.iter_mut() {
            let mut x = *s as f64;
            x = self.bass.process(x);
            x = self.mid.process(x);
            x = self.treble.process(x);
            *s = x as f32;
        }
    }
}

// ============================================================================
// 3. Feedback Delay (Post-Cabinet)
// ============================================================================

/// Parameters for the post-cabinet [`DelayEffect`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DelayParams {
    pub enabled: bool,
    /// Delay time in milliseconds (`20.0..=1000.0`).
    pub time_ms: f32,
    /// Feedback amount (`0.0..=0.85`).
    pub feedback: f32,
    /// Wet/dry mix (`0.0..=1.0`).
    pub mix: f32,
}

impl Default for DelayParams {
    fn default() -> Self {
        Self {
            enabled: false,
            time_ms: 350.0,
            feedback: 0.35,
            mix: 0.25,
        }
    }
}

/// Real-time safe feedback delay with linear fractional interpolation and warm feedback damping.
pub struct DelayEffect {
    sample_rate: f32,
    buffer: Vec<f32>,
    write_pos: usize,
    smoothed_delay_samples: f32,
    lp_state: f32,
    lp_coeff: f32,
    was_enabled: bool,
}

impl DelayEffect {
    /// Pre-allocates the delay line off the audio thread for `sample_rate` Hz.
    pub fn new(sample_rate: u32) -> Self {
        let sr = sample_rate.max(8_000) as f32;
        let max_samples = ((MAX_DELAY_MS / 1000.0) * sr).ceil() as usize + 4;
        // One-pole lowpass at ~4.5 kHz in feedback loop for warm analog-style repeats.
        let lp_coeff = (-2.0 * std::f32::consts::PI * 4500.0 / sr).exp();
        Self {
            sample_rate: sr,
            buffer: vec![0.0_f32; max_samples],
            write_pos: 0,
            smoothed_delay_samples: (0.35 * sr).clamp(1.0, (max_samples - 2) as f32),
            lp_state: 0.0,
            lp_coeff,
            was_enabled: false,
        }
    }

    pub fn clear(&mut self) {
        self.buffer.fill(0.0);
        self.lp_state = 0.0;
    }

    /// Processes a mono block in-place with zero allocations.
    pub fn process_block(&mut self, samples: &mut [f32], params: DelayParams) {
        if !params.enabled {
            if self.was_enabled {
                self.clear();
                self.was_enabled = false;
            }
            return;
        }

        let buf_len = self.buffer.len();
        let max_delay = (buf_len - 2) as f32;
        let target_delay = (params.time_ms.clamp(10.0, MAX_DELAY_MS) * 0.001 * self.sample_rate)
            .clamp(1.0, max_delay);

        if !self.was_enabled {
            // Snap delay time immediately on enable so there's no pitch sweep from cold start.
            self.smoothed_delay_samples = target_delay;
            self.was_enabled = true;
        }

        let feedback = params.feedback.clamp(0.0, 0.88);
        let mix = params.mix.clamp(0.0, 1.0);
        let dry = 1.0 - mix * 0.5; // Keep dry strong while blending wet cleanly.
        let smooth_alpha = 0.002_f32;

        for s in samples.iter_mut() {
            let input = *s;
            self.smoothed_delay_samples +=
                smooth_alpha * (target_delay - self.smoothed_delay_samples);

            // Fractional read with linear interpolation
            let delay_s = self.smoothed_delay_samples;
            let delay_int = delay_s as usize;
            let frac = delay_s - delay_int as f32;

            let idx0 = (self.write_pos + buf_len - delay_int) % buf_len;
            let idx1 = if idx0 == 0 { buf_len - 1 } else { idx0 - 1 };
            let delayed = self.buffer[idx0] * (1.0 - frac) + self.buffer[idx1] * frac;

            // Gentle low-pass in feedback loop
            let damped = delayed * (1.0 - self.lp_coeff) + self.lp_state * self.lp_coeff;
            self.lp_state = if damped.abs() < 1e-20 { 0.0 } else { damped };

            let to_write = input + self.lp_state * feedback;
            self.buffer[self.write_pos] = if to_write.is_finite() { to_write } else { 0.0 };
            self.write_pos += 1;
            if self.write_pos >= buf_len {
                self.write_pos = 0;
            }

            *s = input * dry + delayed * mix;
        }
    }
}

// ============================================================================
// 4. Freeverb Reverb (Post-Cabinet)
// ============================================================================

/// Parameters for the post-cabinet [`ReverbEffect`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ReverbParams {
    pub enabled: bool,
    /// Room size / decay (`0.0..=1.0`).
    pub room_size: f32,
    /// High-frequency damping (`0.0..=1.0`).
    pub damping: f32,
    /// Wet/dry mix (`0.0..=1.0`).
    pub mix: f32,
}

impl Default for ReverbParams {
    fn default() -> Self {
        Self {
            enabled: false,
            room_size: 0.5,
            damping: 0.5,
            mix: 0.20,
        }
    }
}

/// Classic Jezar Freeverb tuning lengths at 44.1 kHz.
const COMB_TUNINGS_44K: [usize; 8] = [1116, 1188, 1277, 1356, 1422, 1491, 1557, 1617];
const ALLPASS_TUNINGS_44K: [usize; 4] = [556, 441, 341, 225];

struct CombFilter {
    buffer: Vec<f32>,
    idx: usize,
    filter_store: f32,
}

impl CombFilter {
    fn new(size: usize) -> Self {
        Self {
            buffer: vec![0.0; size.max(1)],
            idx: 0,
            filter_store: 0.0,
        }
    }

    fn clear(&mut self) {
        self.buffer.fill(0.0);
        self.filter_store = 0.0;
    }

    #[inline]
    fn process(&mut self, input: f32, feedback: f32, damp1: f32, damp2: f32) -> f32 {
        let output = self.buffer[self.idx];
        self.filter_store = output * damp2 + self.filter_store * damp1;
        if self.filter_store.abs() < 1e-20 {
            self.filter_store = 0.0;
        }
        self.buffer[self.idx] = input + self.filter_store * feedback;
        self.idx += 1;
        if self.idx >= self.buffer.len() {
            self.idx = 0;
        }
        output
    }
}

struct AllpassFilter {
    buffer: Vec<f32>,
    idx: usize,
}

impl AllpassFilter {
    fn new(size: usize) -> Self {
        Self {
            buffer: vec![0.0; size.max(1)],
            idx: 0,
        }
    }

    fn clear(&mut self) {
        self.buffer.fill(0.0);
    }

    #[inline]
    fn process(&mut self, input: f32) -> f32 {
        let buf_out = self.buffer[self.idx];
        let output = -input + buf_out;
        let next = input + buf_out * 0.5;
        self.buffer[self.idx] = if next.abs() < 1e-20 { 0.0 } else { next };
        self.idx += 1;
        if self.idx >= self.buffer.len() {
            self.idx = 0;
        }
        output
    }
}

/// Real-time safe Freeverb (8 parallel damped comb filters + 4 series allpass filters).
pub struct ReverbEffect {
    combs: [CombFilter; 8],
    allpasses: [AllpassFilter; 4],
    was_enabled: bool,
}

impl ReverbEffect {
    /// Pre-allocates all comb and allpass delay buffers off the audio thread.
    pub fn new(sample_rate: u32) -> Self {
        let scale = sample_rate.max(8_000) as f64 / 44_100.0;
        let combs = std::array::from_fn(|i| {
            let len = ((COMB_TUNINGS_44K[i] as f64) * scale).round() as usize;
            CombFilter::new(len)
        });
        let allpasses = std::array::from_fn(|i| {
            let len = ((ALLPASS_TUNINGS_44K[i] as f64) * scale).round() as usize;
            AllpassFilter::new(len)
        });
        Self {
            combs,
            allpasses,
            was_enabled: false,
        }
    }

    pub fn clear(&mut self) {
        for c in &mut self.combs {
            c.clear();
        }
        for a in &mut self.allpasses {
            a.clear();
        }
    }

    /// Processes a mono block in-place with zero allocations.
    pub fn process_block(&mut self, samples: &mut [f32], params: ReverbParams) {
        if !params.enabled {
            if self.was_enabled {
                self.clear();
                self.was_enabled = false;
            }
            return;
        }
        self.was_enabled = true;

        // Freeverb scaling constants (keep feedback safely below 1.0)
        const INPUT_GAIN: f32 = 0.015;
        let feedback = 0.70 + params.room_size.clamp(0.0, 1.0) * 0.26; // 0.70..=0.96
        let damp1 = params.damping.clamp(0.0, 1.0) * 0.45;
        let damp2 = 1.0 - damp1;
        let mix = params.mix.clamp(0.0, 1.0);
        let wet_gain = mix * 2.5;
        let dry_gain = 1.0 - mix * 0.5;

        for s in samples.iter_mut() {
            let dry = *s;
            let input = dry * INPUT_GAIN;

            let mut acc = 0.0_f32;
            for comb in &mut self.combs {
                acc += comb.process(input, feedback, damp1, damp2);
            }
            for ap in &mut self.allpasses {
                acc = ap.process(acc);
            }

            *s = dry * dry_gain + acc * wet_gain;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn noise_gate_attenuates_quiet_noise_and_opens_for_loud_signal() {
        let sr = 48_000;
        let mut gate = NoiseGate::new(sr);
        let params = NoiseGateParams {
            enabled: true,
            threshold_db: -40.0, // linear ~0.01
        };

        // Feed quiet noise (-60 dB = 0.001) for 200 ms -> gate should close
        let mut quiet = vec![0.001_f32; (sr as usize) / 5];
        gate.process_block(&mut quiet, params);
        assert!(
            quiet.last().unwrap().abs() < 1e-4,
            "expected gate closed, got {}",
            quiet.last().unwrap()
        );
        assert!(gate.current_gain() < 0.05);

        // Feed loud guitar note (0.2) for 20 ms -> gate should open quickly
        let mut loud = vec![0.2_f32; (sr as usize) / 50];
        gate.process_block(&mut loud, params);
        assert!(
            (*loud.last().unwrap() - 0.2).abs() < 0.01,
            "expected gate open, got {}",
            loud.last().unwrap()
        );
        assert!(gate.current_gain() > 0.95);
    }

    #[test]
    fn tone_stack_eq_flat_is_transparent_and_boost_increases_band_energy() {
        let sr = 48_000;
        let mut eq = ToneStackEq::new(sr);

        // Flat EQ should leave signal untouched
        let mut flat_buf = vec![0.25_f32; 256];
        eq.process_block(
            &mut flat_buf,
            EqParams {
                enabled: true,
                bass_db: 0.0,
                mid_db: 0.0,
                treble_db: 0.0,
            },
        );
        assert!(flat_buf.iter().all(|&s| (s - 0.25).abs() < 1e-6));

        // 800 Hz sine with +6 dB mid boost should roughly double amplitude (~2x)
        let mut sine: Vec<f32> = (0..4800)
            .map(|i| 0.2 * (2.0 * std::f32::consts::PI * 800.0 * i as f32 / sr as f32).sin())
            .collect();
        eq.process_block(
            &mut sine,
            EqParams {
                enabled: true,
                bass_db: 0.0,
                mid_db: 6.0,
                treble_db: 0.0,
            },
        );
        let peak_tail = sine[2400..].iter().map(|s| s.abs()).fold(0.0_f32, f32::max);
        assert!(
            peak_tail > 0.35 && peak_tail < 0.45,
            "expected ~0.40 peak with +6 dB mid boost, got {peak_tail}"
        );
    }

    #[test]
    fn delay_produces_timed_echo_and_decays_with_feedback() {
        let sr = 48_000;
        let mut delay = DelayEffect::new(sr);
        let params = DelayParams {
            enabled: true,
            time_ms: 100.0, // 4800 samples @ 48kHz
            feedback: 0.5,
            mix: 0.5,
        };

        let mut buf = vec![0.0_f32; 12_000];
        buf[0] = 1.0;
        delay.process_block(&mut buf, params);

        // Dry impulse at 0
        assert!(buf[0] > 0.5);
        // First echo around sample 4800
        let first_echo = buf[4798..=4802]
            .iter()
            .map(|s| s.abs())
            .fold(0.0_f32, f32::max);
        assert!(
            first_echo > 0.35,
            "expected first echo around sample 4800, got {first_echo}"
        );
        // Second echo around sample 9600 should be quieter than first
        let second_echo = buf[9598..=9602]
            .iter()
            .map(|s| s.abs())
            .fold(0.0_f32, f32::max);
        assert!(
            second_echo > 0.05 && second_echo < first_echo,
            "expected decaying second echo, first={first_echo}, second={second_echo}"
        );
    }

    #[test]
    fn reverb_produces_decaying_tail_and_remains_finite() {
        let sr = 48_000;
        let mut reverb = ReverbEffect::new(sr);
        let params = ReverbParams {
            enabled: true,
            room_size: 0.7,
            damping: 0.4,
            mix: 0.5,
        };

        let mut buf = vec![0.0_f32; 24_000];
        buf[0] = 1.0;
        reverb.process_block(&mut buf, params);

        assert!(buf.iter().all(|s| s.is_finite()));
        let tail_energy: f32 = buf[2000..10000].iter().map(|s| s * s).sum();
        assert!(
            tail_energy > 1e-4,
            "expected audible reverb tail, energy={tail_energy}"
        );
    }
}
