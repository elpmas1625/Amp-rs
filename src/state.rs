use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

/// Lock-free shared state between the audio thread and the main/UI thread.
///
/// All fields use atomic operations so the audio callbacks never block or allocate.
#[derive(Debug)]
pub struct SharedState {
    /// Signals the application to keep running.
    pub running: AtomicBool,

    // --- Real-time DSP parameters (written by CLI/UI, read by audio thread) ---
    /// Input gain in dB (stored as f32 bits).
    input_gain_db_bits: AtomicU32,
    /// Output volume in dB (stored as f32 bits).
    output_volume_db_bits: AtomicU32,
    /// When true, bypasses the NAM amp model.
    amp_bypass: AtomicBool,
    /// When true, bypasses the cabinet IR convolution.
    ir_bypass: AtomicBool,

    // --- Audio stream counters & meters (written by audio thread, read by UI/monitor) ---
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

    // --- DSP block timing telemetry (microseconds per output callback) ---
    dsp_time_sum_us: AtomicU64,
    dsp_time_max_us: AtomicU64,
    dsp_time_count: AtomicU64,
    last_block_frames: AtomicU32,
}

impl Default for SharedState {
    fn default() -> Self {
        Self::new()
    }
}

impl SharedState {
    pub fn new() -> Self {
        Self {
            running: AtomicBool::new(true),
            input_gain_db_bits: AtomicU32::new(0.0_f32.to_bits()),
            output_volume_db_bits: AtomicU32::new(0.0_f32.to_bits()),
            amp_bypass: AtomicBool::new(false),
            ir_bypass: AtomicBool::new(false),
            input_callbacks: AtomicU64::new(0),
            output_callbacks: AtomicU64::new(0),
            ch1_peak_bits: AtomicU32::new(0),
            ch2_peak_bits: AtomicU32::new(0),
            output_peak_bits: AtomicU32::new(0),
            buffer_overruns: AtomicU64::new(0),
            buffer_underruns: AtomicU64::new(0),
            input_stream_errors: AtomicU64::new(0),
            output_stream_errors: AtomicU64::new(0),
            dsp_time_sum_us: AtomicU64::new(0),
            dsp_time_max_us: AtomicU64::new(0),
            dsp_time_count: AtomicU64::new(0),
            last_block_frames: AtomicU32::new(0),
        }
    }

    #[inline]
    pub fn input_gain_db(&self) -> f32 {
        f32::from_bits(self.input_gain_db_bits.load(Ordering::Relaxed))
    }

    #[inline]
    pub fn set_input_gain_db(&self, db: f32) {
        self.input_gain_db_bits
            .store(db.clamp(-48.0, 48.0).to_bits(), Ordering::Relaxed);
    }

    #[inline]
    pub fn output_volume_db(&self) -> f32 {
        f32::from_bits(self.output_volume_db_bits.load(Ordering::Relaxed))
    }

    #[inline]
    pub fn set_output_volume_db(&self, db: f32) {
        self.output_volume_db_bits
            .store(db.clamp(-60.0, 24.0).to_bits(), Ordering::Relaxed);
    }

    #[inline]
    pub fn amp_bypass(&self) -> bool {
        self.amp_bypass.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn set_amp_bypass(&self, bypass: bool) {
        self.amp_bypass.store(bypass, Ordering::Relaxed);
    }

    #[inline]
    pub fn ir_bypass(&self) -> bool {
        self.ir_bypass.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn set_ir_bypass(&self, bypass: bool) {
        self.ir_bypass.store(bypass, Ordering::Relaxed);
    }

    #[inline]
    pub fn record_input_callback(&self, ch1_peak: f32, ch2_peak: f32) {
        self.input_callbacks.fetch_add(1, Ordering::Relaxed);
        update_atomic_peak(&self.ch1_peak_bits, ch1_peak);
        update_atomic_peak(&self.ch2_peak_bits, ch2_peak);
    }

    #[inline]
    pub fn record_output_callback(&self, out_peak: f32, elapsed_us: u64, block_frames: usize) {
        self.output_callbacks.fetch_add(1, Ordering::Relaxed);
        update_atomic_peak(&self.output_peak_bits, out_peak);
        self.dsp_time_sum_us.fetch_add(elapsed_us, Ordering::Relaxed);
        self.dsp_time_max_us.fetch_max(elapsed_us, Ordering::Relaxed);
        self.dsp_time_count.fetch_add(1, Ordering::Relaxed);
        self.last_block_frames
            .store(block_frames.min(u32::MAX as usize) as u32, Ordering::Relaxed);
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

    /// Takes a snapshot and resets the interval peak meters and DSP timing window.
    pub fn take_meter_snapshot(&self) -> StatsSnapshot {
        let time_sum = self.dsp_time_sum_us.swap(0, Ordering::Relaxed);
        let time_max = self.dsp_time_max_us.swap(0, Ordering::Relaxed);
        let time_count = self.dsp_time_count.swap(0, Ordering::Relaxed);
        let dsp_avg_us = if time_count > 0 {
            time_sum as f64 / time_count as f64
        } else {
            0.0
        };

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
            dsp_avg_us,
            dsp_max_us: time_max,
            block_frames: self.last_block_frames.load(Ordering::Relaxed),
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
    pub dsp_avg_us: f64,
    pub dsp_max_us: u64,
    pub block_frames: u32,
}
