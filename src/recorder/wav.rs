//! Pure-Rust mono WAV streaming writer, reader, linear resampler, and sidecar JSON metadata I/O.
//!
//! Writes standard 16-bit PCM mono WAV files for broad compatibility with Windows media players
//! and DAWs, and reads 16-bit / 24-bit / 32-bit PCM and 32-bit IEEE float WAV files (mono or
//! stereo downmixed to mono).

use std::fs::File;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};

use crate::recorder::{PlaybackTrack, RecordingMetadata, sidecar_metadata_path};

const WAV_HEADER_SIZE: usize = 44;
const FORMAT_PCM: u16 = 1;
const FORMAT_IEEE_FLOAT: u16 = 3;

/// Streaming 16-bit PCM mono WAV writer used on the dedicated background recording worker thread.
pub struct StreamingWavWriter {
    writer: BufWriter<File>,
    sample_rate: u32,
    samples_written: u64,
    finalized: bool,
}

impl StreamingWavWriter {
    /// Creates a new WAV file at `path` (creating parent directories if needed) and writes a
    /// placeholder 44-byte RIFF/WAVE header.
    pub fn create(path: &Path, sample_rate: u32) -> Result<Self> {
        if sample_rate == 0 {
            bail!("WAV sample rate must be greater than 0");
        }
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).with_context(|| {
                format!(
                    "Failed to create recording directory '{}'",
                    parent.display()
                )
            })?;
        }

        let file = File::create(path)
            .with_context(|| format!("Failed to create WAV file '{}'", path.display()))?;
        let mut writer = BufWriter::with_capacity(64 * 1024, file);
        let header = build_pcm16_mono_header(sample_rate, 0);
        writer
            .write_all(&header)
            .with_context(|| format!("Failed to write WAV header to '{}'", path.display()))?;

        Ok(Self {
            writer,
            sample_rate,
            samples_written: 0,
            finalized: false,
        })
    }

    /// Appends normalized `f32` samples (`[-1.0, 1.0]`) encoded as little-endian 16-bit PCM.
    pub fn write_samples(&mut self, samples: &[f32]) -> Result<()> {
        for &s in samples {
            let clamped = if s.is_finite() {
                s.clamp(-1.0, 1.0)
            } else {
                0.0
            };
            let pcm = (clamped * i16::MAX as f32).round() as i16;
            self.writer.write_all(&pcm.to_le_bytes())?;
        }
        self.samples_written = self.samples_written.saturating_add(samples.len() as u64);
        Ok(())
    }

    /// Flushes buffered audio and backpatches the RIFF and `data` chunk sizes in the header.
    pub fn finalize(mut self) -> Result<u64> {
        self.finalize_in_place()?;
        Ok(self.samples_written)
    }

    fn finalize_in_place(&mut self) -> Result<()> {
        if self.finalized {
            return Ok(());
        }
        self.writer.flush()?;
        let data_bytes = (self.samples_written.saturating_mul(2)).min(u32::MAX as u64) as u32;
        let header = build_pcm16_mono_header(self.sample_rate, data_bytes);
        let file = self.writer.get_mut();
        file.seek(SeekFrom::Start(0))?;
        file.write_all(&header)?;
        file.flush()?;
        self.finalized = true;
        Ok(())
    }
}

impl Drop for StreamingWavWriter {
    fn drop(&mut self) {
        if !self.finalized {
            let _ = self.finalize_in_place();
        }
    }
}

fn build_pcm16_mono_header(sample_rate: u32, data_bytes: u32) -> [u8; WAV_HEADER_SIZE] {
    let mut h = [0u8; WAV_HEADER_SIZE];
    let riff_size = data_bytes.saturating_add(36);
    let byte_rate = sample_rate.saturating_mul(2); // 1 ch * 2 bytes/sample
    let block_align: u16 = 2;
    let bits_per_sample: u16 = 16;

    h[0..4].copy_from_slice(b"RIFF");
    h[4..8].copy_from_slice(&riff_size.to_le_bytes());
    h[8..12].copy_from_slice(b"WAVE");
    h[12..16].copy_from_slice(b"fmt ");
    h[16..20].copy_from_slice(&16u32.to_le_bytes());
    h[20..22].copy_from_slice(&FORMAT_PCM.to_le_bytes());
    h[22..24].copy_from_slice(&1u16.to_le_bytes()); // mono
    h[24..28].copy_from_slice(&sample_rate.to_le_bytes());
    h[28..32].copy_from_slice(&byte_rate.to_le_bytes());
    h[32..34].copy_from_slice(&block_align.to_le_bytes());
    h[34..36].copy_from_slice(&bits_per_sample.to_le_bytes());
    h[36..40].copy_from_slice(b"data");
    h[40..44].copy_from_slice(&data_bytes.to_le_bytes());
    h
}

/// Saves mono `f32` samples to a 16-bit PCM WAV file and optionally writes sidecar JSON metadata.
pub fn save_wav_with_metadata(
    wav_path: &Path,
    samples: &[f32],
    sample_rate: u32,
    metadata: Option<&RecordingMetadata>,
) -> Result<()> {
    let mut writer = StreamingWavWriter::create(wav_path, sample_rate)?;
    writer.write_samples(samples)?;
    writer.finalize()?;

    if let Some(meta) = metadata {
        save_sidecar_metadata(wav_path, meta)?;
    }
    Ok(())
}

/// Writes the sidecar `<stem>.amprec.json` metadata file alongside `wav_path`.
pub fn save_sidecar_metadata(wav_path: &Path, metadata: &RecordingMetadata) -> Result<()> {
    let meta_path = sidecar_metadata_path(wav_path);
    let json = serde_json::to_string_pretty(metadata)
        .context("Failed to serialize recording metadata to JSON")?;
    std::fs::write(&meta_path, json).with_context(|| {
        format!(
            "Failed to write recording metadata '{}'",
            meta_path.display()
        )
    })?;
    Ok(())
}

/// Loads sidecar `<stem>.amprec.json` metadata if present alongside `wav_path`.
pub fn load_sidecar_metadata(wav_path: &Path) -> Option<RecordingMetadata> {
    let meta_path = sidecar_metadata_path(wav_path);
    if !meta_path.exists() {
        return None;
    }
    let json = std::fs::read_to_string(&meta_path).ok()?;
    serde_json::from_str::<RecordingMetadata>(&json).ok()
}

/// Decoded mono audio returned by [`read_wav_mono`].
#[derive(Debug, Clone)]
pub struct DecodedWav {
    pub samples: Vec<f32>,
    pub sample_rate: u32,
}

/// Reads a WAV file into normalized mono `f32` samples.
///
/// Supports 16/24/32-bit PCM and 32-bit IEEE float, mono or multi-channel (averaged to mono).
pub fn read_wav_mono(path: &Path) -> Result<DecodedWav> {
    let mut file = File::open(path)
        .with_context(|| format!("Failed to open WAV file '{}'", path.display()))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .with_context(|| format!("Failed to read WAV file '{}'", path.display()))?;

    parse_wav_bytes(&bytes)
        .with_context(|| format!("Invalid or unsupported WAV file '{}'", path.display()))
}

fn parse_wav_bytes(bytes: &[u8]) -> Result<DecodedWav> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        bail!("Missing RIFF/WAVE header");
    }

    let mut offset = 12usize;
    let mut audio_format: Option<u16> = None;
    let mut channels: u16 = 0;
    let mut sample_rate: u32 = 0;
    let mut bits_per_sample: u16 = 0;
    let mut data_slice: Option<&[u8]> = None;

    while offset + 8 <= bytes.len() {
        let chunk_id = &bytes[offset..offset + 4];
        let chunk_size =
            u32::from_le_bytes(bytes[offset + 4..offset + 8].try_into().unwrap()) as usize;
        offset += 8;

        let chunk_end = offset.saturating_add(chunk_size).min(bytes.len());
        let chunk_data = &bytes[offset..chunk_end];

        if chunk_id == b"fmt " {
            if chunk_data.len() < 16 {
                bail!("Truncated WAV fmt chunk");
            }
            let fmt_tag = u16::from_le_bytes(chunk_data[0..2].try_into().unwrap());
            channels = u16::from_le_bytes(chunk_data[2..4].try_into().unwrap());
            sample_rate = u32::from_le_bytes(chunk_data[4..8].try_into().unwrap());
            bits_per_sample = u16::from_le_bytes(chunk_data[14..16].try_into().unwrap());

            // Handle WAVE_FORMAT_EXTENSIBLE (0xFFFE) by reading SubFormat GUID first 2 bytes.
            audio_format = if fmt_tag == 0xFFFE && chunk_data.len() >= 40 {
                Some(u16::from_le_bytes(chunk_data[24..26].try_into().unwrap()))
            } else {
                Some(fmt_tag)
            };
        } else if chunk_id == b"data" {
            data_slice = Some(chunk_data);
        }

        // RIFF chunks are word-aligned (2-byte padded).
        offset = chunk_end.saturating_add(chunk_size & 1);
    }

    let fmt = audio_format.ok_or_else(|| anyhow!("Missing WAV fmt chunk"))?;
    let data = data_slice.ok_or_else(|| anyhow!("Missing WAV data chunk"))?;

    if channels == 0 || sample_rate == 0 {
        bail!("Invalid WAV channel count ({channels}) or sample rate ({sample_rate})");
    }

    let bytes_per_sample = match (fmt, bits_per_sample) {
        (FORMAT_PCM, 16) => 2usize,
        (FORMAT_PCM, 24) => 3usize,
        (FORMAT_PCM, 32) => 4usize,
        (FORMAT_IEEE_FLOAT, 32) => 4usize,
        _ => bail!(
            "Unsupported WAV format (tag={fmt}, bits={bits_per_sample}); supported: PCM 16/24/32-bit and IEEE float 32-bit"
        ),
    };

    let ch = channels as usize;
    let frame_bytes = bytes_per_sample * ch;
    let total_frames = data.len() / frame_bytes;
    let mut out = Vec::with_capacity(total_frames);
    let inv_ch = 1.0 / ch as f32;

    for frame in data.chunks_exact(frame_bytes) {
        let mut sum = 0.0_f32;
        for c in 0..ch {
            let s_bytes = &frame[c * bytes_per_sample..(c + 1) * bytes_per_sample];
            let sample = match (fmt, bits_per_sample) {
                (FORMAT_PCM, 16) => {
                    let v = i16::from_le_bytes([s_bytes[0], s_bytes[1]]);
                    v as f32 / 32768.0
                }
                (FORMAT_PCM, 24) => {
                    // Sign-extend 24-bit little-endian integer into i32.
                    let raw = (s_bytes[0] as i32)
                        | ((s_bytes[1] as i32) << 8)
                        | ((s_bytes[2] as i8 as i32) << 16);
                    raw as f32 / 8_388_608.0
                }
                (FORMAT_PCM, 32) => {
                    let v = i32::from_le_bytes([s_bytes[0], s_bytes[1], s_bytes[2], s_bytes[3]]);
                    v as f32 / 2_147_483_648.0
                }
                (FORMAT_IEEE_FLOAT, 32) => {
                    let v = f32::from_le_bytes([s_bytes[0], s_bytes[1], s_bytes[2], s_bytes[3]]);
                    if v.is_finite() { v } else { 0.0 }
                }
                _ => 0.0,
            };
            sum += sample;
        }
        out.push((sum * inv_ch).clamp(-1.0, 1.0));
    }

    Ok(DecodedWav {
        samples: out,
        sample_rate,
    })
}

/// Linearly resamples mono audio from `src_rate` to `dst_rate` off the audio thread.
pub fn resample_linear(samples: &[f32], src_rate: u32, dst_rate: u32) -> Vec<f32> {
    if samples.is_empty() || src_rate == 0 || dst_rate == 0 || src_rate == dst_rate {
        return samples.to_vec();
    }
    let ratio = dst_rate as f64 / src_rate as f64;
    let out_len = ((samples.len() as f64) * ratio).round().max(1.0) as usize;
    let mut out = Vec::with_capacity(out_len);
    let step = src_rate as f64 / dst_rate as f64;

    for i in 0..out_len {
        let pos = i as f64 * step;
        let idx = pos.floor() as usize;
        let frac = (pos - idx as f64) as f32;
        let s0 = samples[idx.min(samples.len() - 1)];
        let s1 = samples[(idx + 1).min(samples.len() - 1)];
        out.push(s0 + (s1 - s0) * frac);
    }
    out
}

/// Loads a `.wav` file (and optional sidecar `.amprec.json`) into a [`PlaybackTrack`] resampled
/// to `target_sample_rate` ready for lock-free playback on the audio thread.
pub fn load_playback_track(path: &Path, target_sample_rate: u32) -> Result<PlaybackTrack> {
    let decoded = read_wav_mono(path)?;
    let samples = if target_sample_rate > 0 && decoded.sample_rate != target_sample_rate {
        resample_linear(&decoded.samples, decoded.sample_rate, target_sample_rate)
    } else {
        decoded.samples
    };
    let effective_sr = if target_sample_rate > 0 {
        target_sample_rate
    } else {
        decoded.sample_rate
    };
    let metadata = load_sidecar_metadata(path);
    let display_name = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());

    Ok(PlaybackTrack {
        samples,
        sample_rate: effective_sr,
        metadata,
        source_path: Some(path.to_path_buf()),
        display_name,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recorder::TimeSignature;

    #[test]
    fn streaming_wav_write_and_read_round_trip_with_sidecar_metadata() {
        let tmp_dir = std::env::temp_dir().join(format!("amp_rs_wav_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        let wav_path = tmp_dir.join("test_take.wav");

        let input: Vec<f32> = (0..1024)
            .map(|i| ((i as f32 * 0.05).sin() * 0.75).clamp(-1.0, 1.0))
            .collect();

        let mut writer = StreamingWavWriter::create(&wav_path, 48_000).expect("create wav");
        writer.write_samples(&input[..512]).expect("write chunk 1");
        writer.write_samples(&input[512..]).expect("write chunk 2");
        let total = writer.finalize().expect("finalize wav");
        assert_eq!(total, 1024);

        let meta = RecordingMetadata {
            bpm: 132.5,
            time_signature: TimeSignature::THREE_FOUR,
            sample_rate: 48_000,
            total_samples: 1024,
            youtube_video_id: Some("dQw4w9WgXcQ".to_string()),
            youtube_sync_offset_ms: -25,
            ..Default::default()
        };
        save_sidecar_metadata(&wav_path, &meta).expect("save sidecar");

        let track = load_playback_track(&wav_path, 48_000).expect("load playback track");
        assert_eq!(track.sample_rate, 48_000);
        assert_eq!(track.samples.len(), 1024);
        assert_eq!(track.metadata, Some(meta));
        for (a, b) in input.iter().zip(track.samples.iter()) {
            assert!((a - b).abs() < 2e-4, "sample mismatch: {a} vs {b}");
        }

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn parse_ieee_float_stereo_wav_downmixes_to_mono() {
        let mut bytes = Vec::new();
        let data_bytes: u32 = 2 * 2 * 4; // 2 frames * 2 ch * 4 bytes
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data_bytes).to_le_bytes());
        bytes.extend_from_slice(b"WAVE");
        bytes.extend_from_slice(b"fmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&FORMAT_IEEE_FLOAT.to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&44_100u32.to_le_bytes());
        bytes.extend_from_slice(&(44_100u32 * 8).to_le_bytes());
        bytes.extend_from_slice(&8u16.to_le_bytes());
        bytes.extend_from_slice(&32u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_bytes.to_le_bytes());
        // Frame 0: L=0.8, R=0.2 -> avg 0.5
        bytes.extend_from_slice(&0.8_f32.to_le_bytes());
        bytes.extend_from_slice(&0.2_f32.to_le_bytes());
        // Frame 1: L=-0.4, R=-0.6 -> avg -0.5
        bytes.extend_from_slice(&(-0.4_f32).to_le_bytes());
        bytes.extend_from_slice(&(-0.6_f32).to_le_bytes());

        let decoded = parse_wav_bytes(&bytes).expect("parse float wav");
        assert_eq!(decoded.sample_rate, 44_100);
        assert_eq!(decoded.samples.len(), 2);
        assert!((decoded.samples[0] - 0.5).abs() < 1e-6);
        assert!((decoded.samples[1] + 0.5).abs() < 1e-6);
    }

    #[test]
    fn resample_linear_adjusts_length_proportionally() {
        let src = vec![0.5_f32; 44_100];
        let resampled = resample_linear(&src, 44_100, 48_000);
        assert_eq!(resampled.len(), 48_000);
        assert!((resampled[1000] - 0.5).abs() < 1e-5);
    }
}
