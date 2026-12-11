use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

/// Lock-free shared state between the audio thread and the main/UI thread.
///
/// All fields use atomic operations so the audio callbacks never block or allocate.
#[derive(Debug, Default)]
pub struct SharedState {
    /// Signals the application to keep running.
    pub running: AtomicBool,
    /// Number of input callbacks executed.
    pub input_callbacks: AtomicU64,
    /// Number of output callbacks executed.
    pub output_callbacks: AtomicU64,
    /// Peak absolute input amplitude on Ch1 (stored as IEEE-754 f32 bits; non-negative floats preserve order).
    pub ch1_peak_bits: AtomicU32,
    /// Peak absolute input amplitude on Ch2 (stored as IEEE-754 f32 bits).
    pub ch2_peak_bits: AtomicU32,
    /// Peak absolute output amplitude (stored as IEEE-754 f32 bits).
    pub output_peak_bits: AtomicU32,
    /// Number of samples dropped in the input callback because the ring buffer was full.
    pub buffer_overruns: AtomicU64,
    /// Number of samples filled with silence in the output callback because the ring buffer was empty.
    pub buffer_underruns: AtomicU64,
    /// Number of errors reported by the input stream callback.
    pub input_stream_errors: AtomicU64,
    /// Number of errors reported by the output stream callback.
    pub output_stream_errors: AtomicU64,
}

impl SharedState {
    pub fn new() -> Self {
        Self {
            running: AtomicBool::new(true),
            input_callbacks: AtomicU64::new(0),
            output_callbacks: AtomicU64::new(0),
            ch1_peak_bits: AtomicU32::new(0),
            ch2_peak_bits: AtomicU32::new(0),
            output_peak_bits: AtomicU32::new(0),
            buffer_overruns: AtomicU64::new(0),
            buffer_underruns: AtomicU64::new(0),
            input_stream_errors: AtomicU64::new(0),
            output_stream_errors: AtomicU64::new(0),
        }
    }

    #[inline]
    pub fn record_input_callback(&self, ch1_peak: f32, ch2_peak: f32) {
        self.input_callbacks.fetch_add(1, Ordering::Relaxed);
        update_atomic_peak(&self.ch1_peak_bits, ch1_peak);
        update_atomic_peak(&self.ch2_peak_bits, ch2_peak);
    }

    #[inline]
    pub fn record_output_callback(&self, out_peak: f32) {
        self.output_callbacks.fetch_add(1, Ordering::Relaxed);
        update_atomic_peak(&self.output_peak_bits, out_peak);
    }

    #[inline]
    pub fn record_overrun(&self) {
        self.buffer_overruns.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub fn record_underrun(&self) {
        self.buffer_underruns.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub fn record_input_error(&self) {
        self.input_stream_errors.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub fn record_output_error(&self) {
        self.output_stream_errors.fetch_add(1, Ordering::Relaxed);
    }

    /// Takes a snapshot and resets the interval peak meters.
    pub fn take_meter_snapshot(&self) -> StatsSnapshot {
        StatsSnapshot {
            input_callbacks: self.input_callbacks.load(Ordering::Relaxed),
            output_callbacks: self.output_callbacks.load(Ordering::Relaxed),
            ch1_peak: f32::from_bits(self.ch1_peak_bits.swap(0, Ordering::Relaxed)),
            ch2_peak: f32::from_bits(self.ch2_peak_bits.swap(0, Ordering::Relaxed)),
            output_peak: f32::from_bits(self.output_peak_bits.swap(0, Ordering::Relaxed)),
            overruns: self.buffer_overruns.load(Ordering::Relaxed),
            underruns: self.buffer_underruns.load(Ordering::Relaxed),
            input_errors: self.input_stream_errors.load(Ordering::Relaxed),
            output_errors: self.output_stream_errors.load(Ordering::Relaxed),
        }
    }
}

#[inline]
fn update_atomic_peak(target: &AtomicU32, peak: f32) {
    if peak.is_finite() && peak > 0.0 {
        target.fetch_max(peak.to_bits(), Ordering::Relaxed);
    }
}

#[derive(Debug, Clone, Copy)]
pub struct StatsSnapshot {
    pub input_callbacks: u64,
    pub output_callbacks: u64,
    pub ch1_peak: f32,
    pub ch2_peak: f32,
    pub output_peak: f32,
    pub overruns: u64,
    pub underruns: u64,
    pub input_errors: u64,
    pub output_errors: u64,
}
