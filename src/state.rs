use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};

use atomic_float::AtomicF32;
use ringbuf::traits::{Consumer, Producer, Split};
use ringbuf::{HeapCons, HeapProd, HeapRb};

use crate::dsp::effects::{DelayParams, EqParams, MAX_DELAY_MS, NoiseGateParams, ReverbParams};
use crate::dsp::processor::{
    CabStage, DspParams, MAX_PEDAL_SLOTS, NamStage, PedalSlotParams, PedalStage,
};
use crate::recorder::engine::{RecorderCommand, RecorderRtParams};
use crate::recorder::metronome::{MetronomeParams, sanitize_bpm};
use crate::recorder::{PlaybackTrack, RecordingState, TimeSignature};

/// Default capacity of the lock-free model swap command and trash ring buffers.
pub const DSP_QUEUE_CAPACITY: usize = 32;

/// Lock-free commands sent from the UI/main thread to the audio thread.
///
/// Heavy model loading and prewarming happen off-thread; only ready-to-use boxed stages
/// cross the queue into the real-time callback.
pub enum DspCommand {
    /// Replace the active NAM amp model (`None` clears the model to clean passthrough).
    SetNam(Option<Box<NamStage>>),
    /// Replace the active cabinet IR stage (`None` clears the IR).
    SetCab(Option<Box<CabStage>>),
    /// Replace a pre-amp pedal/effector slot (`None` clears the slot).
    SetPedal {
        slot: usize,
        stage: Option<Box<PedalStage>>,
    },
    /// Swap two pre-amp pedal/effector slots in-place without allocating.
    SwapPedals(usize, usize),
    /// Lock-free recording, playback, or metronome transport command.
    Recorder(RecorderCommand),
}

/// Old DSP stages returned from the audio thread to the UI/main thread for safe deallocation.
///
/// The audio thread MUST NEVER drop boxed models or convolution engines directly.
#[allow(dead_code)]
pub enum DspTrash {
    Nam(Box<NamStage>),
    Cab(Box<CabStage>),
    Pedal(Box<PedalStage>),
    PlaybackTrack(Arc<PlaybackTrack>),
}

/// UI/main-thread endpoints of the lock-free model swap queues.
pub struct DspUiHandle {
    cmd_prod: HeapProd<DspCommand>,
    trash_cons: HeapCons<DspTrash>,
}

impl DspUiHandle {
    /// Sends a hot-swap command to the audio thread without blocking.
    pub fn send_command(&mut self, cmd: DspCommand) -> Result<(), DspCommand> {
        self.cmd_prod.try_push(cmd)
    }

    /// Safely drops all old DSP stages returned by the audio thread.
    ///
    /// Call periodically on the UI/main thread (e.g. every frame).
    pub fn drain_trash(&mut self) -> usize {
        let mut count = 0;
        while let Some(old_stage) = self.trash_cons.try_pop() {
            drop(old_stage);
            count += 1;
        }
        count
    }
}

/// Audio-thread endpoints of the lock-free model swap queues.
pub struct DspAudioHandle {
    pub cmd_cons: HeapCons<DspCommand>,
    pub trash_prod: HeapProd<DspTrash>,
}

/// Creates a paired `(DspUiHandle, DspAudioHandle)` for lock-free model hot-swapping.
pub fn create_dsp_queues(capacity: usize) -> (DspUiHandle, DspAudioHandle) {
    let cap = capacity.max(4);
    let (cmd_prod, cmd_cons) = HeapRb::<DspCommand>::new(cap).split();
    let (trash_prod, trash_cons) = HeapRb::<DspTrash>::new(cap).split();
    (
        DspUiHandle {
            cmd_prod,
            trash_cons,
        },
        DspAudioHandle {
            cmd_cons,
            trash_prod,
        },
    )
}

#[derive(Debug)]
struct PedalSlotAtomics {
    enabled: AtomicBool,
    level_db: AtomicF32,
    mix: AtomicF32,
}

impl PedalSlotAtomics {
    fn new() -> Self {
        let defaults = PedalSlotParams::default();
        Self {
            enabled: AtomicBool::new(defaults.enabled),
            level_db: AtomicF32::new(defaults.level_db),
            mix: AtomicF32::new(defaults.mix),
        }
    }

    #[inline]
    fn read(&self) -> PedalSlotParams {
        PedalSlotParams {
            enabled: self.enabled.load(Ordering::Relaxed),
            level_db: self.level_db.load(Ordering::Relaxed),
            mix: self.mix.load(Ordering::Relaxed),
        }
    }
}

/// Lock-free shared state between the audio thread and the main/UI thread.
///
/// All fields use atomic operations so the audio callbacks never block or allocate.
#[derive(Debug)]
pub struct SharedState {
    /// Signals the application to keep running.
    pub running: AtomicBool,

    // --- Real-time DSP parameters (written by CLI/UI, read by audio thread) ---
    /// Input gain in dB.
    input_gain_db: AtomicF32,
    /// Output volume in dB.
    output_volume_db: AtomicF32,
    /// When true, bypasses the NAM amp model.
    amp_bypass: AtomicBool,
    /// When true, bypasses the cabinet IR convolution.
    ir_bypass: AtomicBool,

    // --- Phase 5 Pre-Amp External Pedal / Effector Slots ---
    pedals: [PedalSlotAtomics; MAX_PEDAL_SLOTS],

    // --- Phase 4 Effects & Tuner parameters ---
    gate_enabled: AtomicBool,
    gate_threshold_db: AtomicF32,
    gate_gain: AtomicF32,

    eq_enabled: AtomicBool,
    eq_bass_db: AtomicF32,
    eq_mid_db: AtomicF32,
    eq_treble_db: AtomicF32,

    delay_enabled: AtomicBool,
    delay_time_ms: AtomicF32,
    delay_feedback: AtomicF32,
    delay_mix: AtomicF32,

    reverb_enabled: AtomicBool,
    reverb_room_size: AtomicF32,
    reverb_damping: AtomicF32,
    reverb_mix: AtomicF32,

    tuner_enabled: AtomicBool,

    // --- Recorder, Playback & Metronome parameters (written by UI, read by audio thread) ---
    metronome_enabled: AtomicBool,
    metronome_bpm: AtomicF32,
    metronome_beats_per_bar: AtomicU8,
    metronome_beat_unit: AtomicU8,
    metronome_volume: AtomicF32,
    metronome_sync_to_track: AtomicBool,
    playback_volume: AtomicF32,
    playback_muted: AtomicBool,
    playback_loop: AtomicBool,

    // --- Recorder, Playback & Metronome telemetry (written by audio thread, read by UI) ---
    recording_state: AtomicU8,
    count_in_beats_remaining: AtomicU32,
    recorded_samples: AtomicU64,
    recording_peak: AtomicF32,
    recording_dropped_samples: AtomicU64,
    playback_playing: AtomicBool,
    playback_position_samples: AtomicU64,
    playback_total_samples: AtomicU64,
    playback_peak: AtomicF32,
    metronome_current_beat: AtomicU32,
    metronome_beat_counter: AtomicU64,

    // --- Audio stream counters & meters (written by audio thread, read by UI/monitor) ---
    /// Number of input callbacks executed.
    pub input_callbacks: AtomicU64,
    /// Number of output callbacks executed.
    pub output_callbacks: AtomicU64,
    /// Peak absolute input amplitude on Ch1.
    ch1_peak: AtomicF32,
    /// Peak absolute input amplitude on Ch2.
    ch2_peak: AtomicF32,
    /// Peak absolute input amplitude on the currently selected input channel.
    selected_in_peak: AtomicF32,
    /// Peak absolute output amplitude (post-limiter).
    output_peak: AtomicF32,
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
            input_gain_db: AtomicF32::new(0.0),
            output_volume_db: AtomicF32::new(0.0),
            amp_bypass: AtomicBool::new(false),
            ir_bypass: AtomicBool::new(false),
            pedals: std::array::from_fn(|_| PedalSlotAtomics::new()),
            gate_enabled: AtomicBool::new(false),
            gate_threshold_db: AtomicF32::new(-50.0),
            gate_gain: AtomicF32::new(1.0),
            eq_enabled: AtomicBool::new(false),
            eq_bass_db: AtomicF32::new(0.0),
            eq_mid_db: AtomicF32::new(0.0),
            eq_treble_db: AtomicF32::new(0.0),
            delay_enabled: AtomicBool::new(false),
            delay_time_ms: AtomicF32::new(350.0),
            delay_feedback: AtomicF32::new(0.35),
            delay_mix: AtomicF32::new(0.25),
            reverb_enabled: AtomicBool::new(false),
            reverb_room_size: AtomicF32::new(0.5),
            reverb_damping: AtomicF32::new(0.5),
            reverb_mix: AtomicF32::new(0.2),
            tuner_enabled: AtomicBool::new(false),
            metronome_enabled: AtomicBool::new(false),
            metronome_bpm: AtomicF32::new(120.0),
            metronome_beats_per_bar: AtomicU8::new(4),
            metronome_beat_unit: AtomicU8::new(4),
            metronome_volume: AtomicF32::new(0.65),
            metronome_sync_to_track: AtomicBool::new(true),
            playback_volume: AtomicF32::new(0.85),
            playback_muted: AtomicBool::new(false),
            playback_loop: AtomicBool::new(false),
            recording_state: AtomicU8::new(RecordingState::Idle as u8),
            count_in_beats_remaining: AtomicU32::new(0),
            recorded_samples: AtomicU64::new(0),
            recording_peak: AtomicF32::new(0.0),
            recording_dropped_samples: AtomicU64::new(0),
            playback_playing: AtomicBool::new(false),
            playback_position_samples: AtomicU64::new(0),
            playback_total_samples: AtomicU64::new(0),
            playback_peak: AtomicF32::new(0.0),
            metronome_current_beat: AtomicU32::new(1),
            metronome_beat_counter: AtomicU64::new(0),
            input_callbacks: AtomicU64::new(0),
            output_callbacks: AtomicU64::new(0),
            ch1_peak: AtomicF32::new(0.0),
            ch2_peak: AtomicF32::new(0.0),
            selected_in_peak: AtomicF32::new(0.0),
            output_peak: AtomicF32::new(0.0),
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
        self.input_gain_db.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn set_input_gain_db(&self, db: f32) {
        self.input_gain_db
            .store(db.clamp(-48.0, 48.0), Ordering::Relaxed);
    }

    #[inline]
    pub fn output_volume_db(&self) -> f32 {
        self.output_volume_db.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn set_output_volume_db(&self, db: f32) {
        self.output_volume_db
            .store(db.clamp(-60.0, 24.0), Ordering::Relaxed);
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

    // --- Phase 5 Pedal Slots ---
    #[inline]
    pub fn set_pedal_enabled(&self, slot: usize, enabled: bool) {
        if let Some(p) = self.pedals.get(slot) {
            p.enabled.store(enabled, Ordering::Relaxed);
        }
    }

    #[inline]
    pub fn set_pedal_level_db(&self, slot: usize, db: f32) {
        if let Some(p) = self.pedals.get(slot) {
            p.level_db.store(db.clamp(-24.0, 24.0), Ordering::Relaxed);
        }
    }

    #[inline]
    pub fn set_pedal_mix(&self, slot: usize, mix: f32) {
        if let Some(p) = self.pedals.get(slot) {
            p.mix.store(mix.clamp(0.0, 1.0), Ordering::Relaxed);
        }
    }

    // --- Noise Gate ---
    #[inline]
    pub fn set_gate_enabled(&self, enabled: bool) {
        self.gate_enabled.store(enabled, Ordering::Relaxed);
    }

    #[inline]
    pub fn set_gate_threshold_db(&self, db: f32) {
        self.gate_threshold_db
            .store(db.clamp(-80.0, -6.0), Ordering::Relaxed);
    }

    #[inline]
    pub fn gate_gain(&self) -> f32 {
        self.gate_gain.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn set_gate_gain(&self, gain: f32) {
        self.gate_gain
            .store(gain.clamp(0.0, 1.0), Ordering::Relaxed);
    }

    // --- 3-Band EQ ---
    #[inline]
    pub fn set_eq_enabled(&self, enabled: bool) {
        self.eq_enabled.store(enabled, Ordering::Relaxed);
    }

    #[inline]
    pub fn set_eq_bass_db(&self, db: f32) {
        self.eq_bass_db
            .store(db.clamp(-12.0, 12.0), Ordering::Relaxed);
    }

    #[inline]
    pub fn set_eq_mid_db(&self, db: f32) {
        self.eq_mid_db
            .store(db.clamp(-12.0, 12.0), Ordering::Relaxed);
    }

    #[inline]
    pub fn set_eq_treble_db(&self, db: f32) {
        self.eq_treble_db
            .store(db.clamp(-12.0, 12.0), Ordering::Relaxed);
    }

    // --- Delay ---
    #[inline]
    pub fn set_delay_enabled(&self, enabled: bool) {
        self.delay_enabled.store(enabled, Ordering::Relaxed);
    }

    #[inline]
    pub fn set_delay_time_ms(&self, ms: f32) {
        self.delay_time_ms
            .store(ms.clamp(20.0, MAX_DELAY_MS), Ordering::Relaxed);
    }

    #[inline]
    pub fn set_delay_feedback(&self, feedback: f32) {
        self.delay_feedback
            .store(feedback.clamp(0.0, 0.85), Ordering::Relaxed);
    }

    #[inline]
    pub fn set_delay_mix(&self, mix: f32) {
        self.delay_mix.store(mix.clamp(0.0, 1.0), Ordering::Relaxed);
    }

    // --- Reverb ---
    #[inline]
    pub fn set_reverb_enabled(&self, enabled: bool) {
        self.reverb_enabled.store(enabled, Ordering::Relaxed);
    }

    #[inline]
    pub fn set_reverb_room_size(&self, size: f32) {
        self.reverb_room_size
            .store(size.clamp(0.0, 1.0), Ordering::Relaxed);
    }

    #[inline]
    pub fn set_reverb_damping(&self, damping: f32) {
        self.reverb_damping
            .store(damping.clamp(0.0, 1.0), Ordering::Relaxed);
    }

    #[inline]
    pub fn set_reverb_mix(&self, mix: f32) {
        self.reverb_mix
            .store(mix.clamp(0.0, 1.0), Ordering::Relaxed);
    }

    // --- Tuner ---
    #[inline]
    pub fn tuner_enabled(&self) -> bool {
        self.tuner_enabled.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn set_tuner_enabled(&self, enabled: bool) {
        self.tuner_enabled.store(enabled, Ordering::Relaxed);
    }

    // --- Recorder, Playback & Metronome ---
    #[inline]
    pub fn set_metronome_enabled(&self, enabled: bool) {
        self.metronome_enabled.store(enabled, Ordering::Relaxed);
    }

    #[inline]
    pub fn set_metronome_bpm(&self, bpm: f32) {
        self.metronome_bpm
            .store(sanitize_bpm(bpm), Ordering::Relaxed);
    }

    #[inline]
    pub fn set_metronome_time_signature(&self, ts: TimeSignature) {
        let s = ts.sanitized();
        self.metronome_beats_per_bar
            .store(s.beats_per_bar, Ordering::Relaxed);
        self.metronome_beat_unit
            .store(s.beat_unit, Ordering::Relaxed);
    }

    #[inline]
    pub fn set_metronome_volume(&self, vol: f32) {
        self.metronome_volume
            .store(vol.clamp(0.0, 1.5), Ordering::Relaxed);
    }

    #[inline]
    pub fn set_metronome_sync_to_track(&self, sync: bool) {
        self.metronome_sync_to_track.store(sync, Ordering::Relaxed);
    }

    #[inline]
    pub fn set_playback_volume(&self, vol: f32) {
        self.playback_volume
            .store(vol.clamp(0.0, 1.5), Ordering::Relaxed);
    }

    #[inline]
    pub fn set_playback_muted(&self, muted: bool) {
        self.playback_muted.store(muted, Ordering::Relaxed);
    }

    #[inline]
    pub fn set_playback_loop(&self, enabled: bool) {
        self.playback_loop.store(enabled, Ordering::Relaxed);
    }

    #[inline]
    pub fn read_recorder_params(&self) -> RecorderRtParams {
        RecorderRtParams {
            metronome: MetronomeParams {
                enabled: self.metronome_enabled.load(Ordering::Relaxed),
                bpm: self.metronome_bpm.load(Ordering::Relaxed),
                time_signature: TimeSignature {
                    beats_per_bar: self.metronome_beats_per_bar.load(Ordering::Relaxed),
                    beat_unit: self.metronome_beat_unit.load(Ordering::Relaxed),
                }
                .sanitized(),
                volume: self.metronome_volume.load(Ordering::Relaxed),
            },
            playback_volume: self.playback_volume.load(Ordering::Relaxed),
            playback_muted: self.playback_muted.load(Ordering::Relaxed),
            playback_loop: self.playback_loop.load(Ordering::Relaxed),
            metronome_sync_to_track: self.metronome_sync_to_track.load(Ordering::Relaxed),
        }
    }

    #[inline]
    pub fn recording_state(&self) -> RecordingState {
        RecordingState::from_u8(self.recording_state.load(Ordering::Relaxed))
    }

    #[inline]
    pub fn set_recording_state(&self, state: RecordingState) {
        self.recording_state.store(state as u8, Ordering::Relaxed);
    }

    #[inline]
    pub fn count_in_beats_remaining(&self) -> u32 {
        self.count_in_beats_remaining.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn set_count_in_beats_remaining(&self, beats: u32) {
        self.count_in_beats_remaining
            .store(beats, Ordering::Relaxed);
    }

    #[inline]
    pub fn recorded_samples(&self) -> u64 {
        self.recorded_samples.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn set_recorded_samples(&self, samples: u64) {
        self.recorded_samples.store(samples, Ordering::Relaxed);
    }

    #[inline]
    pub fn update_recording_peak(&self, peak: f32) {
        update_atomic_peak(&self.recording_peak, peak);
    }

    #[inline]
    pub fn take_recording_peak(&self) -> f32 {
        self.recording_peak.swap(0.0, Ordering::Relaxed)
    }

    #[inline]
    pub fn record_recording_dropped(&self, count: u64) {
        self.recording_dropped_samples
            .fetch_add(count, Ordering::Relaxed);
    }

    #[inline]
    pub fn recording_dropped_samples(&self) -> u64 {
        self.recording_dropped_samples.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn reset_recording_dropped(&self) {
        self.recording_dropped_samples.store(0, Ordering::Relaxed);
    }

    #[inline]
    pub fn playback_playing(&self) -> bool {
        self.playback_playing.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn set_playback_playing(&self, playing: bool) {
        self.playback_playing.store(playing, Ordering::Relaxed);
    }

    #[inline]
    pub fn playback_position_samples(&self) -> u64 {
        self.playback_position_samples.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn set_playback_position_samples(&self, pos: u64) {
        self.playback_position_samples.store(pos, Ordering::Relaxed);
    }

    #[inline]
    pub fn set_playback_total_samples(&self, total: u64) {
        self.playback_total_samples.store(total, Ordering::Relaxed);
    }

    #[inline]
    pub fn update_playback_peak(&self, peak: f32) {
        update_atomic_peak(&self.playback_peak, peak);
    }

    #[inline]
    pub fn take_playback_peak(&self) -> f32 {
        self.playback_peak.swap(0.0, Ordering::Relaxed)
    }

    #[inline]
    pub fn record_metronome_beat(&self, beat_in_bar: u32) {
        self.metronome_current_beat
            .store(beat_in_bar, Ordering::Relaxed);
        self.metronome_beat_counter.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub fn metronome_beat_state(&self) -> (u32, u64) {
        (
            self.metronome_current_beat.load(Ordering::Relaxed),
            self.metronome_beat_counter.load(Ordering::Relaxed),
        )
    }

    /// Reads a consistent snapshot of all real-time DSP parameters for one audio block.
    #[inline]
    pub fn read_dsp_params(&self) -> DspParams {
        DspParams {
            input_gain_db: self.input_gain_db(),
            output_volume_db: self.output_volume_db(),
            amp_bypass: self.amp_bypass(),
            ir_bypass: self.ir_bypass(),
            pedals: std::array::from_fn(|i| self.pedals[i].read()),
            gate: NoiseGateParams {
                enabled: self.gate_enabled.load(Ordering::Relaxed),
                threshold_db: self.gate_threshold_db.load(Ordering::Relaxed),
            },
            eq: EqParams {
                enabled: self.eq_enabled.load(Ordering::Relaxed),
                bass_db: self.eq_bass_db.load(Ordering::Relaxed),
                mid_db: self.eq_mid_db.load(Ordering::Relaxed),
                treble_db: self.eq_treble_db.load(Ordering::Relaxed),
            },
            delay: DelayParams {
                enabled: self.delay_enabled.load(Ordering::Relaxed),
                time_ms: self.delay_time_ms.load(Ordering::Relaxed),
                feedback: self.delay_feedback.load(Ordering::Relaxed),
                mix: self.delay_mix.load(Ordering::Relaxed),
            },
            reverb: ReverbParams {
                enabled: self.reverb_enabled.load(Ordering::Relaxed),
                room_size: self.reverb_room_size.load(Ordering::Relaxed),
                damping: self.reverb_damping.load(Ordering::Relaxed),
                mix: self.reverb_mix.load(Ordering::Relaxed),
            },
        }
    }

    #[inline]
    pub fn record_input_callback(&self, ch1_peak: f32, ch2_peak: f32, selected_in_peak: f32) {
        self.input_callbacks.fetch_add(1, Ordering::Relaxed);
        update_atomic_peak(&self.ch1_peak, ch1_peak);
        update_atomic_peak(&self.ch2_peak, ch2_peak);
        update_atomic_peak(&self.selected_in_peak, selected_in_peak);
    }

    #[inline]
    pub fn record_output_callback(&self, out_peak: f32, elapsed_us: u64, block_frames: usize) {
        self.output_callbacks.fetch_add(1, Ordering::Relaxed);
        update_atomic_peak(&self.output_peak, out_peak);
        self.dsp_time_sum_us
            .fetch_add(elapsed_us, Ordering::Relaxed);
        self.dsp_time_max_us
            .fetch_max(elapsed_us, Ordering::Relaxed);
        self.dsp_time_count.fetch_add(1, Ordering::Relaxed);
        self.last_block_frames.store(
            block_frames.min(u32::MAX as usize) as u32,
            Ordering::Relaxed,
        );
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

    /// Resets cumulative xrun and stream error counters (e.g. on user request or reconnect).
    pub fn reset_counters(&self) {
        self.buffer_overruns.store(0, Ordering::Relaxed);
        self.buffer_underruns.store(0, Ordering::Relaxed);
        self.input_stream_errors.store(0, Ordering::Relaxed);
        self.output_stream_errors.store(0, Ordering::Relaxed);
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
            ch1_peak: self.ch1_peak.swap(0.0, Ordering::Relaxed),
            ch2_peak: self.ch2_peak.swap(0.0, Ordering::Relaxed),
            selected_in_peak: self.selected_in_peak.swap(0.0, Ordering::Relaxed),
            output_peak: self.output_peak.swap(0.0, Ordering::Relaxed),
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
fn update_atomic_peak(target: &AtomicF32, peak: f32) {
    if peak.is_finite() && peak > 0.0 {
        target.fetch_max(peak, Ordering::Relaxed);
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct StatsSnapshot {
    pub input_callbacks: u64,
    pub output_callbacks: u64,
    pub ch1_peak: f32,
    pub ch2_peak: f32,
    pub selected_in_peak: f32,
    pub output_peak: f32,
    pub overruns: u64,
    pub underruns: u64,
    pub input_errors: u64,
    pub output_errors: u64,
    pub dsp_avg_us: f64,
    pub dsp_max_us: u64,
    pub block_frames: u32,
}
