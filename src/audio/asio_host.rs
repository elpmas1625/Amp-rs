use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result, anyhow};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, Device, FromSample, I24, SampleFormat, Stream, StreamConfig};
use ringbuf::traits::{Consumer, Observer, Producer, Split};
use ringbuf::{HeapCons, HeapProd, HeapRb};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::dsp::processor::{Processor, ProcessorConfig, ProcessorSummary};
use crate::recorder::RecordingMetadata;
use crate::recorder::engine::{
    RecorderAudioEngine, RecorderCommand, RecordingWorkerEvent, RecordingWorkerHandle,
};
use crate::state::{
    DSP_QUEUE_CAPACITY, DspAudioHandle, DspCommand, DspUiHandle, SharedState, create_dsp_queues,
};

/// Default device name substring for YAMAHA AG03 / AG06 series ASIO driver.
pub const DEFAULT_ASIO_DEVICE_HINT: &str = "Yamaha Steinberg USB ASIO";

/// Default input channel index for YAMAHA AG03 / AG06 Ch2 (GUITAR / Hi-Z, 0-based).
pub const DEFAULT_INPUT_CHANNEL_INDEX: usize = 1;

/// Fixed capacity of the lock-free audio ring buffer (in mono samples).
/// Pre-allocated once before streams start; never resized on the audio thread.
const AUDIO_RING_BUFFER_CAPACITY: usize = 4096;

/// Pre-allocated mono scratch buffer capacity for block-based DSP inside the output callback.
const OUTPUT_MONO_SCRATCH_CAPACITY: usize = 4096;

/// Lock-free ring buffer capacity for streaming dry guitar input to the UI tuner.
const TUNER_RING_BUFFER_CAPACITY: usize = 8192;

/// Lock-free SPSC ring buffer capacity for streaming post-DSP guitar output to the WAV writer worker.
/// (~4 seconds at 48 kHz so disk I/O jitter never stalls or drops samples in the audio callback.)
const RECORDING_RING_BUFFER_CAPACITY: usize = 192_000;

/// Output backend selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputMode {
    /// Output via the same ASIO device as input (lowest latency, recommended for wired headphones on AG03).
    #[default]
    Asio,
    /// Output via Windows default WASAPI playback device (e.g. wireless USB headsets like INZONE H9).
    Wasapi,
}

/// Configuration for starting the ASIO passthrough host.
#[derive(Debug, Clone)]
pub struct AsioConfig {
    /// Preferred ASIO device name substring (case-insensitive match).
    /// Falls back to the default ASIO device if no matching device is found.
    pub device_hint: Option<String>,
    /// 0-based input channel index to extract (AG03 Ch2 = 1).
    pub input_channel: usize,
    /// Output mode (ASIO on same device, or WASAPI to Windows default/selected output).
    pub output_mode: OutputMode,
    /// Optional WASAPI output device name substring when `output_mode == OutputMode::Wasapi`.
    pub output_device_hint: Option<String>,
}

impl Default for AsioConfig {
    fn default() -> Self {
        Self {
            device_hint: Some(DEFAULT_ASIO_DEVICE_HINT.to_string()),
            input_channel: DEFAULT_INPUT_CHANNEL_INDEX,
            output_mode: OutputMode::Asio,
            output_device_hint: None,
        }
    }
}

/// Active stream metadata reported to the caller / UI.
#[derive(Debug, Clone)]
pub struct ActiveStreamInfo {
    pub input_device_name: String,
    pub output_device_name: String,
    pub output_mode: OutputMode,
    pub input_sample_rate: u32,
    pub output_sample_rate: u32,
    pub input_channels: u16,
    pub selected_input_channel: usize,
    pub output_channels: u16,
    pub input_format: SampleFormat,
    pub output_format: SampleFormat,
    pub buffer_size: BufferSize,
    /// Actual hardware buffer size in frames reported by the output driver, if available.
    pub actual_buffer_frames: Option<u32>,
    /// Summary of loaded NAM model and cabinet IR stages.
    pub dsp_summary: ProcessorSummary,
}

/// Owns the running ASIO input and output streams plus the UI-side lock-free DSP swap handle.
///
/// Keeping both streams alive in this struct guarantees they remain active
/// until `AsioHost` is dropped. Streams are declared before `dsp_ui` so they
/// stop before any queued trash stages are dropped.
pub struct AsioHost {
    _input_stream: Stream,
    _output_stream: Stream,
    rec_worker: RecordingWorkerHandle,
    dsp_ui: DspUiHandle,
    tuner_cons: HeapCons<f32>,
    pub info: ActiveStreamInfo,
}

/// Lists all available ASIO device names on this machine.
pub fn list_asio_devices() -> Result<Vec<String>> {
    let host = cpal::host_from_id(cpal::HostId::Asio)
        .context("Failed to initialize CPAL ASIO host. Ensure ASIO support is enabled.")?;

    let devices = host.devices().context("Failed to enumerate ASIO devices")?;

    let mut names = Vec::new();
    for device in devices {
        names.push(device.to_string());
    }
    Ok(names)
}

/// Lists all available WASAPI output device names on this machine.
pub fn list_wasapi_output_devices() -> Result<Vec<String>> {
    let host = cpal::host_from_id(cpal::HostId::Wasapi)
        .context("Failed to initialize CPAL WASAPI host")?;

    let devices = host
        .output_devices()
        .context("Failed to enumerate WASAPI output devices")?;

    let mut names = Vec::new();
    for device in devices {
        names.push(device.to_string());
    }
    Ok(names)
}

impl AsioHost {
    /// Initializes the ASIO input stream and either ASIO (same device) or WASAPI output stream,
    /// loads the configured NAM/IR DSP pipeline off-RT, wires up the lock-free ring buffer,
    /// and starts both streams.
    pub fn start(
        config: &AsioConfig,
        dsp_config: &ProcessorConfig,
        state: Arc<SharedState>,
    ) -> Result<Self> {
        let asio_host = cpal::host_from_id(cpal::HostId::Asio)
            .context("Failed to initialize CPAL ASIO host")?;

        let input_device = select_asio_device(&asio_host, config.device_hint.as_deref())?;
        let input_device_name = input_device.to_string();

        let supported_in = input_device.default_input_config().with_context(|| {
            format!("Failed to get default input config for '{input_device_name}'")
        })?;

        let in_format = supported_in.sample_format();
        let in_config: StreamConfig = supported_in.into();

        if in_config.channels == 0 {
            return Err(anyhow!(
                "ASIO device '{input_device_name}' has 0 input channels"
            ));
        }

        // Select output device depending on OutputMode.
        // In OutputMode::Asio we MUST reuse the exact same `Device` instance.
        let (output_device, output_device_name) = match config.output_mode {
            OutputMode::Asio => {
                // Keep output on the same ASIO device.
                (None, input_device_name.clone())
            }
            OutputMode::Wasapi => {
                let wasapi_host = cpal::host_from_id(cpal::HostId::Wasapi)
                    .context("Failed to initialize CPAL WASAPI host")?;
                let dev = select_wasapi_output_device(
                    &wasapi_host,
                    config.output_device_hint.as_deref(),
                )?;
                let name = dev.to_string();
                (Some(dev), name)
            }
        };

        let out_device_ref = output_device.as_ref().unwrap_or(&input_device);
        let supported_out = out_device_ref.default_output_config().with_context(|| {
            format!("Failed to get default output config for '{output_device_name}'")
        })?;

        let out_format = supported_out.sample_format();
        let out_config: StreamConfig = supported_out.into();

        if out_config.channels == 0 {
            return Err(anyhow!(
                "Output device '{output_device_name}' has 0 output channels"
            ));
        }

        if in_config.sample_rate != out_config.sample_rate {
            warn!(
                in_sr = in_config.sample_rate,
                out_sr = out_config.sample_rate,
                "Input and output sample rates differ! Set Windows output device to {} Hz in Sound settings for best results.",
                in_config.sample_rate
            );
        }

        let selected_input_channel = if config.input_channel < in_config.channels as usize {
            config.input_channel
        } else {
            let fallback = (in_config.channels as usize).saturating_sub(1);
            warn!(
                requested = config.input_channel,
                available = in_config.channels,
                fallback,
                "Requested input channel out of range; clamping"
            );
            fallback
        };

        // Pre-allocate fixed-size lock-free SPSC ring buffers before starting audio callbacks.
        let rb = HeapRb::<f32>::new(AUDIO_RING_BUFFER_CAPACITY);
        let (producer, consumer) = rb.split();
        let tuner_rb = HeapRb::<f32>::new(TUNER_RING_BUFFER_CAPACITY);
        let (tuner_prod, tuner_cons) = tuner_rb.split();
        let rec_rb = HeapRb::<f32>::new(RECORDING_RING_BUFFER_CAPACITY);
        let (rec_prod, rec_cons) = rec_rb.split();

        let input_stream = build_input_stream(
            &input_device,
            in_config,
            in_format,
            selected_input_channel,
            producer,
            tuner_prod,
            Arc::clone(&state),
        )?;

        // In hybrid ASIO->WASAPI mode, independent hardware clocks can drift slightly;
        // cap buffered samples to keep latency bounded (~30ms high-water, ~12ms target).
        let max_buffered_samples = match config.output_mode {
            OutputMode::Asio => None,
            OutputMode::Wasapi => Some((1536usize, 576usize)),
        };

        // Build and prewarm the DSP pipeline off the audio thread at the active output sample rate.
        let processor = Processor::build(dsp_config, out_config.sample_rate)?;
        let dsp_summary = processor.summary().clone();
        let (dsp_ui, dsp_audio) = create_dsp_queues(DSP_QUEUE_CAPACITY);
        let recorder = RecorderAudioEngine::new(out_config.sample_rate, rec_prod);
        let rec_worker = RecordingWorkerHandle::spawn(rec_cons, out_config.sample_rate);
        let output_stream = build_output_stream(
            out_device_ref,
            out_config,
            out_format,
            consumer,
            processor,
            recorder,
            dsp_audio,
            state,
            max_buffered_samples,
        )?;

        let actual_buffer_frames = output_stream.buffer_size().ok();

        input_stream
            .play()
            .context("Failed to start ASIO input stream")?;
        output_stream
            .play()
            .context("Failed to start output stream")?;

        let info = ActiveStreamInfo {
            input_device_name,
            output_device_name,
            output_mode: config.output_mode,
            input_sample_rate: in_config.sample_rate,
            output_sample_rate: out_config.sample_rate,
            input_channels: in_config.channels,
            selected_input_channel,
            output_channels: out_config.channels,
            input_format: in_format,
            output_format: out_format,
            buffer_size: out_config.buffer_size,
            actual_buffer_frames,
            dsp_summary,
        };

        info!(
            input_device = %info.input_device_name,
            output_device = %info.output_device_name,
            ?info.output_mode,
            in_sr = info.input_sample_rate,
            out_sr = info.output_sample_rate,
            in_channels = info.input_channels,
            in_channel_index = info.selected_input_channel,
            out_channels = info.output_channels,
            ?info.input_format,
            ?info.output_format,
            ?info.buffer_size,
            ?info.actual_buffer_frames,
            "Audio streams started"
        );

        Ok(Self {
            _input_stream: input_stream,
            _output_stream: output_stream,
            rec_worker,
            dsp_ui,
            tuner_cons,
            info,
        })
    }

    /// Sends a lock-free DSP hot-swap command (NAM model or Cabinet IR) to the audio thread.
    pub fn send_dsp_command(&mut self, cmd: DspCommand) -> std::result::Result<(), DspCommand> {
        self.dsp_ui.send_command(cmd)
    }

    /// Sends a lock-free recording/playback/metronome command to the audio thread.
    pub fn send_recorder_command(
        &mut self,
        cmd: RecorderCommand,
    ) -> std::result::Result<(), DspCommand> {
        self.dsp_ui.send_command(DspCommand::Recorder(cmd))
    }

    /// Instructs the background WAV writer worker to open `wav_path` and begin draining samples.
    pub fn start_recording_worker(&self, wav_path: PathBuf, metadata: RecordingMetadata) {
        self.rec_worker.start_recording(wav_path, metadata);
    }

    /// Instructs the background WAV writer worker to flush and finalize the current recording.
    pub fn stop_recording_worker(&self) {
        self.rec_worker.stop_recording();
    }

    /// Drains completed/error events from the background WAV writer worker.
    pub fn drain_recording_events(&self) -> Vec<RecordingWorkerEvent> {
        self.rec_worker.drain_events()
    }

    /// Drains and safely drops old DSP stages returned from the audio thread.
    pub fn drain_dsp_trash(&mut self) -> usize {
        self.dsp_ui.drain_trash()
    }

    /// Pops dry guitar input samples for the UI tuner without blocking the audio thread.
    pub fn pop_tuner_samples(&mut self, dst: &mut [f32]) -> usize {
        self.tuner_cons.pop_slice(dst)
    }
}

fn select_wasapi_output_device(host: &cpal::Host, hint: Option<&str>) -> Result<Device> {
    if let Some(hint) = hint {
        let hint_lower = hint.to_lowercase();
        if let Ok(devices) = host.output_devices() {
            for device in devices {
                let name = device.to_string();
                if name.to_lowercase().contains(&hint_lower) {
                    info!(device = %name, hint = %hint, "Matched preferred WASAPI output device");
                    return Ok(device);
                }
            }
        }
        warn!(
            hint = %hint,
            "Preferred WASAPI output device not found; falling back to Windows default output device"
        );
    }

    host.default_output_device()
        .ok_or_else(|| anyhow!("No Windows WASAPI default output device found."))
}

fn select_asio_device(host: &cpal::Host, hint: Option<&str>) -> Result<Device> {
    if let Some(hint) = hint {
        let hint_lower = hint.to_lowercase();
        if let Ok(devices) = host.devices() {
            for device in devices {
                let name = device.to_string();
                if name.to_lowercase().contains(&hint_lower) {
                    info!(device = %name, hint = %hint, "Matched preferred ASIO device");
                    return Ok(device);
                }
            }
        }
        warn!(
            hint = %hint,
            "Preferred ASIO device not found; falling back to default ASIO device"
        );
    }

    host.default_output_device()
        .or_else(|| host.default_input_device())
        .ok_or_else(|| {
            anyhow!(
                "No ASIO audio device found. Ensure Yamaha Steinberg USB Driver is installed \
                 and your YAMAHA AG03 / AG06 series (or ASIO) interface is connected."
            )
        })
}

fn build_input_stream(
    device: &Device,
    config: StreamConfig,
    sample_format: SampleFormat,
    channel_index: usize,
    producer: HeapProd<f32>,
    tuner_prod: HeapProd<f32>,
    state: Arc<SharedState>,
) -> Result<Stream> {
    match sample_format {
        SampleFormat::F32 => build_typed_input_stream::<f32>(
            device,
            config,
            channel_index,
            producer,
            tuner_prod,
            state,
        ),
        SampleFormat::I16 => build_typed_input_stream::<i16>(
            device,
            config,
            channel_index,
            producer,
            tuner_prod,
            state,
        ),
        SampleFormat::I32 => build_typed_input_stream::<i32>(
            device,
            config,
            channel_index,
            producer,
            tuner_prod,
            state,
        ),
        SampleFormat::I24 => build_typed_input_stream::<I24>(
            device,
            config,
            channel_index,
            producer,
            tuner_prod,
            state,
        ),
        SampleFormat::U16 => build_typed_input_stream::<u16>(
            device,
            config,
            channel_index,
            producer,
            tuner_prod,
            state,
        ),
        other => Err(anyhow!("Unsupported ASIO input sample format: {other:?}")),
    }
}

fn build_typed_input_stream<T>(
    device: &Device,
    config: StreamConfig,
    channel_index: usize,
    mut producer: HeapProd<f32>,
    mut tuner_prod: HeapProd<f32>,
    state: Arc<SharedState>,
) -> Result<Stream>
where
    T: cpal::SizedSample,
    f32: FromSample<T>,
{
    let channels = config.channels as usize;
    let err_state = Arc::clone(&state);

    device
        .build_input_stream(
            config,
            move |data: &[T], _info: &cpal::InputCallbackInfo| {
                // Real-time audio callback: zero allocations, zero locks, zero I/O.
                let tuner_on = state.tuner_enabled();
                let mut ch1_peak: f32 = 0.0;
                let mut ch2_peak: f32 = 0.0;
                let mut selected_peak: f32 = 0.0;
                for frame in data.chunks_exact(channels) {
                    let s0: f32 = frame[0].to_sample::<f32>();
                    ch1_peak = ch1_peak.max(s0.abs());
                    if channels > 1 {
                        let s1: f32 = frame[1].to_sample::<f32>();
                        ch2_peak = ch2_peak.max(s1.abs());
                    }

                    let sample: f32 = frame[channel_index].to_sample::<f32>();
                    selected_peak = selected_peak.max(sample.abs());
                    if producer.try_push(sample).is_err() {
                        state.record_overrun();
                    }
                    if tuner_on {
                        let _ = tuner_prod.try_push(sample);
                    }
                }
                state.record_input_callback(ch1_peak, ch2_peak, selected_peak);
            },
            move |_err| {
                err_state.record_input_error();
            },
            None,
        )
        .context("Failed to build ASIO input stream")
}

#[allow(clippy::too_many_arguments)]
fn build_output_stream(
    device: &Device,
    config: StreamConfig,
    sample_format: SampleFormat,
    consumer: HeapCons<f32>,
    processor: Processor,
    recorder: RecorderAudioEngine,
    dsp_audio: DspAudioHandle,
    state: Arc<SharedState>,
    drift_bounds: Option<(usize, usize)>,
) -> Result<Stream> {
    match sample_format {
        SampleFormat::F32 => build_typed_output_stream::<f32>(
            device,
            config,
            consumer,
            processor,
            recorder,
            dsp_audio,
            state,
            drift_bounds,
        ),
        SampleFormat::I16 => build_typed_output_stream::<i16>(
            device,
            config,
            consumer,
            processor,
            recorder,
            dsp_audio,
            state,
            drift_bounds,
        ),
        SampleFormat::I32 => build_typed_output_stream::<i32>(
            device,
            config,
            consumer,
            processor,
            recorder,
            dsp_audio,
            state,
            drift_bounds,
        ),
        SampleFormat::I24 => build_typed_output_stream::<I24>(
            device,
            config,
            consumer,
            processor,
            recorder,
            dsp_audio,
            state,
            drift_bounds,
        ),
        SampleFormat::U16 => build_typed_output_stream::<u16>(
            device,
            config,
            consumer,
            processor,
            recorder,
            dsp_audio,
            state,
            drift_bounds,
        ),
        other => Err(anyhow!("Unsupported output sample format: {other:?}")),
    }
}

#[allow(clippy::too_many_arguments)]
fn build_typed_output_stream<T>(
    device: &Device,
    config: StreamConfig,
    mut consumer: HeapCons<f32>,
    mut processor: Processor,
    mut recorder: RecorderAudioEngine,
    mut dsp_audio: DspAudioHandle,
    state: Arc<SharedState>,
    drift_bounds: Option<(usize, usize)>,
) -> Result<Stream>
where
    T: cpal::SizedSample + FromSample<f32>,
{
    let channels = config.channels as usize;
    let err_state = Arc::clone(&state);
    let mut mono_buf = vec![0.0_f32; OUTPUT_MONO_SCRATCH_CAPACITY];

    device
        .build_output_stream(
            config,
            move |data: &mut [T], _info: &cpal::OutputCallbackInfo| {
                // Real-time audio callback: zero allocations, zero locks, zero I/O.
                let start = Instant::now();
                let zero_sample = T::from_sample(0.0_f32);

                // Poll lock-free hot-swap queue; old stages/tracks go into trash_prod (never dropped here).
                while let Some(cmd) = dsp_audio.cmd_cons.try_pop() {
                    match cmd {
                        DspCommand::Recorder(rcmd) => {
                            recorder.apply_command(rcmd, &mut dsp_audio.trash_prod, &state);
                        }
                        other => {
                            processor.apply_command(other, &mut dsp_audio.trash_prod);
                        }
                    }
                }

                if let Some((high_water, target)) = drift_bounds {
                    let occupied = consumer.occupied_len();
                    if occupied > high_water {
                        consumer.skip(occupied - target);
                    }
                }

                let params = state.read_dsp_params();
                let rec_params = state.read_recorder_params();

                let total_frames = data.len() / channels;
                let mut out_peak: f32 = 0.0;
                let max_chunk_samples = OUTPUT_MONO_SCRATCH_CAPACITY * channels;

                for chunk in data.chunks_mut(max_chunk_samples) {
                    let frames = chunk.len() / channels;
                    let mono = &mut mono_buf[..frames];

                    for slot in mono.iter_mut() {
                        *slot = match consumer.try_pop() {
                            Some(s) => s,
                            None => {
                                state.record_underrun();
                                0.0
                            }
                        };
                    }

                    // 1. Guitar DSP chain only
                    processor.process_block(mono, &params);

                    // 2. Guitar-only recording tap -> playback track mix -> metronome mix -> safety limiter
                    recorder.process_post_dsp(mono, &rec_params, &state);

                    for (frame, &processed) in chunk.chunks_exact_mut(channels).zip(mono.iter()) {
                        out_peak = out_peak.max(processed.abs());
                        let out_sample = T::from_sample(processed);

                        // Dual-mono on front L/R (ch0/ch1); silence surround channels (ch2+)
                        // so 8ch virtual-surround WASAPI devices (e.g. INZONE H9 Game) stay clean stereo.
                        if channels == 1 {
                            frame[0] = out_sample;
                        } else {
                            frame[0] = out_sample;
                            frame[1] = out_sample;
                            for extra in &mut frame[2..] {
                                *extra = zero_sample;
                            }
                        }
                    }
                }

                state.set_gate_gain(processor.gate_gain());
                let elapsed_us = start.elapsed().as_micros() as u64;
                state.record_output_callback(out_peak, elapsed_us, total_frames);
            },
            move |_err| {
                err_state.record_output_error();
            },
            None,
        )
        .context("Failed to build output stream")
}
