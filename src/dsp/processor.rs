use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use neural_amp_modeler_rs::SystemSnapshot;
use neural_amp_modeler_rs::dsp::cabsim::adapter::CabSimAdapter;
use neural_amp_modeler_rs::dsp::cabsim::conv::ConvEngine;
use neural_amp_modeler_rs::dsp::cabsim::loader::CabSimIr;
use neural_amp_modeler_rs::dsp::resampling::StreamingResampleBuffer;
use neural_amp_modeler_rs::loader::{LoadOptions, load_and_build_model};
use neural_amp_modeler_rs::models::{NamModel, StaticModel};
use ringbuf::HeapProd;
use ringbuf::traits::Producer;
use tracing::{info, warn};

use crate::dsp::effects::{
    DelayEffect, DelayParams, EqParams, NoiseGate, NoiseGateParams, ReverbEffect, ReverbParams,
    ToneStackEq,
};
use crate::state::{DspCommand, DspTrash};

/// Default UPOLS partition size for cabinet IR convolution (64 samples = 1.33 ms @ 48 kHz).
pub const DEFAULT_IR_PARTITION_SIZE: usize = 64;

/// Maximum mono samples processed per internal chunk without allocating.
/// Any larger host callback block is automatically split into chunks of this size.
const MAX_PROCESS_BLOCK: usize = 4096;

/// Short fade-in length (in samples) applied after hot-swapping a NAM model or cabinet IR
/// to suppress click/pop transients (~1.33 ms @ 48 kHz).
const SWAP_FADE_SAMPLES: usize = 64;

/// Configuration used off the real-time thread to construct a [`Processor`].
#[derive(Debug, Clone)]
pub struct ProcessorConfig {
    /// Optional path to a `.nam` (JSON) or `.namb` (binary) Neural Amp Modeler file.
    pub nam_path: Option<PathBuf>,
    /// Optional path to a mono `.wav` speaker cabinet impulse response file.
    pub ir_path: Option<PathBuf>,
    /// UPOLS partition size in samples for cabinet IR convolution (algorithmic latency = partition size).
    pub ir_partition_size: usize,
    /// If true, peak-normalizes the loaded IR to 1.0 (off by default to preserve original IR level).
    pub ir_normalize: bool,
}

impl Default for ProcessorConfig {
    fn default() -> Self {
        Self {
            nam_path: None,
            ir_path: None,
            ir_partition_size: DEFAULT_IR_PARTITION_SIZE,
            ir_normalize: false,
        }
    }
}

/// Real-time parameters read on each audio block.
#[derive(Debug, Clone, Copy, Default)]
pub struct DspParams {
    pub input_gain_db: f32,
    pub output_volume_db: f32,
    pub amp_bypass: bool,
    pub ir_bypass: bool,
    pub gate: NoiseGateParams,
    pub eq: EqParams,
    pub delay: DelayParams,
    pub reverb: ReverbParams,
}

/// Human-readable metadata for a loaded NAM model.
#[derive(Debug, Clone)]
pub struct NamModelSummary {
    pub file_name: String,
    pub architecture: String,
    pub topology: String,
    pub model_sample_rate: u32,
    pub resampled: bool,
    pub resampler_latency_samples: u32,
    pub input_mult_adj: f32,
    pub output_mult_adj: f32,
}

/// Human-readable metadata for a loaded cabinet IR.
#[derive(Debug, Clone)]
pub struct CabIrSummary {
    pub file_name: String,
    pub original_rate: u32,
    pub sample_rate: u32,
    pub ir_samples: usize,
    pub partition_size: usize,
    pub num_partitions: usize,
    pub latency_samples: usize,
    pub normalized: bool,
}

/// Summary of active DSP stages for CLI/UI display.
#[derive(Debug, Clone, Default)]
pub struct ProcessorSummary {
    pub nam_model: Option<NamModelSummary>,
    pub cab_ir: Option<CabIrSummary>,
}

/// Ready-to-run NAM neural amp stage (constructed off the audio thread).
pub struct NamStage {
    model: Box<StaticModel>,
    input_mult_adj: f32,
    output_mult_adj: f32,
    resampler: Option<StreamingResampleBuffer>,
    /// Pre-allocated dummy right-channel scratch buffers used only when `resampler.is_some()`.
    dummy_in_r: Vec<f32>,
    dummy_out_r: Vec<f32>,
}

/// Ready-to-run cabinet IR convolution stage (constructed off the audio thread).
pub struct CabStage {
    adapter: CabSimAdapter,
}

/// Loads and prewarms a `.nam` / `.namb` model off the real-time audio thread.
pub fn build_nam_stage(path: &Path, host_sample_rate: u32) -> Result<(Box<NamStage>, NamModelSummary)> {
    let sys = SystemSnapshot::capture();
    let mut pair = load_and_build_model(path, &sys, false, LoadOptions::default())
        .with_context(|| format!("Failed to load NAM model '{}'", path.display()))?;

    let mut model = pair
        .model_l
        .take()
        .ok_or_else(|| anyhow!("Loaded NAM model '{}' has no mono/left model", path.display()))?;

    // Prewarm neural state so the first audio block is stable with no startup pop.
    model.prewarm(2048);

    let model_sr = pair.sample_rate;
    let (resampler, resampler_latency, dummy_in_r, dummy_out_r) =
        if model_sr != host_sample_rate && model_sr > 0 {
            warn!(
                host_sr = host_sample_rate,
                model_sr,
                "NAM model sample rate differs from host sample rate; enabling polyphase resampler"
            );
            let buf = StreamingResampleBuffer::new(
                host_sample_rate,
                model_sr,
                MAX_PROCESS_BLOCK,
            )
            .map_err(|code| {
                anyhow!(
                    "Failed to build NAM resampler ({host_sample_rate} Hz -> {model_sr} Hz): {code:?}"
                )
            })?;
            let latency = buf.latency_samples();
            (
                Some(buf),
                latency,
                vec![0.0_f32; MAX_PROCESS_BLOCK],
                vec![0.0_f32; MAX_PROCESS_BLOCK],
            )
        } else {
            (None, 0, Vec::new(), Vec::new())
        };

    let file_name = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());

    let nam_summary = NamModelSummary {
        file_name,
        architecture: pair.architecture.clone(),
        topology: pair.topology.clone(),
        model_sample_rate: model_sr,
        resampled: resampler.is_some(),
        resampler_latency_samples: resampler_latency,
        input_mult_adj: pair.input_mult_adj,
        output_mult_adj: pair.output_mult_adj,
    };

    info!(
        model = %nam_summary.file_name,
        arch = %nam_summary.architecture,
        topology = %nam_summary.topology,
        model_sr = nam_summary.model_sample_rate,
        resampled = nam_summary.resampled,
        input_adj = nam_summary.input_mult_adj,
        output_adj = nam_summary.output_mult_adj,
        "NAM model loaded and prewarmed"
    );

    let stage = Box::new(NamStage {
        model,
        input_mult_adj: pair.input_mult_adj,
        output_mult_adj: pair.output_mult_adj,
        resampler,
        dummy_in_r,
        dummy_out_r,
    });

    Ok((stage, nam_summary))
}

/// Loads and builds a UPOLS cabinet IR stage off the real-time audio thread.
pub fn build_cab_stage(
    path: &Path,
    host_sample_rate: u32,
    ir_partition_size: usize,
    ir_normalize: bool,
) -> Result<(Box<CabStage>, CabIrSummary)> {
    let ir = CabSimIr::load(path, host_sample_rate, ir_normalize)
        .with_context(|| format!("Failed to load cabinet IR '{}'", path.display()))?;

    let partition_size = ir_partition_size.max(16);
    let conv = ConvEngine::new(&ir.samples, partition_size).map_err(|code| {
        anyhow!(
            "Failed to build UPOLS convolution engine for '{}': {code:?}",
            path.display()
        )
    })?;

    let latency_samples = conv.latency_samples();
    let num_partitions = conv.num_partitions();
    let adapter = CabSimAdapter::new(Box::new(conv))
        .map_err(|code| anyhow!("Failed to initialize CabSimAdapter: {code:?}"))?;

    let file_name = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());

    let ir_summary = CabIrSummary {
        file_name,
        original_rate: ir.original_rate,
        sample_rate: ir.sample_rate,
        ir_samples: ir.samples.len(),
        partition_size,
        num_partitions,
        latency_samples,
        normalized: ir.normalized,
    };

    info!(
        ir = %ir_summary.file_name,
        orig_sr = ir_summary.original_rate,
        sr = ir_summary.sample_rate,
        samples = ir_summary.ir_samples,
        partition = ir_summary.partition_size,
        partitions = ir_summary.num_partitions,
        latency_samples = ir_summary.latency_samples,
        normalized = ir_summary.normalized,
        "Cabinet IR loaded"
    );

    Ok((Box::new(CabStage { adapter }), ir_summary))
}

/// Audio-thread DSP processing pipeline.
///
/// Signal chain:
/// `Input Gain -> Noise Gate -> NAM Inference -> 3-Band EQ -> Cabinet IR -> Delay -> Reverb -> Output Volume -> Safety Limiter`
///
/// All buffers and models are allocated off the audio thread in [`Processor::build`]
/// or hot-swapped via [`Processor::apply_command`].
/// [`Processor::process_block`] performs zero heap allocations and zero locks.
pub struct Processor {
    gate: NoiseGate,
    nam: Option<Box<NamStage>>,
    eq: ToneStackEq,
    cab: Option<Box<CabStage>>,
    delay: DelayEffect,
    reverb: ReverbEffect,
    work_buf: Vec<f32>,
    summary: ProcessorSummary,
    swap_fade_remaining: usize,
}

impl Default for Processor {
    fn default() -> Self {
        Self::new_passthrough()
    }
}

impl Processor {
    /// Creates a clean passthrough processor with no NAM model and no cabinet IR (48 kHz default).
    pub fn new_passthrough() -> Self {
        let sr = 48_000;
        Self {
            gate: NoiseGate::new(sr),
            nam: None,
            eq: ToneStackEq::new(sr),
            cab: None,
            delay: DelayEffect::new(sr),
            reverb: ReverbEffect::new(sr),
            work_buf: vec![0.0_f32; MAX_PROCESS_BLOCK],
            summary: ProcessorSummary::default(),
            swap_fade_remaining: 0,
        }
    }

    /// Loads and prewarms the configured NAM model and cabinet IR off the audio thread.
    pub fn build(config: &ProcessorConfig, host_sample_rate: u32) -> Result<Self> {
        let mut summary = ProcessorSummary::default();

        let nam = if let Some(ref path) = config.nam_path {
            let (stage, nam_summary) = build_nam_stage(path, host_sample_rate)?;
            summary.nam_model = Some(nam_summary);
            Some(stage)
        } else {
            None
        };

        let cab = if let Some(ref path) = config.ir_path {
            let (stage, ir_summary) = build_cab_stage(
                path,
                host_sample_rate,
                config.ir_partition_size,
                config.ir_normalize,
            )?;
            summary.cab_ir = Some(ir_summary);
            Some(stage)
        } else {
            None
        };

        Ok(Self {
            gate: NoiseGate::new(host_sample_rate),
            nam,
            eq: ToneStackEq::new(host_sample_rate),
            cab,
            delay: DelayEffect::new(host_sample_rate),
            reverb: ReverbEffect::new(host_sample_rate),
            work_buf: vec![0.0_f32; MAX_PROCESS_BLOCK],
            summary,
            swap_fade_remaining: 0,
        })
    }

    /// Creates a processor with an in-memory cabinet IR (useful for unit tests and synthetic setups).
    #[cfg(test)]
    fn with_ir_samples(ir_samples: &[f32], partition_size: usize) -> Result<Self> {
        let sr = 48_000;
        let conv = ConvEngine::new(ir_samples, partition_size)
            .map_err(|code| anyhow!("ConvEngine init failed: {code:?}"))?;
        let adapter = CabSimAdapter::new(Box::new(conv))
            .map_err(|code| anyhow!("CabSimAdapter init failed: {code:?}"))?;
        Ok(Self {
            gate: NoiseGate::new(sr),
            nam: None,
            eq: ToneStackEq::new(sr),
            cab: Some(Box::new(CabStage { adapter })),
            delay: DelayEffect::new(sr),
            reverb: ReverbEffect::new(sr),
            work_buf: vec![0.0_f32; MAX_PROCESS_BLOCK],
            summary: ProcessorSummary::default(),
            swap_fade_remaining: 0,
        })
    }

    pub fn summary(&self) -> &ProcessorSummary {
        &self.summary
    }

    /// Returns the current noise gate gain (`0.0` = closed, `1.0` = open) for UI LED display.
    #[inline]
    pub fn gate_gain(&self) -> f32 {
        self.gate.current_gain()
    }

    /// Applies a lock-free hot-swap command on the audio thread.
    ///
    /// Any replaced stage is pushed into `trash_prod` so it is deallocated on the UI thread
    /// rather than calling `drop` inside the real-time audio callback.
    pub fn apply_command(&mut self, cmd: DspCommand, trash_prod: &mut HeapProd<DspTrash>) {
        match cmd {
            DspCommand::SetNam(new_nam) => {
                if let Some(old_nam) = std::mem::replace(&mut self.nam, new_nam) {
                    let _ = trash_prod.try_push(DspTrash::Nam(old_nam));
                }
                self.swap_fade_remaining = SWAP_FADE_SAMPLES;
            }
            DspCommand::SetCab(new_cab) => {
                if let Some(old_cab) = std::mem::replace(&mut self.cab, new_cab) {
                    let _ = trash_prod.try_push(DspTrash::Cab(old_cab));
                }
                self.swap_fade_remaining = SWAP_FADE_SAMPLES;
            }
        }
    }

    /// Processes a mono audio block in-place on the real-time audio thread.
    ///
    /// Real-time safe: zero heap allocations, zero locks, zero panics.
    pub fn process_block(&mut self, samples: &mut [f32], params: &DspParams) {
        if samples.is_empty() {
            return;
        }

        let input_gain = db_to_linear(params.input_gain_db);
        let output_gain = db_to_linear(params.output_volume_db);

        for chunk in samples.chunks_mut(MAX_PROCESS_BLOCK) {
            let n = chunk.len();

            // Stage 1: Input Gain (and guard against non-finite inputs before neural inference)
            for s in chunk.iter_mut() {
                let v = if s.is_finite() { *s } else { 0.0 };
                *s = v * input_gain;
            }

            // Stage 1b: Pre-Amp Noise Gate
            self.gate.process_block(chunk, params.gate);

            // Stage 2: NAM Neural Amp Inference
            if !params.amp_bypass
                && let Some(ref mut nam) = self.nam
            {
                if (nam.input_mult_adj - 1.0).abs() > 1e-6 {
                    let adj = nam.input_mult_adj;
                    for s in chunk.iter_mut() {
                        *s *= adj;
                    }
                }

                let work = &mut self.work_buf[..n];
                if let Some(ref mut resampler) = nam.resampler {
                    let model = &mut nam.model;
                    let dummy_in_r = &nam.dummy_in_r[..n];
                    let dummy_out_r = &mut nam.dummy_out_r[..n];
                    resampler.process(
                        chunk,
                        dummy_in_r,
                        work,
                        dummy_out_r,
                        |in_l, _in_r, out_l, out_r| {
                            model.process(in_l, out_l);
                            out_r.fill(0.0);
                            in_l.len()
                        },
                    );
                } else {
                    nam.model.process(chunk, work);
                }
                chunk.copy_from_slice(work);

                if (nam.output_mult_adj - 1.0).abs() > 1e-6 {
                    let adj = nam.output_mult_adj;
                    for s in chunk.iter_mut() {
                        *s *= adj;
                    }
                }
            }

            // Stage 2b: 3-Band Tone Stack EQ (Bass / Mid / Treble)
            self.eq.process_block(chunk, params.eq);

            // Stage 3: Cabinet IR Convolution (UPOLS, in-place)
            if !params.ir_bypass
                && let Some(ref mut cab) = self.cab
            {
                cab.adapter.process_block(chunk, None);
            }

            // Stage 3b: Post-Cabinet Spatial Effects (Delay -> Reverb)
            self.delay.process_block(chunk, params.delay);
            self.reverb.process_block(chunk, params.reverb);

            // Stage 4: Output Volume + Optional Swap Fade-In + Mandatory Safety Limiter
            for s in chunk.iter_mut() {
                let mut v = *s * output_gain;
                if self.swap_fade_remaining > 0 {
                    let done = SWAP_FADE_SAMPLES - self.swap_fade_remaining;
                    let ramp = done as f32 / SWAP_FADE_SAMPLES as f32;
                    v *= ramp;
                    self.swap_fade_remaining -= 1;
                }
                *s = safety_limit(v);
            }
        }
    }
}

/// Converts decibels to a linear amplitude multiplier.
#[inline]
pub fn db_to_linear(db: f32) -> f32 {
    if !db.is_finite() {
        return 1.0;
    }
    10.0_f32.powf(db / 20.0)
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
    use crate::state::create_dsp_queues;
    use ringbuf::traits::Consumer;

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

    #[test]
    fn db_to_linear_matches_reference_values() {
        assert!((db_to_linear(0.0) - 1.0).abs() < 1e-6);
        assert!((db_to_linear(6.0206) - 2.0).abs() < 1e-3);
        assert!((db_to_linear(-6.0206) - 0.5).abs() < 1e-3);
        assert!((db_to_linear(20.0) - 10.0).abs() < 1e-4);
    }

    #[test]
    fn process_block_applies_gain_and_safety_limiter() {
        let mut proc = Processor::new_passthrough();
        let mut buf = [0.25_f32, -0.5, f32::NAN, 2.0];
        let params = DspParams {
            input_gain_db: 6.0206, // ~2x
            ..DspParams::default()
        };
        proc.process_block(&mut buf, &params);
        assert!((buf[0] - 0.5).abs() < 1e-3);
        assert!(buf[1] <= -0.95 && buf[1] >= -1.0);
        assert_eq!(buf[2], 0.0);
        assert!(buf[3] <= 1.0 && buf[3] > 0.95);
    }

    #[test]
    fn cab_ir_delta_impulse_preserves_signal_with_partition_latency() {
        // Unit impulse IR at index 0 -> should act as a pure delay of `partition_size` samples.
        let partition = 64;
        let mut ir = vec![0.0_f32; 128];
        ir[0] = 1.0;

        let mut proc = Processor::with_ir_samples(&ir, partition).expect("build cab IR processor");
        let params = DspParams::default();

        let mut block1 = vec![0.0_f32; partition];
        block1[0] = 0.5;
        block1[10] = -0.25;
        proc.process_block(&mut block1, &params);

        // First partition is algorithmic latency (silence).
        assert!(block1.iter().all(|&s| s.abs() < 1e-5));

        let mut block2 = vec![0.0_f32; partition];
        proc.process_block(&mut block2, &params);

        assert!((block2[0] - 0.5).abs() < 1e-4, "got {}", block2[0]);
        assert!((block2[10] + 0.25).abs() < 1e-4, "got {}", block2[10]);
    }

    #[test]
    fn cab_ir_bypass_skips_convolution_latency() {
        let partition = 64;
        let mut ir = vec![0.0_f32; 128];
        ir[0] = 1.0;

        let mut proc = Processor::with_ir_samples(&ir, partition).expect("build cab IR processor");
        let params = DspParams {
            ir_bypass: true,
            ..DspParams::default()
        };

        let mut block = vec![0.0_f32; partition];
        block[0] = 0.42;
        proc.process_block(&mut block, &params);

        assert!((block[0] - 0.42).abs() < 1e-6);
    }

    #[test]
    fn hot_swap_returns_old_stage_to_trash_queue_and_fades_in() {
        let partition = 64;
        let mut ir = vec![0.0_f32; 128];
        ir[0] = 1.0;

        let mut proc = Processor::with_ir_samples(&ir, partition).expect("build cab IR processor");
        let (mut ui_handle, mut audio_handle) = create_dsp_queues(8);

        // Send a command to clear the cabinet IR.
        assert!(ui_handle.send_command(DspCommand::SetCab(None)).is_ok());

        // Audio thread drains command queue -> old CabStage must move to trash queue.
        while let Some(cmd) = audio_handle.cmd_cons.try_pop() {
            proc.apply_command(cmd, &mut audio_handle.trash_prod);
        }

        // UI thread drains trash queue -> exactly 1 old stage dropped off-RT.
        assert_eq!(ui_handle.drain_trash(), 1);
        assert_eq!(ui_handle.drain_trash(), 0);

        // First sample after swap starts at 0.0 (fade-in) and ramps up smoothly.
        let mut block = vec![0.5_f32; SWAP_FADE_SAMPLES + 4];
        proc.process_block(&mut block, &DspParams::default());
        assert_eq!(block[0], 0.0);
        assert!(block[SWAP_FADE_SAMPLES / 2] > 0.2 && block[SWAP_FADE_SAMPLES / 2] < 0.3);
        assert!((block[SWAP_FADE_SAMPLES] - 0.5).abs() < 1e-6);
    }
}
