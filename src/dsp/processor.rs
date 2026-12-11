/// Audio-thread DSP processing pipeline.
///
/// Phase 1: Clean passthrough with mandatory safety limiter (NaN/Inf guard + soft clip).
/// Phase 2+: Will host Input Gain -> NAM inference -> Cabinet IR -> Output Volume -> Safety Limiter.
#[derive(Debug, Default)]
pub struct Processor;

impl Processor {
    pub fn new() -> Self {
        Self
    }

    /// Processes a single mono sample on the audio thread.
    ///
    /// Real-time safe: zero allocations, zero locks, branch-light.
    #[inline]
    pub fn process_sample(&mut self, input: f32) -> f32 {
        safety_limit(input)
    }
}

/// Guards against NaN/Inf and softly limits the signal into `[-1.0, 1.0]`
/// to protect hearing and audio hardware (Requirement F-06).
#[inline]
pub fn safety_limit(sample: f32) -> f32 {
    if !sample.is_finite() {
        return 0.0;
    }
    // Transparent below 0.95; C1-smooth tanh knee between 0.95 and 1.0
    // so normal clean guitar signals pass uncolored while peaks are softly bounded.
    const THRESHOLD: f32 = 0.95;
    const HEADROOM: f32 = 1.0 - THRESHOLD;

    let abs = sample.abs();
    if abs <= THRESHOLD {
        sample
    } else {
        let excess = (abs - THRESHOLD) / HEADROOM;
        let limited = THRESHOLD + HEADROOM * excess.tanh();
        sample.signum() * limited.clamp(0.0, 1.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safety_limit_handles_non_finite_values() {
        assert_eq!(safety_limit(f32::NAN), 0.0);
        assert_eq!(safety_limit(f32::INFINITY), 0.0);
        assert_eq!(safety_limit(f32::NEG_INFINITY), 0.0);
    }

    #[test]
    fn safety_limit_preserves_normal_signals() {
        assert_eq!(safety_limit(0.0), 0.0);
        assert_eq!(safety_limit(0.5), 0.5);
        assert_eq!(safety_limit(-0.9), -0.9);
    }

    #[test]
    fn safety_limit_bounds_extreme_signals() {
        let high = safety_limit(10.0);
        assert!(high <= 1.0 && high > 0.95);
        let low = safety_limit(-10.0);
        assert!(low >= -1.0 && low < -0.95);
    }
}
