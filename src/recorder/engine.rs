//! Real-time recording/playback/metronome mixer engine and dedicated background WAV writer worker.
//!
//! Real-time audio callback contract:
//! - [`RecorderAudioEngine::process_post_dsp`] executes inside the audio output callback.
//! - Zero heap allocations, zero locks, zero file I/O.
//! - Recording taps ONLY the post-DSP guitar mono buffer BEFORE mixing playback or metronome.
//! - Old `Arc<PlaybackTrack>` values are returned via `DspTrash` to be dropped on the UI thread.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use ringbuf::traits::{Consumer, Producer};
use ringbuf::{HeapCons, HeapProd};
use tracing::{error, info, warn};

use crate::dsp::processor::safety_limit;
use crate::recorder::metronome::{MetronomeParams, MetronomeSynth, sanitize_bpm};
use crate::recorder::wav::{StreamingWavWriter, save_sidecar_metadata};
use crate::recorder::{PlaybackTrack, RecordingMetadata, RecordingState, TimeSignature};
use crate::state::{DspTrash, SharedState};

/// Commands sent from the UI thread to the audio-thread [`RecorderAudioEngine`].
pub enum RecorderCommand {
    /// Start recording (optionally with `count_in_bars` bars of count-in clicks first).
    StartRecording {
        bpm: f32,
        time_signature: TimeSignature,
        count_in_bars: u8,
    },
    /// Stop active recording or cancel an in-progress count-in.
    StopRecording,
    /// Load or clear the active playback track buffer (old track returned via `DspTrash`).
    LoadTrack(Option<Arc<PlaybackTrack>>),
    /// Start or resume playback from the current playhead.
    PlayTrack,
    /// Pause playback at the current playhead.
    PauseTrack,
    /// Stop playback and rewind playhead to 0.
    StopTrack,
    /// Seek playback to an exact sample index.
    SeekTrack(usize),
    /// Start playback with a signed sample offset (for YouTube sync alignment).
    /// - Positive offset: start `offset` samples into the track.
    /// - Negative offset: wait `|offset|` samples before starting sample 0.
    StartSyncedPlayback { offset_samples: isize },
}

/// Real-time parameters snapshotted once per audio block for the recorder/player/metronome.
#[derive(Debug, Clone, Copy)]
pub struct RecorderRtParams {
    pub metronome: MetronomeParams,
    pub playback_volume: f32,
    pub playback_muted: bool,
    pub playback_loop: bool,
    /// When true, playback uses the track's recorded BPM/time signature if available.
    pub metronome_sync_to_track: bool,
}

impl Default for RecorderRtParams {
    fn default() -> Self {
        Self {
            metronome: MetronomeParams::default(),
            playback_volume: 0.85,
            playback_muted: false,
            playback_loop: false,
            metronome_sync_to_track: true,
        }
    }
}

/// Audio-thread recording, playback, and metronome engine.
///
/// Owns the SPSC recording producer (`rec_prod`) and the immutable playback track `Arc`.
pub struct RecorderAudioEngine {
    rec_prod: HeapProd<f32>,
    metronome: MetronomeSynth,

    // Recording state
    rec_state: RecordingState,
    rec_bpm: f32,
    rec_time_sig: TimeSignature,
    count_in_total_samples: u64,
    count_in_elapsed_samples: u64,
    recorded_samples: u64,

    // Playback state
    track: Option<Arc<PlaybackTrack>>,
    playing: bool,
    playhead: usize,
    /// Pre-roll delay samples before starting sample 0 (used for negative YouTube sync offset).
    playback_delay_samples: usize,
}

impl RecorderAudioEngine {
    pub fn new(sample_rate: u32, rec_prod: HeapProd<f32>) -> Self {
        let sr = sample_rate.max(8_000);
        Self {
            rec_prod,
            metronome: MetronomeSynth::new(sr),
            rec_state: RecordingState::Idle,
            rec_bpm: 120.0,
            rec_time_sig: TimeSignature::FOUR_FOUR,
            count_in_total_samples: 0,
            count_in_elapsed_samples: 0,
            recorded_samples: 0,
            track: None,
            playing: false,
            playhead: 0,
            playback_delay_samples: 0,
        }
    }

    /// Applies a lock-free command on the audio thread.
    pub fn apply_command(
        &mut self,
        cmd: RecorderCommand,
        trash_prod: &mut HeapProd<DspTrash>,
        state: &SharedState,
    ) {
        match cmd {
            RecorderCommand::StartRecording {
                bpm,
                time_signature,
                count_in_bars,
            } => {
                let sanitized_bpm = sanitize_bpm(bpm);
                let sanitized_ts = time_signature.sanitized();
                self.rec_bpm = sanitized_bpm;
                self.rec_time_sig = sanitized_ts;
                self.recorded_samples = 0;
                self.count_in_elapsed_samples = 0;
                self.metronome.reset_sync_tracker();

                if count_in_bars > 0 {
                    let spb = self.metronome.samples_per_beat(sanitized_bpm, sanitized_ts);
                    let total_beats = (count_in_bars as u64) * (sanitized_ts.beats_per_bar as u64);
                    self.count_in_total_samples =
                        ((total_beats as f64) * spb).round().max(1.0) as u64;
                    self.rec_state = RecordingState::CountIn;
                    state.set_count_in_beats_remaining(total_beats as u32);
                } else {
                    self.count_in_total_samples = 0;
                    self.rec_state = RecordingState::Recording;
                    state.set_count_in_beats_remaining(0);
                }
                state.set_recording_state(self.rec_state);
                state.set_recorded_samples(0);
            }
            RecorderCommand::StopRecording => {
                self.rec_state = RecordingState::Idle;
                self.count_in_total_samples = 0;
                self.count_in_elapsed_samples = 0;
                state.set_recording_state(RecordingState::Idle);
                state.set_count_in_beats_remaining(0);
            }
            RecorderCommand::LoadTrack(new_track) => {
                self.playing = false;
                self.playhead = 0;
                self.playback_delay_samples = 0;
                self.metronome.reset_sync_tracker();
                let total = new_track.as_ref().map(|t| t.samples.len()).unwrap_or(0);
                if let Some(old) = std::mem::replace(&mut self.track, new_track) {
                    let _ = trash_prod.try_push(DspTrash::PlaybackTrack(old));
                }
                state.set_playback_playing(false);
                state.set_playback_position_samples(0);
                state.set_playback_total_samples(total as u64);
            }
            RecorderCommand::PlayTrack => {
                if let Some(ref track) = self.track
                    && !track.samples.is_empty()
                {
                    if self.playhead >= track.samples.len() {
                        self.playhead = 0;
                    }
                    self.playback_delay_samples = 0;
                    self.playing = true;
                    self.metronome.reset_sync_tracker();
                    state.set_playback_playing(true);
                }
            }
            RecorderCommand::PauseTrack => {
                self.playing = false;
                self.playback_delay_samples = 0;
                state.set_playback_playing(false);
            }
            RecorderCommand::StopTrack => {
                self.playing = false;
                self.playhead = 0;
                self.playback_delay_samples = 0;
                self.metronome.reset_sync_tracker();
                state.set_playback_playing(false);
                state.set_playback_position_samples(0);
            }
            RecorderCommand::SeekTrack(pos) => {
                let total = self.track.as_ref().map(|t| t.samples.len()).unwrap_or(0);
                self.playhead = pos.min(total);
                self.playback_delay_samples = 0;
                self.metronome.reset_sync_tracker();
                state.set_playback_position_samples(self.playhead as u64);
            }
            RecorderCommand::StartSyncedPlayback { offset_samples } => {
                if let Some(ref track) = self.track
                    && !track.samples.is_empty()
                {
                    if offset_samples >= 0 {
                        self.playhead = (offset_samples as usize).min(track.samples.len());
                        self.playback_delay_samples = 0;
                    } else {
                        self.playhead = 0;
                        self.playback_delay_samples = offset_samples.unsigned_abs();
                    }
                    self.playing = true;
                    self.metronome.reset_sync_tracker();
                    state.set_playback_playing(true);
                    state.set_playback_position_samples(self.playhead as u64);
                }
            }
        }
    }

    /// Processes one block of post-DSP guitar audio:
    /// 1. Taps ONLY the clean guitar DSP output into the recording SPSC ring buffer when recording.
    /// 2. Mixes the playback track (guitar 1) if playing.
    /// 3. Mixes the sample-accurate metronome click if enabled or counting in.
    /// 4. Applies the final safety limiter to the combined output.
    ///
    /// Real-time safe: zero heap allocations, zero locks, zero I/O.
    pub fn process_post_dsp(
        &mut self,
        guitar_mono: &mut [f32],
        params: &RecorderRtParams,
        state: &SharedState,
    ) {
        let mut rec_peak: f32 = 0.0;
        let mut play_peak: f32 = 0.0;
        let mut rec_dropped: u64 = 0;

        // Determine effective BPM / time signature when synced to playback track.
        let track_bpm = self.track.as_ref().and_then(|t| t.bpm());
        let track_ts = self.track.as_ref().and_then(|t| t.time_signature());

        for sample in guitar_mono.iter_mut() {
            let guitar_sample = *sample;

            // --- 1. Recording tap (STRICTLY guitar-only, pre-playback & pre-metronome) ---
            let mut metro_sample = 0.0_f32;
            let mut beat_trigger = None;

            match self.rec_state {
                RecordingState::CountIn => {
                    let (m, trig) = self.metronome.tick_synced(
                        self.count_in_elapsed_samples,
                        self.rec_bpm,
                        self.rec_time_sig,
                        true,
                        params.metronome.volume.max(0.25),
                        true,
                    );
                    metro_sample = m;
                    beat_trigger = trig;

                    let spb = self
                        .metronome
                        .samples_per_beat(self.rec_bpm, self.rec_time_sig)
                        .max(1.0);
                    let remaining_samples = self
                        .count_in_total_samples
                        .saturating_sub(self.count_in_elapsed_samples);
                    let remaining_beats = ((remaining_samples as f64 / spb).ceil() as u32).max(1);
                    state.set_count_in_beats_remaining(remaining_beats);

                    self.count_in_elapsed_samples += 1;
                    if self.count_in_elapsed_samples >= self.count_in_total_samples {
                        // Transition to active recording on the exact downbeat boundary.
                        self.rec_state = RecordingState::Recording;
                        self.recorded_samples = 0;
                        self.metronome.reset_sync_tracker();
                        state.set_recording_state(RecordingState::Recording);
                        state.set_count_in_beats_remaining(0);
                    }
                }
                RecordingState::Recording => {
                    // Push ONLY the guitar DSP sample to the SPSC recording ring buffer.
                    rec_peak = rec_peak.max(guitar_sample.abs());
                    if self.rec_prod.try_push(guitar_sample).is_err() {
                        rec_dropped += 1;
                    }

                    // Metronome synchronized to exact recorded sample position (0 = bar 1 beat 1).
                    let (m, trig) = self.metronome.tick_synced(
                        self.recorded_samples,
                        self.rec_bpm,
                        self.rec_time_sig,
                        params.metronome.enabled,
                        params.metronome.volume,
                        false,
                    );
                    metro_sample = m;
                    beat_trigger = trig;
                    self.recorded_samples += 1;
                }
                RecordingState::Idle => {}
            }

            // --- 2. Playback track mixing (Guitar 1) ---
            let mut track_sample = 0.0_f32;
            let mut active_playback_sample_pos: Option<u64> = None;

            if self.playing {
                if self.playback_delay_samples > 0 {
                    self.playback_delay_samples -= 1;
                } else if let Some(ref track) = self.track {
                    if self.playhead < track.samples.len() {
                        active_playback_sample_pos = Some(self.playhead as u64);
                        let raw = track.samples[self.playhead];
                        if !params.playback_muted {
                            track_sample = raw * params.playback_volume.clamp(0.0, 1.5);
                            play_peak = play_peak.max(track_sample.abs());
                        }
                        self.playhead += 1;

                        if self.playhead >= track.samples.len() {
                            if params.playback_loop {
                                self.playhead = 0;
                                self.metronome.reset_sync_tracker();
                            } else {
                                self.playing = false;
                                state.set_playback_playing(false);
                            }
                        }
                    } else {
                        self.playing = false;
                        state.set_playback_playing(false);
                    }
                } else {
                    self.playing = false;
                    state.set_playback_playing(false);
                }
            }

            // --- 3. Metronome when not recording/counting in ---
            if self.rec_state == RecordingState::Idle {
                if let Some(play_pos) = active_playback_sample_pos {
                    let (eff_bpm, eff_ts) = if params.metronome_sync_to_track {
                        (
                            track_bpm.unwrap_or(params.metronome.bpm),
                            track_ts.unwrap_or(params.metronome.time_signature),
                        )
                    } else {
                        (params.metronome.bpm, params.metronome.time_signature)
                    };
                    let (m, trig) = self.metronome.tick_synced(
                        play_pos,
                        eff_bpm,
                        eff_ts,
                        params.metronome.enabled,
                        params.metronome.volume,
                        false,
                    );
                    metro_sample = m;
                    beat_trigger = trig;
                } else {
                    let (m, trig) = self.metronome.tick_free(&params.metronome);
                    metro_sample = m;
                    beat_trigger = trig;
                }
            }

            if let Some(trig) = beat_trigger {
                state.record_metronome_beat(trig.beat_in_bar);
            }

            // --- 4. Final mix + safety limiter ---
            let mixed = guitar_sample + track_sample + metro_sample;
            *sample = safety_limit(mixed);
        }

        // Publish per-block telemetry atomically.
        if self.rec_state == RecordingState::Recording {
            state.set_recorded_samples(self.recorded_samples);
            state.update_recording_peak(rec_peak);
            if rec_dropped > 0 {
                state.record_recording_dropped(rec_dropped);
            }
        }
        if self.track.is_some() {
            state.set_playback_position_samples(self.playhead as u64);
            state.update_playback_peak(play_peak);
        }
    }
}

/// Control messages sent from the UI thread to the background WAV writer worker.
enum WorkerCmd {
    Start {
        wav_path: PathBuf,
        metadata: RecordingMetadata,
    },
    Stop,
    Shutdown,
}

/// Result emitted by the background WAV writer worker when a recording completes or errors.
#[derive(Debug)]
pub enum RecordingWorkerEvent {
    Completed {
        wav_path: PathBuf,
        track: Arc<PlaybackTrack>,
    },
    Error(String),
}

/// Manages the dedicated off-RT thread that drains the SPSC recording ring buffer and streams
/// guitar audio to disk as a `.wav` file + sidecar `.amprec.json` metadata.
pub struct RecordingWorkerHandle {
    cmd_tx: mpsc::Sender<WorkerCmd>,
    event_rx: mpsc::Receiver<RecordingWorkerEvent>,
    stop_flag: Arc<AtomicBool>,
    join_handle: Option<JoinHandle<()>>,
}

impl RecordingWorkerHandle {
    pub fn spawn(mut rec_cons: HeapCons<f32>, sample_rate: u32) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel::<WorkerCmd>();
        let (event_tx, event_rx) = mpsc::channel::<RecordingWorkerEvent>();
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_flag_worker = Arc::clone(&stop_flag);

        let join_handle = thread::Builder::new()
            .name("amp-rs-rec-worker".to_string())
            .spawn(move || {
                let mut scratch = vec![0.0_f32; 4096];
                let mut active: Option<ActiveRecordingJob> = None;

                while !stop_flag_worker.load(Ordering::Relaxed) {
                    // Process pending control commands.
                    while let Ok(cmd) = cmd_rx.try_recv() {
                        match cmd {
                            WorkerCmd::Start { wav_path, metadata } => {
                                // Drain any stale samples from previous takes before opening file.
                                while rec_cons.pop_slice(&mut scratch) > 0 {}

                                match StreamingWavWriter::create(&wav_path, sample_rate) {
                                    Ok(writer) => {
                                        info!(path = %wav_path.display(), sr = sample_rate, bpm = metadata.bpm, "Started streaming WAV recording");
                                        active = Some(ActiveRecordingJob {
                                            wav_path,
                                            metadata,
                                            writer,
                                            samples_mem: Vec::with_capacity(sample_rate as usize * 30),
                                        });
                                    }
                                    Err(err) => {
                                        error!(error = %err, "Failed to create WAV file for recording");
                                        let _ = event_tx.send(RecordingWorkerEvent::Error(format!(
                                            "Failed to create WAV file: {err:#}"
                                        )));
                                    }
                                }
                            }
                            WorkerCmd::Stop => {
                                if let Some(mut job) = active.take() {
                                    // Drain remaining samples pushed before StopRecording took effect.
                                    thread::sleep(Duration::from_millis(15));
                                    drain_into_job(&mut rec_cons, &mut scratch, &mut job);
                                    finalize_job(job, sample_rate, &event_tx);
                                }
                            }
                            WorkerCmd::Shutdown => {
                                if let Some(mut job) = active.take() {
                                    drain_into_job(&mut rec_cons, &mut scratch, &mut job);
                                    finalize_job(job, sample_rate, &event_tx);
                                }
                                return;
                            }
                        }
                    }

                    if let Some(ref mut job) = active {
                        let popped = drain_into_job(&mut rec_cons, &mut scratch, job);
                        if popped == 0 {
                            thread::sleep(Duration::from_millis(5));
                        }
                    } else {
                        // Discard any unexpected samples while idle and sleep lightly.
                        while rec_cons.pop_slice(&mut scratch) > 0 {}
                        thread::sleep(Duration::from_millis(15));
                    }
                }

                if let Some(mut job) = active.take() {
                    drain_into_job(&mut rec_cons, &mut scratch, &mut job);
                    finalize_job(job, sample_rate, &event_tx);
                }
            })
            .expect("spawn recording worker thread");

        Self {
            cmd_tx,
            event_rx,
            stop_flag,
            join_handle: Some(join_handle),
        }
    }

    pub fn start_recording(&self, wav_path: PathBuf, metadata: RecordingMetadata) {
        let _ = self.cmd_tx.send(WorkerCmd::Start { wav_path, metadata });
    }

    pub fn stop_recording(&self) {
        let _ = self.cmd_tx.send(WorkerCmd::Stop);
    }

    pub fn drain_events(&self) -> Vec<RecordingWorkerEvent> {
        let mut events = Vec::new();
        while let Ok(ev) = self.event_rx.try_recv() {
            events.push(ev);
        }
        events
    }
}

impl Drop for RecordingWorkerHandle {
    fn drop(&mut self) {
        let _ = self.cmd_tx.send(WorkerCmd::Shutdown);
        self.stop_flag.store(true, Ordering::Relaxed);
        if let Some(handle) = self.join_handle.take() {
            let _ = handle.join();
        }
    }
}

struct ActiveRecordingJob {
    wav_path: PathBuf,
    metadata: RecordingMetadata,
    writer: StreamingWavWriter,
    samples_mem: Vec<f32>,
}

fn drain_into_job(
    cons: &mut HeapCons<f32>,
    scratch: &mut [f32],
    job: &mut ActiveRecordingJob,
) -> usize {
    let mut total = 0usize;
    loop {
        let n = cons.pop_slice(scratch);
        if n == 0 {
            break;
        }
        if let Err(err) = job.writer.write_samples(&scratch[..n]) {
            warn!(error = %err, "Failed writing WAV samples");
        }
        job.samples_mem.extend_from_slice(&scratch[..n]);
        total += n;
    }
    total
}

fn finalize_job(
    mut job: ActiveRecordingJob,
    sample_rate: u32,
    event_tx: &mpsc::Sender<RecordingWorkerEvent>,
) {
    let samples_written = match job.writer.finalize() {
        Ok(n) => n as usize,
        Err(err) => {
            let _ = event_tx.send(RecordingWorkerEvent::Error(format!(
                "Failed to finalize WAV file: {err:#}"
            )));
            return;
        }
    };

    if samples_written == 0 {
        // User cancelled during count-in or recorded 0 samples; remove empty WAV file cleanly.
        let _ = std::fs::remove_file(&job.wav_path);
        return;
    }

    job.metadata.sample_rate = sample_rate;
    job.metadata.total_samples = samples_written;
    if let Err(err) = save_sidecar_metadata(&job.wav_path, &job.metadata) {
        warn!(error = %err, "Failed to save recording sidecar metadata");
    }

    let display_name = job
        .wav_path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| job.wav_path.display().to_string());

    let track = Arc::new(PlaybackTrack {
        samples: job.samples_mem,
        sample_rate,
        metadata: Some(job.metadata),
        source_path: Some(job.wav_path.clone()),
        display_name,
    });

    info!(
        path = %job.wav_path.display(),
        samples = samples_written,
        "Finalized guitar recording"
    );
    let _ = event_tx.send(RecordingWorkerEvent::Completed {
        wav_path: job.wav_path,
        track,
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use ringbuf::HeapRb;
    use ringbuf::traits::Split;

    #[test]
    fn recording_captures_only_guitar_signal_without_metronome_or_playback_bleed() {
        let sr = 48_000;
        let (rec_prod, mut rec_cons) = HeapRb::<f32>::new(4096).split();
        let (mut trash_prod, mut trash_cons) = HeapRb::<DspTrash>::new(8).split();
        let state = SharedState::new();
        let mut engine = RecorderAudioEngine::new(sr, rec_prod);

        // Load a loud playback track (+0.4 constant) and start playing it.
        let track = Arc::new(PlaybackTrack {
            samples: vec![0.4_f32; 256],
            sample_rate: sr,
            metadata: Some(RecordingMetadata {
                bpm: 120.0,
                time_signature: TimeSignature::FOUR_FOUR,
                ..Default::default()
            }),
            source_path: None,
            display_name: "guitar1.wav".into(),
        });
        engine.apply_command(
            RecorderCommand::LoadTrack(Some(track)),
            &mut trash_prod,
            &state,
        );
        engine.apply_command(RecorderCommand::PlayTrack, &mut trash_prod, &state);

        // Start recording with metronome enabled (no count-in).
        engine.apply_command(
            RecorderCommand::StartRecording {
                bpm: 120.0,
                time_signature: TimeSignature::FOUR_FOUR,
                count_in_bars: 0,
            },
            &mut trash_prod,
            &state,
        );

        let params = RecorderRtParams {
            metronome: MetronomeParams {
                enabled: true,
                bpm: 120.0,
                time_signature: TimeSignature::FOUR_FOUR,
                volume: 0.9,
            },
            playback_volume: 1.0,
            playback_muted: false,
            playback_loop: false,
            metronome_sync_to_track: true,
        };

        // Feed a pure guitar signal of +0.15.
        let mut block = vec![0.15_f32; 128];
        engine.process_post_dsp(&mut block, &params, &state);

        // 1. Verify recorded samples contain ONLY the guitar signal (0.15), with zero playback/metronome bleed!
        let mut recorded = vec![0.0_f32; 128];
        let n = rec_cons.pop_slice(&mut recorded);
        assert_eq!(n, 128);
        for &s in &recorded {
            assert!(
                (s - 0.15).abs() < 1e-6,
                "Expected pure guitar sample 0.15, got {s}"
            );
        }

        // 2. Verify the output mix DOES contain guitar (0.15) + playback (0.4) + metronome click (> 0.55).
        let max_mixed = block.iter().copied().fold(0.0_f32, f32::max);
        assert!(
            max_mixed > 0.55,
            "Expected mixed output to include guitar + playback + metronome, got max={max_mixed}"
        );

        // 3. Clearing track pushes old Arc into trash queue (never dropped on RT thread).
        engine.apply_command(RecorderCommand::LoadTrack(None), &mut trash_prod, &state);
        assert!(trash_cons.try_pop().is_some());
    }

    #[test]
    fn count_in_transitions_to_recording_on_exact_bar_boundary() {
        let sr = 48_000;
        let (rec_prod, mut rec_cons) = HeapRb::<f32>::new(8192).split();
        let (mut trash_prod, _trash_cons) = HeapRb::<DspTrash>::new(8).split();
        let state = SharedState::new();
        let mut engine = RecorderAudioEngine::new(sr, rec_prod);

        // 240 BPM, 2/4 -> 12,000 samples/beat -> 1 bar = 24,000 samples.
        engine.apply_command(
            RecorderCommand::StartRecording {
                bpm: 240.0,
                time_signature: TimeSignature::TWO_FOUR,
                count_in_bars: 1,
            },
            &mut trash_prod,
            &state,
        );
        assert_eq!(state.recording_state(), RecordingState::CountIn);

        let params = RecorderRtParams::default();

        // Process exactly 24,000 samples (count-in bar): nothing should be recorded yet.
        let mut block = vec![0.25_f32; 1000];
        for _ in 0..24 {
            block.fill(0.25);
            engine.process_post_dsp(&mut block, &params, &state);
        }
        assert_eq!(state.recording_state(), RecordingState::Recording);
        let mut dummy = [0.0_f32; 16];
        assert_eq!(rec_cons.pop_slice(&mut dummy), 0);

        // Next block of 128 samples MUST be recorded starting from sample 0.
        let mut rec_block = vec![0.33_f32; 128];
        engine.process_post_dsp(&mut rec_block, &params, &state);
        let mut out = [0.0_f32; 128];
        assert_eq!(rec_cons.pop_slice(&mut out), 128);
        assert!((out[0] - 0.33).abs() < 1e-6);
        assert_eq!(state.recorded_samples(), 128);
    }
}
