use std::path::PathBuf;

use anyhow::{Context, Result, anyhow};
use neural_amp_modeler_rs::dsp::cabsim::adapter::CabSimAdapter;
use neural_amp_modeler_rs::dsp::cabsim::conv::ConvEngine;
use neural_amp_modeler_rs::dsp::cabsim::loader::CabSimIr;
use neural_amp_modeler_rs::dsp::resampling::StreamingResampleBuffer;
use neural_amp_modeler_rs::loader::{LoadOptions, load_and_build_model};
use neural_amp_modeler_rs::models::{NamModel, StaticModel};
use neural_amp_modeler_rs::SystemSnapshot;
use tracing::{info, warn};

/// Default UPOLS partition size for cabinet IR convolution (64 samples = 1.33 ms @ 48 kHz).
pub const DEFAULT_IR_PARTITION_SIZE: usize = 64;

/// Maximum mono samples processed per internal chunk without allocating.
/// Any larger host callback block is automatically split into chunks of this size.
const MAX_PROCESS_BLOCK: usize = 4096;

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
#[derive(Debug, Clone, Copy)]
pub struct DspParams {
    pub input_gain_db: f32,
    pub output_volume_db: f32,
    pub amp_bypass: bool,
    pub ir_bypass: bool,
}

impl Default for DspParams {
    fn default() -> Self {
        Self {
            input_gain_db: 0.0,
            output_volume_db: 0.0,
            amp_bypass: false,
            ir_bypass: false,
        }
    }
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

struct NamStage {
    model: Box<StaticModel>,
    input_mult_adj: f32,
    output_mult_adj: f32,
    resampler: Option<StreamingResampleBuffer>,
    /// Pre-allocated dummy right-channel scratch buffers used only when `resampler.is_some()`.
    dummy_in_r: Vec<f32>,
    dummy_out_r: Vec<f32>,
}

/// Audio-thread DSP processing pipeline.
///
/// Signal chain:
/// `Input Gain -> NAM Inference (with optional resampling) -> Cabinet IR -> Output Volume -> Safety Limiter`
///
/// All buffers and models are allocated off the audio thread in [`Processor::build`].
/// [`Processor::process_block`] performs zero heap allocations and zero locks.
pub struct Processor {
    nam: Option<NamStage>,
    cab: Option<CabSimAdapter>,
    work_buf: Vec<f32>,
    summary: ProcessorSummary,
}

impl Default for Processor {
    fn default() -> Self {
        Self::new_passthrough()
    }
}

impl Processor {
    /// Creates a clean passthrough processor with no NAM model and no cabinet IR.
    pub fn new_passthrough() -> Self {
        Self {
            nam: None,
            cab: None,
            work_buf: vec![0.0_f32; MAX_PROCESS_BLOCK],
            summary: ProcessorSummary::default(),
        }
    }

    /// Loads and prewarms the configured NAM model and cabinet IR off the audio thread.
    pub fn build(config: &ProcessorConfig, host_sample_rate: u32) -> Result<Self> {
        let mut summary = ProcessorSummary::default();

        // 1. Load optional NAM model (.nam / .namb)
        let nam = if let Some(ref path) = config.nam_path {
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

            summary.nam_model = Some(nam_summary);

            Some(NamStage {
                model,
                input_mult_adj: pair.input_mult_adj,
                output_mult_adj: pair.output_mult_adj,
                resampler,
                dummy_in_r,
                dummy_out_r,
            })
        } else {
            None
        };

        // 2. Load optional cabinet IR (.wav)
        let cab = if let Some(ref path) = config.ir_path {
            let ir = CabSimIr::load(path, host_sample_rate, config.ir_normalize)
                .with_context(|| format!("Failed to load cabinet IR '{}'", path.display()))?;

            let partition_size = config.ir_partition_size.max(16);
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

            summary.cab_ir = Some(ir_summary);
            Some(adapter)
        } else {
            None
        };

        Ok(Self {
            nam,
            cab,
            work_buf: vec![0.0_f32; MAX_PROCESS_BLOCK],
            summary,
        })
    }

    /// Creates a processor with an in-memory cabinet IR (useful for unit tests and synthetic setups).
    #[cfg(test)]
    fn with_ir_samples(ir_samples: &[f32], partition_size: usize) -> Result<Self> {
        let conv = ConvEngine::new(ir_samples, partition_size)
            .map_err(|code| anyhow!("ConvEngine init failed: {code:?}"))?;
        let adapter = CabSimAdapter::new(Box::new(conv))
            .map_err(|code| anyhow!("CabSimAdapter init failed: {code:?}"))?;
        Ok(Self {
            nam: None,
            cab: Some(adapter),
            work_buf: vec![0.0_f32; MAX_PROCESS_BLOCK],
            summary: ProcessorSummary::default(),
        })
    }

    pub fn summary(&self) -> &ProcessorSummary {
        &self.summary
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

            // Stage 3: Cabinet IR Convolution (UPOLS, in-place)
            if !params.ir_bypass
                && let Some(ref mut cab) = self.cab
            {
                cab.process_block(chunk, None);
            }

            // Stage 4: Output Volume + Mandatory Safety Limiter
            for s in chunk.iter_mut() {
                *s = safety_limit(*s * output_gain);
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
            output_volume_db: 0.0,
            amp_bypass: false,
            ir_bypass: false,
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
}
