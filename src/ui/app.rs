use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, RichText, Sense, Stroke, Vec2};
use tracing::{error, info, warn};

use crate::audio::asio_host::{
    AsioConfig, AsioHost, OutputMode, list_asio_devices, list_wasapi_output_devices,
};
use crate::dsp::effects::{DelayParams, EqParams, NoiseGateParams, ReverbParams};
use crate::dsp::processor::{
    CabIrSummary, CabStage, NamModelSummary, NamStage, ProcessorConfig, build_cab_stage,
    build_nam_stage,
};
use crate::dsp::tuner::{GuitarTuner, TunerReading};
use crate::preset::{PRESET_FORMAT_VERSION, Preset};
use crate::state::{DspCommand, SharedState};

/// Initial configuration passed from CLI arguments into the GUI application.
#[derive(Debug, Clone)]
pub struct GuiLaunchConfig {
    pub asio: AsioConfig,
    pub dsp: ProcessorConfig,
    pub input_gain_db: f32,
    pub output_volume_db: f32,
    pub amp_bypass: bool,
    pub ir_bypass: bool,
    pub initial_preset: Option<Preset>,
    pub initial_preset_name: Option<String>,
}

/// Result sent back from the background asset-loader thread to the UI thread.
enum LoadResult {
    Nam {
        path: PathBuf,
        outcome: anyhow::Result<(Box<NamStage>, NamModelSummary)>,
    },
    Cab {
        path: PathBuf,
        outcome: anyhow::Result<(Box<CabStage>, CabIrSummary)>,
    },
}

/// Smoothed peak meter with peak-hold and latched clip indicator.
#[derive(Debug, Clone)]
struct MeterState {
    display_linear: f32,
    peak_hold_linear: f32,
    peak_hold_time: Instant,
    clipped: bool,
    clip_time: Option<Instant>,
    clip_threshold: f32,
}

impl MeterState {
    fn new(clip_threshold: f32) -> Self {
        Self {
            display_linear: 0.0,
            peak_hold_linear: 0.0,
            peak_hold_time: Instant::now(),
            clipped: false,
            clip_time: None,
            clip_threshold,
        }
    }

    fn update(&mut self, raw_peak: f32, dt_secs: f32, now: Instant) {
        let peak = if raw_peak.is_finite() {
            raw_peak.clamp(0.0, 2.0)
        } else {
            0.0
        };

        // Fast attack, smooth exponential release (~18 dB/s feel)
        if peak >= self.display_linear {
            self.display_linear = peak;
        } else {
            let decay = (-dt_secs * 7.5).exp();
            self.display_linear = (self.display_linear * decay).max(peak);
            if self.display_linear < 1e-5 {
                self.display_linear = 0.0;
            }
        }

        // Peak hold for 1.2 seconds, then fall gently
        if peak >= self.peak_hold_linear {
            self.peak_hold_linear = peak;
            self.peak_hold_time = now;
        } else if now.duration_since(self.peak_hold_time) > Duration::from_millis(1200) {
            let decay = (-dt_secs * 4.0).exp();
            self.peak_hold_linear *= decay;
            if self.peak_hold_linear < 1e-5 {
                self.peak_hold_linear = 0.0;
            }
        }

        if peak >= self.clip_threshold {
            self.clipped = true;
            self.clip_time = Some(now);
        }
    }

    fn clear_clip(&mut self) {
        self.clipped = false;
        self.clip_time = None;
    }

    fn reset(&mut self) {
        self.display_linear = 0.0;
        self.peak_hold_linear = 0.0;
        self.clear_clip();
    }
}

/// Smoothed telemetry shown in the status header so numbers don't flicker at 60 FPS.
#[derive(Debug, Clone, Default)]
struct TelemetryDisplay {
    dsp_avg_us: f64,
    dsp_max_us: u64,
    cpu_pct: f64,
    block_frames: u32,
    overruns: u64,
    underruns: u64,
    stream_errors: u64,
    // Accumulators for the current ~250 ms display window
    acc_avg_sum: f64,
    acc_samples: u32,
    acc_max_us: u64,
}

pub struct AmpApp {
    state: Arc<SharedState>,
    host: Option<AsioHost>,

    // Audio I/O configuration & device lists
    asio_config: AsioConfig,
    dsp_config: ProcessorConfig,
    asio_devices: Vec<String>,
    wasapi_devices: Vec<String>,
    audio_error: Option<String>,
    show_io_settings: bool,

    // Cached DSP parameter values synced to SharedState atomics
    input_gain_db: f32,
    output_volume_db: f32,
    amp_bypass: bool,
    ir_bypass: bool,

    // Phase 4 Effects state
    gate: NoiseGateParams,
    eq: EqParams,
    delay: DelayParams,
    reverb: ReverbParams,

    // Phase 4 Tuner state
    show_tuner: bool,
    tuner: GuitarTuner,
    tuner_scratch: Vec<f32>,
    tuner_reading: Option<TunerReading>,
    last_tuner_detect: Instant,
    last_tuner_reading_time: Option<Instant>,

    // Phase 4 Preset state
    active_preset_name: Option<String>,
    preset_status: Option<String>,

    // Active model / IR metadata & async loading state
    nam_summary: Option<NamModelSummary>,
    cab_summary: Option<CabIrSummary>,
    loading_nam: bool,
    loading_cab: bool,
    load_error: Option<String>,
    load_tx: Sender<LoadResult>,
    load_rx: Receiver<LoadResult>,

    // Real-time meters & telemetry
    input_meter: MeterState,
    output_meter: MeterState,
    telemetry: TelemetryDisplay,
    last_frame: Instant,
    last_telemetry_flush: Instant,
}

impl AmpApp {
    pub fn new(cc: &eframe::CreationContext<'_>, launch: GuiLaunchConfig) -> Self {
        configure_visuals_and_fonts(&cc.egui_ctx);

        let state = Arc::new(SharedState::new());

        let (
            input_gain_db,
            output_volume_db,
            amp_bypass,
            ir_bypass,
            gate,
            eq,
            delay,
            reverb,
            mut dsp_config,
        ) = if let Some(ref preset) = launch.initial_preset {
            let mut dsp = launch.dsp.clone();
            if dsp.nam_path.is_none() {
                dsp.nam_path = preset.nam_path.clone();
            }
            if dsp.ir_path.is_none() {
                dsp.ir_path = preset.ir_path.clone();
            }
            (
                preset.input_gain_db,
                preset.output_volume_db,
                preset.amp_bypass,
                preset.ir_bypass,
                NoiseGateParams {
                    enabled: preset.gate_enabled,
                    threshold_db: preset.gate_threshold_db,
                },
                EqParams {
                    enabled: preset.eq_enabled,
                    bass_db: preset.eq_bass_db,
                    mid_db: preset.eq_mid_db,
                    treble_db: preset.eq_treble_db,
                },
                DelayParams {
                    enabled: preset.delay_enabled,
                    time_ms: preset.delay_time_ms,
                    feedback: preset.delay_feedback,
                    mix: preset.delay_mix,
                },
                ReverbParams {
                    enabled: preset.reverb_enabled,
                    room_size: preset.reverb_room_size,
                    damping: preset.reverb_damping,
                    mix: preset.reverb_mix,
                },
                dsp,
            )
        } else {
            (
                launch.input_gain_db,
                launch.output_volume_db,
                launch.amp_bypass,
                launch.ir_bypass,
                NoiseGateParams::default(),
                EqParams::default(),
                DelayParams::default(),
                ReverbParams::default(),
                launch.dsp,
            )
        };

        // Ensure paths that no longer exist on disk don't prevent startup.
        if let Some(ref p) = dsp_config.nam_path
            && !p.exists()
        {
            warn!(path = %p.display(), "Initial NAM path does not exist; skipping");
            dsp_config.nam_path = None;
        }
        if let Some(ref p) = dsp_config.ir_path
            && !p.exists()
        {
            warn!(path = %p.display(), "Initial IR path does not exist; skipping");
            dsp_config.ir_path = None;
        }

        let asio_devices = list_asio_devices().unwrap_or_default();
        let wasapi_devices = list_wasapi_output_devices().unwrap_or_default();
        let (load_tx, load_rx) = mpsc::channel();

        let now = Instant::now();
        let mut app = Self {
            state,
            host: None,
            asio_config: launch.asio,
            dsp_config,
            asio_devices,
            wasapi_devices,
            audio_error: None,
            show_io_settings: false,
            input_gain_db,
            output_volume_db,
            amp_bypass,
            ir_bypass,
            gate,
            eq,
            delay,
            reverb,
            show_tuner: false,
            tuner: GuitarTuner::new(),
            tuner_scratch: vec![0.0_f32; 2048],
            tuner_reading: None,
            last_tuner_detect: now,
            last_tuner_reading_time: None,
            active_preset_name: launch.initial_preset_name,
            preset_status: None,
            nam_summary: None,
            cab_summary: None,
            loading_nam: false,
            loading_cab: false,
            load_error: None,
            load_tx,
            load_rx,
            input_meter: MeterState::new(0.99),
            output_meter: MeterState::new(0.95),
            telemetry: TelemetryDisplay::default(),
            last_frame: now,
            last_telemetry_flush: now,
        };

        app.sync_all_params_to_state();
        app.start_audio_engine();
        app
    }

    fn sync_all_params_to_state(&self) {
        self.state.set_input_gain_db(self.input_gain_db);
        self.state.set_output_volume_db(self.output_volume_db);
        self.state.set_amp_bypass(self.amp_bypass);
        self.state.set_ir_bypass(self.ir_bypass);

        self.state.set_gate_enabled(self.gate.enabled);
        self.state.set_gate_threshold_db(self.gate.threshold_db);

        self.state.set_eq_enabled(self.eq.enabled);
        self.state.set_eq_bass_db(self.eq.bass_db);
        self.state.set_eq_mid_db(self.eq.mid_db);
        self.state.set_eq_treble_db(self.eq.treble_db);

        self.state.set_delay_enabled(self.delay.enabled);
        self.state.set_delay_time_ms(self.delay.time_ms);
        self.state.set_delay_feedback(self.delay.feedback);
        self.state.set_delay_mix(self.delay.mix);

        self.state.set_reverb_enabled(self.reverb.enabled);
        self.state.set_reverb_room_size(self.reverb.room_size);
        self.state.set_reverb_damping(self.reverb.damping);
        self.state.set_reverb_mix(self.reverb.mix);

        self.state.set_tuner_enabled(self.show_tuner);
    }

    fn build_current_preset(&self) -> Preset {
        Preset {
            version: PRESET_FORMAT_VERSION,
            nam_path: self.dsp_config.nam_path.clone(),
            ir_path: self.dsp_config.ir_path.clone(),
            input_gain_db: self.input_gain_db,
            output_volume_db: self.output_volume_db,
            amp_bypass: self.amp_bypass,
            ir_bypass: self.ir_bypass,
            gate_enabled: self.gate.enabled,
            gate_threshold_db: self.gate.threshold_db,
            eq_enabled: self.eq.enabled,
            eq_bass_db: self.eq.bass_db,
            eq_mid_db: self.eq.mid_db,
            eq_treble_db: self.eq.treble_db,
            delay_enabled: self.delay.enabled,
            delay_time_ms: self.delay.time_ms,
            delay_feedback: self.delay.feedback,
            delay_mix: self.delay.mix,
            reverb_enabled: self.reverb.enabled,
            reverb_room_size: self.reverb.room_size,
            reverb_damping: self.reverb.damping,
            reverb_mix: self.reverb.mix,
        }
    }

    fn initial_preset_dir() -> Option<PathBuf> {
        let candidate = PathBuf::from("presets");
        if candidate.is_dir() {
            std::fs::canonicalize(candidate).ok()
        } else {
            std::env::current_dir().ok()
        }
    }

    fn save_preset_dialog(&mut self) {
        let mut dialog = rfd::FileDialog::new()
            .set_title("Save Amp-rs Preset")
            .add_filter("Amp-rs Preset (JSON)", &["json"])
            .set_file_name("my_tone.json");
        if let Some(dir) = Self::initial_preset_dir() {
            dialog = dialog.set_directory(dir);
        }
        let Some(path) = dialog.save_file() else {
            return;
        };

        let preset = self.build_current_preset();
        match preset.save_to_file(&path) {
            Ok(()) => {
                let name = path
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.display().to_string());
                self.active_preset_name = Some(name.clone());
                self.preset_status = Some(format!("Saved preset '{name}'"));
                self.load_error = None;
                info!(path = %path.display(), "Preset saved");
            }
            Err(err) => {
                error!(error = %err, "Failed to save preset");
                self.load_error = Some(format!("Preset save failed: {err:#}"));
            }
        }
    }

    fn load_preset_dialog(&mut self) {
        let mut dialog = rfd::FileDialog::new()
            .set_title("Load Amp-rs Preset")
            .add_filter("Amp-rs Preset (JSON)", &["json"]);
        if let Some(dir) = Self::initial_preset_dir() {
            dialog = dialog.set_directory(dir);
        }
        let Some(path) = dialog.pick_file() else {
            return;
        };

        match Preset::load_from_file(&path) {
            Ok(preset) => {
                let name = path
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.display().to_string());
                self.apply_preset(preset, Some(name.clone()));
                self.preset_status = Some(format!("Loaded preset '{name}'"));
                info!(path = %path.display(), "Preset loaded");
            }
            Err(err) => {
                error!(error = %err, "Failed to load preset");
                self.load_error = Some(format!("Preset load failed: {err:#}"));
            }
        }
    }

    fn apply_preset(&mut self, preset: Preset, preset_name: Option<String>) {
        self.input_gain_db = preset.input_gain_db;
        self.output_volume_db = preset.output_volume_db;
        self.amp_bypass = preset.amp_bypass;
        self.ir_bypass = preset.ir_bypass;

        self.gate = NoiseGateParams {
            enabled: preset.gate_enabled,
            threshold_db: preset.gate_threshold_db,
        };
        self.eq = EqParams {
            enabled: preset.eq_enabled,
            bass_db: preset.eq_bass_db,
            mid_db: preset.eq_mid_db,
            treble_db: preset.eq_treble_db,
        };
        self.delay = DelayParams {
            enabled: preset.delay_enabled,
            time_ms: preset.delay_time_ms,
            feedback: preset.delay_feedback,
            mix: preset.delay_mix,
        };
        self.reverb = ReverbParams {
            enabled: preset.reverb_enabled,
            room_size: preset.reverb_room_size,
            damping: preset.reverb_damping,
            mix: preset.reverb_mix,
        };

        self.active_preset_name = preset_name;
        self.load_error = None;
        self.sync_all_params_to_state();

        // Hot-swap NAM model if changed
        if preset.nam_path != self.dsp_config.nam_path {
            match preset.nam_path {
                Some(path) => self.spawn_load_nam(path),
                None => self.clear_nam(),
            }
        }

        // Hot-swap Cabinet IR if changed
        if preset.ir_path != self.dsp_config.ir_path {
            match preset.ir_path {
                Some(path) => self.spawn_load_cab(path),
                None => self.clear_cab(),
            }
        }
    }

    fn refresh_device_lists(&mut self) {
        self.asio_devices = list_asio_devices().unwrap_or_default();
        self.wasapi_devices = list_wasapi_output_devices().unwrap_or_default();
    }

    fn stop_audio_engine(&mut self) {
        if let Some(mut host) = self.host.take() {
            host.drain_dsp_trash();
            drop(host);
            info!("Audio engine stopped from GUI");
        }
        self.input_meter.reset();
        self.output_meter.reset();
    }

    fn start_audio_engine(&mut self) {
        self.stop_audio_engine();
        self.state.reset_counters();
        self.audio_error = None;

        match AsioHost::start(&self.asio_config, &self.dsp_config, Arc::clone(&self.state)) {
            Ok(host) => {
                self.nam_summary = host.info.dsp_summary.nam_model.clone();
                self.cab_summary = host.info.dsp_summary.cab_ir.clone();
                self.host = Some(host);
                self.load_error = None;
            }
            Err(err) => {
                error!(error = %err, "Failed to start audio engine");
                self.audio_error = Some(format!("{err:#}"));
                self.show_io_settings = true;
            }
        }
    }

    fn active_sample_rate(&self) -> u32 {
        self.host
            .as_ref()
            .map(|h| h.info.output_sample_rate)
            .unwrap_or(48_000)
    }

    fn initial_asset_dir() -> Option<PathBuf> {
        let candidate = PathBuf::from("assets");
        if candidate.is_dir() {
            std::fs::canonicalize(candidate).ok()
        } else {
            None
        }
    }

    fn pick_and_load_nam(&mut self) {
        let mut dialog = rfd::FileDialog::new()
            .set_title("Select Neural Amp Modeler (.nam / .namb) file")
            .add_filter("NAM Model", &["nam", "namb"]);

        if let Some(dir) = self
            .dsp_config
            .nam_path
            .as_ref()
            .and_then(|p| p.parent())
            .filter(|p| p.is_dir())
            .map(|p| p.to_path_buf())
            .or_else(Self::initial_asset_dir)
        {
            dialog = dialog.set_directory(dir);
        }

        let Some(path) = dialog.pick_file() else {
            return;
        };

        self.spawn_load_nam(path);
    }

    fn spawn_load_nam(&mut self, path: PathBuf) {
        self.loading_nam = true;
        self.load_error = None;

        let host_sr = self.active_sample_rate();
        let tx = self.load_tx.clone();
        std::thread::spawn(move || {
            let outcome = build_nam_stage(&path, host_sr);
            let _ = tx.send(LoadResult::Nam { path, outcome });
        });
    }

    fn clear_nam(&mut self) {
        self.dsp_config.nam_path = None;
        self.nam_summary = None;
        self.loading_nam = false;
        self.load_error = None;

        if let Some(ref mut host) = self.host
            && host.send_dsp_command(DspCommand::SetNam(None)).is_err()
        {
            warn!("DSP command queue full while clearing NAM model");
            self.load_error = Some("DSP command queue is busy; try again.".to_string());
        }
    }

    fn pick_and_load_cab(&mut self) {
        let mut dialog = rfd::FileDialog::new()
            .set_title("Select Cabinet Impulse Response (.wav) file")
            .add_filter("WAV Impulse Response", &["wav", "WAV"]);

        if let Some(dir) = self
            .dsp_config
            .ir_path
            .as_ref()
            .and_then(|p| p.parent())
            .filter(|p| p.is_dir())
            .map(|p| p.to_path_buf())
            .or_else(Self::initial_asset_dir)
        {
            dialog = dialog.set_directory(dir);
        }

        let Some(path) = dialog.pick_file() else {
            return;
        };

        self.spawn_load_cab(path);
    }

    fn spawn_load_cab(&mut self, path: PathBuf) {
        self.loading_cab = true;
        self.load_error = None;

        let host_sr = self.active_sample_rate();
        let partition_size = self.dsp_config.ir_partition_size;
        let normalize = self.dsp_config.ir_normalize;
        let tx = self.load_tx.clone();
        std::thread::spawn(move || {
            let outcome = build_cab_stage(&path, host_sr, partition_size, normalize);
            let _ = tx.send(LoadResult::Cab { path, outcome });
        });
    }

    fn clear_cab(&mut self) {
        self.dsp_config.ir_path = None;
        self.cab_summary = None;
        self.loading_cab = false;
        self.load_error = None;

        if let Some(ref mut host) = self.host
            && host.send_dsp_command(DspCommand::SetCab(None)).is_err()
        {
            warn!("DSP command queue full while clearing cabinet IR");
            self.load_error = Some("DSP command queue is busy; try again.".to_string());
        }
    }

    fn poll_background_loads(&mut self) {
        while let Ok(res) = self.load_rx.try_recv() {
            match res {
                LoadResult::Nam { path, outcome } => {
                    self.loading_nam = false;
                    match outcome {
                        Ok((stage, summary)) => {
                            self.dsp_config.nam_path = Some(path);
                            self.nam_summary = Some(summary);
                            self.load_error = None;
                            if let Some(ref mut host) = self.host {
                                if let Err(cmd) = host.send_dsp_command(DspCommand::SetNam(Some(stage))) {
                                    drop(cmd);
                                    self.load_error = Some(
                                        "Audio thread queue full; could not swap NAM model.".to_string(),
                                    );
                                }
                            } else {
                                // Engine is stopped; stage will be rebuilt on next start from dsp_config.
                                drop(stage);
                            }
                        }
                        Err(err) => {
                            error!(error = %err, "Failed to load NAM model");
                            self.load_error = Some(format!("NAM load failed: {err:#}"));
                        }
                    }
                }
                LoadResult::Cab { path, outcome } => {
                    self.loading_cab = false;
                    match outcome {
                        Ok((stage, summary)) => {
                            self.dsp_config.ir_path = Some(path);
                            self.cab_summary = Some(summary);
                            self.load_error = None;
                            if let Some(ref mut host) = self.host {
                                if let Err(cmd) = host.send_dsp_command(DspCommand::SetCab(Some(stage))) {
                                    drop(cmd);
                                    self.load_error = Some(
                                        "Audio thread queue full; could not swap Cabinet IR.".to_string(),
                                    );
                                }
                            } else {
                                drop(stage);
                            }
                        }
                        Err(err) => {
                            error!(error = %err, "Failed to load Cabinet IR");
                            self.load_error = Some(format!("IR load failed: {err:#}"));
                        }
                    }
                }
            }
        }
    }

    fn update_meters_and_telemetry(&mut self) {
        let now = Instant::now();
        let dt = now.duration_since(self.last_frame).as_secs_f32().clamp(0.001, 0.1);
        self.last_frame = now;

        let snap = self.state.take_meter_snapshot();

        self.input_meter.update(snap.selected_in_peak, dt, now);
        self.output_meter.update(snap.output_peak, dt, now);

        self.telemetry.overruns = snap.overruns;
        self.telemetry.underruns = snap.underruns;
        self.telemetry.stream_errors = snap.input_errors + snap.output_errors;
        if snap.block_frames > 0 {
            self.telemetry.block_frames = snap.block_frames;
        }

        if snap.dsp_avg_us > 0.0 || snap.dsp_max_us > 0 {
            self.telemetry.acc_avg_sum += snap.dsp_avg_us;
            self.telemetry.acc_samples += 1;
            self.telemetry.acc_max_us = self.telemetry.acc_max_us.max(snap.dsp_max_us);
        }

        if now.duration_since(self.last_telemetry_flush) >= Duration::from_millis(250) {
            self.last_telemetry_flush = now;
            if self.telemetry.acc_samples > 0 {
                let avg = self.telemetry.acc_avg_sum / self.telemetry.acc_samples as f64;
                self.telemetry.dsp_avg_us = avg;
                self.telemetry.dsp_max_us = self.telemetry.acc_max_us;

                let out_sr = self.active_sample_rate();
                let frames = self.telemetry.block_frames;
                if frames > 0 && out_sr > 0 {
                    let budget_us = (frames as f64 / out_sr as f64) * 1_000_000.0;
                    self.telemetry.cpu_pct = (avg / budget_us) * 100.0;
                } else {
                    self.telemetry.cpu_pct = 0.0;
                }
            } else if self.host.is_none() {
                self.telemetry.dsp_avg_us = 0.0;
                self.telemetry.dsp_max_us = 0;
                self.telemetry.cpu_pct = 0.0;
            }

            self.telemetry.acc_avg_sum = 0.0;
            self.telemetry.acc_samples = 0;
            self.telemetry.acc_max_us = 0;
        }
    }

    fn update_tuner(&mut self) {
        if !self.show_tuner {
            return;
        }
        let now = Instant::now();
        let sr = self
            .host
            .as_ref()
            .map(|h| h.info.input_sample_rate)
            .unwrap_or(48_000);

        if let Some(ref mut host) = self.host {
            loop {
                let n = host.pop_tuner_samples(&mut self.tuner_scratch);
                if n == 0 {
                    break;
                }
                self.tuner.push_samples(&self.tuner_scratch[..n]);
            }
        }

        if now.duration_since(self.last_tuner_detect) >= Duration::from_millis(45) {
            self.last_tuner_detect = now;
            if let Some(reading) = self.tuner.detect(sr) {
                self.tuner_reading = Some(reading);
                self.last_tuner_reading_time = Some(now);
            } else if self
                .last_tuner_reading_time
                .is_some_and(|t| now.duration_since(t) > Duration::from_millis(800))
            {
                self.tuner_reading = None;
            }
        }
    }

    fn render_header(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading(RichText::new("Amp-rs").strong().size(20.0));
            let subtitle = if let Some(ref name) = self.active_preset_name {
                format!("Preset: {name}")
            } else {
                "NAM · Cab IR · FX · Tuner".to_string()
            };
            ui.label(
                RichText::new(subtitle)
                    .color(Color32::from_gray(155))
                    .size(12.0),
            );

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let io_label = if self.show_io_settings {
                    "Audio I/O ▲"
                } else {
                    "Audio I/O ▼"
                };
                if ui.button(io_label).clicked() {
                    self.show_io_settings = !self.show_io_settings;
                    if self.show_io_settings {
                        self.refresh_device_lists();
                    }
                }

                let tuner_btn = egui::Button::new(
                    RichText::new(if self.show_tuner { "Tuner ON" } else { "Tuner" }).color(
                        if self.show_tuner {
                            Color32::WHITE
                        } else {
                            Color32::from_gray(220)
                        },
                    ),
                )
                .fill(if self.show_tuner {
                    Color32::from_rgb(45, 110, 175)
                } else {
                    ui.visuals().widgets.inactive.weak_bg_fill
                });
                if ui.add(tuner_btn).clicked() {
                    self.show_tuner = !self.show_tuner;
                    self.state.set_tuner_enabled(self.show_tuner);
                    if !self.show_tuner {
                        self.tuner.clear();
                        self.tuner_reading = None;
                    }
                }

                if ui.button("Save Preset").clicked() {
                    self.save_preset_dialog();
                }
                if ui.button("Load Preset").clicked() {
                    self.load_preset_dialog();
                }

                if self.host.is_some() {
                    if ui.button("Stop").clicked() {
                        self.stop_audio_engine();
                    }
                    status_pill(ui, "RUNNING", Color32::from_rgb(34, 139, 74));
                } else {
                    if ui.button("Start Audio").clicked() {
                        self.start_audio_engine();
                    }
                    status_pill(ui, "STOPPED", Color32::from_rgb(170, 60, 60));
                }
            });
        });

        if let Some(ref msg) = self.preset_status {
            ui.add_space(2.0);
            ui.label(
                RichText::new(msg)
                    .size(11.5)
                    .color(Color32::from_rgb(120, 200, 150)),
            );
        }
    }

    fn render_tuner_panel(&mut self, ui: &mut egui::Ui) {
        if !self.show_tuner {
            return;
        }

        ui.add_space(6.0);
        egui::Frame::group(ui.style())
            .fill(Color32::from_rgb(22, 26, 34))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(egui::Margin::same(12))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("CHROMATIC TUNER (A4 = 440 Hz)").strong().size(13.0));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            RichText::new("E2 · A2 · D3 · G3 · B3 · E4")
                                .size(11.0)
                                .color(Color32::from_gray(140))
                                .monospace(),
                        );
                    });
                });

                ui.add_space(6.0);

                let (note_str, hz_str, cents_val, in_tune) = match self.tuner_reading {
                    Some(r) => (
                        format!("{}{}", r.note_name, r.octave),
                        format!("{:.1} Hz", r.frequency_hz),
                        Some(r.cents),
                        r.cents.abs() <= 3.5,
                    ),
                    None => ("--".to_string(), "Play a single string...".to_string(), None, false),
                };

                ui.horizontal(|ui| {
                    let note_color = if in_tune {
                        Color32::from_rgb(80, 230, 125)
                    } else if cents_val.is_some() {
                        Color32::from_rgb(245, 205, 95)
                    } else {
                        Color32::from_gray(110)
                    };

                    ui.add_sized(
                        [76.0, 40.0],
                        egui::Label::new(RichText::new(note_str).strong().size(30.0).color(note_color)),
                    );

                    ui.vertical(|ui| {
                        // Visual cents bar (-50 .. 0 .. +50)
                        let bar_w = (ui.available_width() - 95.0).max(140.0);
                        let (rect, _) =
                            ui.allocate_exact_size(Vec2::new(bar_w, 22.0), Sense::hover());
                        let p = ui.painter();
                        p.rect_filled(rect, 4.0, Color32::from_rgb(14, 16, 20));
                        p.rect_stroke(
                            rect,
                            4.0,
                            Stroke::new(1.0_f32, Color32::from_rgb(52, 58, 70)),
                            egui::StrokeKind::Inside,
                        );

                        let center_x = rect.center().x;
                        // Green center in-tune target band (±3.5 cents)
                        let band_half = (3.5 / 50.0) * (rect.width() * 0.5);
                        let target_rect = egui::Rect::from_min_max(
                            egui::pos2(center_x - band_half, rect.min.y + 2.0),
                            egui::pos2(center_x + band_half, rect.max.y - 2.0),
                        );
                        p.rect_filled(target_rect, 1.0, Color32::from_rgba_unmultiplied(50, 170, 90, 55));

                        // Center tick
                        p.line_segment(
                            [
                                egui::pos2(center_x, rect.min.y + 2.0),
                                egui::pos2(center_x, rect.max.y - 2.0),
                            ],
                            Stroke::new(1.5_f32, Color32::from_gray(130)),
                        );

                        // Moving needle
                        if let Some(cents) = cents_val {
                            let norm = (cents / 50.0).clamp(-1.0, 1.0);
                            let needle_x = center_x + norm * (rect.width() * 0.5 - 4.0);
                            let needle_color = if in_tune {
                                Color32::from_rgb(80, 235, 130)
                            } else if cents.abs() <= 15.0 {
                                Color32::from_rgb(245, 200, 75)
                            } else {
                                Color32::from_rgb(240, 85, 85)
                            };
                            p.line_segment(
                                [
                                    egui::pos2(needle_x, rect.min.y + 2.0),
                                    egui::pos2(needle_x, rect.max.y - 2.0),
                                ],
                                Stroke::new(3.5_f32, needle_color),
                            );
                        }

                        ui.horizontal(|ui| {
                            ui.label(RichText::new(hz_str).monospace().size(11.5).color(Color32::from_gray(175)));
                            if let Some(cents) = cents_val {
                                let cent_text = if in_tune {
                                    format!("IN TUNE ({cents:+.1} c)")
                                } else if cents < 0.0 {
                                    format!("FLAT ({cents:+.1} c)")
                                } else {
                                    format!("SHARP ({cents:+.1} c)")
                                };
                                ui.label(
                                    RichText::new(cent_text)
                                        .monospace()
                                        .size(11.5)
                                        .color(note_color),
                                );
                            }
                        });
                    });
                });
            });
    }

    fn render_asio_status_bar(&mut self, ui: &mut egui::Ui) {
        egui::Frame::group(ui.style())
            .fill(Color32::from_rgb(24, 27, 33))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(egui::Margin::symmetric(10, 8))
            .show(ui, |ui| {
                if let Some(ref host) = self.host {
                    let info = &host.info;
                    let buffer_str = if let Some(frames) = info.actual_buffer_frames {
                        let ms = (frames as f64 / info.output_sample_rate as f64) * 1000.0;
                        format!("{frames} samples ({ms:.2} ms)")
                    } else if self.telemetry.block_frames > 0 {
                        let frames = self.telemetry.block_frames;
                        let ms = (frames as f64 / info.output_sample_rate as f64) * 1000.0;
                        format!("{frames} samples ({ms:.2} ms)")
                    } else {
                        format!("{:?}", info.buffer_size)
                    };

                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new("In:").strong().color(Color32::from_gray(170)));
                        ui.label(format!(
                            "{} (Ch{})",
                            info.input_device_name,
                            info.selected_input_channel + 1
                        ));
                        ui.separator();
                        ui.label(RichText::new("Out:").strong().color(Color32::from_gray(170)));
                        ui.label(format!(
                            "{:?} · {}",
                            info.output_mode, info.output_device_name
                        ));
                    });

                    ui.add_space(4.0);

                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new("Sample Rate:").color(Color32::from_gray(160)));
                        ui.label(
                            RichText::new(format!("{} Hz", info.output_sample_rate)).strong(),
                        );
                        ui.separator();
                        ui.label(RichText::new("Buffer:").color(Color32::from_gray(160)));
                        ui.label(RichText::new(buffer_str).strong());
                        ui.separator();

                        let cpu_color = if self.telemetry.cpu_pct >= 75.0 {
                            Color32::from_rgb(235, 87, 87)
                        } else if self.telemetry.cpu_pct >= 50.0 {
                            Color32::from_rgb(235, 185, 70)
                        } else {
                            Color32::from_rgb(100, 210, 140)
                        };
                        ui.label(RichText::new("DSP:").color(Color32::from_gray(160)));
                        ui.label(
                            RichText::new(format!(
                                "{:.0} µs avg / {} µs max ({:.1}%)",
                                self.telemetry.dsp_avg_us,
                                self.telemetry.dsp_max_us,
                                self.telemetry.cpu_pct
                            ))
                            .color(cpu_color)
                            .monospace(),
                        );

                        ui.separator();
                        let xruns = self.telemetry.overruns + self.telemetry.underruns;
                        let xrun_color = if xruns > 0 {
                            Color32::from_rgb(235, 185, 70)
                        } else {
                            Color32::from_gray(160)
                        };
                        let xrun_text = format!(
                            "Xruns: {}/{}",
                            self.telemetry.overruns, self.telemetry.underruns
                        );
                        if ui
                            .add(
                                egui::Label::new(RichText::new(xrun_text).color(xrun_color).monospace())
                                    .sense(Sense::click()),
                            )
                            .on_hover_text("Overruns / Underruns (click to reset)")
                            .clicked()
                        {
                            self.state.reset_counters();
                        }
                    });
                } else {
                    ui.label(
                        RichText::new("Audio engine is stopped. Click 'Start Audio' or open 'Audio I/O' to select devices.")
                            .color(Color32::from_gray(180)),
                    );
                }

                if let Some(ref err) = self.audio_error {
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(format!("Audio Error: {err}"))
                            .color(Color32::from_rgb(240, 100, 100)),
                    );
                }
            });
    }

    fn render_io_settings(&mut self, ui: &mut egui::Ui) {
        if !self.show_io_settings {
            return;
        }

        ui.add_space(6.0);
        egui::Frame::group(ui.style())
            .fill(Color32::from_rgb(28, 31, 38))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(egui::Margin::same(10))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Audio I/O Settings").strong());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Apply & Reconnect").clicked() {
                            self.start_audio_engine();
                        }
                        if ui.button("Refresh Devices").clicked() {
                            self.refresh_device_lists();
                        }
                    });
                });

                ui.add_space(6.0);

                egui::Grid::new("audio_io_grid")
                    .num_columns(2)
                    .spacing([12.0, 6.0])
                    .show(ui, |ui| {
                        ui.label("ASIO Input Device:");
                        let current_asio = self
                            .asio_config
                            .device_hint
                            .clone()
                            .unwrap_or_else(|| "(Default ASIO)".to_string());
                        egui::ComboBox::from_id_salt("asio_device_combo")
                            .selected_text(&current_asio)
                            .width(340.0)
                            .show_ui(ui, |ui| {
                                if ui
                                    .selectable_label(self.asio_config.device_hint.is_none(), "(Default ASIO)")
                                    .clicked()
                                {
                                    self.asio_config.device_hint = None;
                                }
                                for name in &self.asio_devices {
                                    let selected = self
                                        .asio_config
                                        .device_hint
                                        .as_deref()
                                        .is_some_and(|h| h.eq_ignore_ascii_case(name));
                                    if ui.selectable_label(selected, name).clicked() {
                                        self.asio_config.device_hint = Some(name.clone());
                                    }
                                }
                            });
                        ui.end_row();

                        ui.label("Input Channel:");
                        let available_channels = self
                            .host
                            .as_ref()
                            .map(|h| (h.info.input_channels as usize).max(2))
                            .unwrap_or(2);
                        let channel_label = |idx: usize| -> String {
                            match idx {
                                0 => "Ch 1 (Mic / Line)".to_string(),
                                1 => "Ch 2 (Guitar Hi-Z · AG03/AG06)".to_string(),
                                n => format!("Ch {}", n + 1),
                            }
                        };
                        if available_channels <= 2 {
                            ui.horizontal(|ui| {
                                ui.selectable_value(
                                    &mut self.asio_config.input_channel,
                                    0,
                                    channel_label(0),
                                );
                                ui.selectable_value(
                                    &mut self.asio_config.input_channel,
                                    1,
                                    channel_label(1),
                                );
                            });
                        } else {
                            let selected_text = channel_label(self.asio_config.input_channel);
                            egui::ComboBox::from_id_salt("input_channel_combo")
                                .selected_text(selected_text)
                                .width(260.0)
                                .show_ui(ui, |ui| {
                                    for idx in 0..available_channels {
                                        ui.selectable_value(
                                            &mut self.asio_config.input_channel,
                                            idx,
                                            channel_label(idx),
                                        );
                                    }
                                });
                        }
                        ui.end_row();

                        ui.label("Output Mode:");
                        ui.horizontal(|ui| {
                            ui.selectable_value(
                                &mut self.asio_config.output_mode,
                                OutputMode::Asio,
                                "ASIO (AG03 / AG06 - Lowest Latency)",
                            );
                            ui.selectable_value(
                                &mut self.asio_config.output_mode,
                                OutputMode::Wasapi,
                                "WASAPI (Wireless / Windows Out)",
                            );
                        });
                        ui.end_row();

                        if self.asio_config.output_mode == OutputMode::Wasapi {
                            ui.label("WASAPI Output Device:");
                            let current_wasapi = self
                                .asio_config
                                .output_device_hint
                                .clone()
                                .unwrap_or_else(|| "(Windows Default)".to_string());
                            egui::ComboBox::from_id_salt("wasapi_device_combo")
                                .selected_text(&current_wasapi)
                                .width(340.0)
                                .show_ui(ui, |ui| {
                                    if ui
                                        .selectable_label(
                                            self.asio_config.output_device_hint.is_none(),
                                            "(Windows Default)",
                                        )
                                        .clicked()
                                    {
                                        self.asio_config.output_device_hint = None;
                                    }
                                    for name in &self.wasapi_devices {
                                        let selected = self
                                            .asio_config
                                            .output_device_hint
                                            .as_deref()
                                            .is_some_and(|h| h.eq_ignore_ascii_case(name));
                                        if ui.selectable_label(selected, name).clicked() {
                                            self.asio_config.output_device_hint = Some(name.clone());
                                        }
                                    }
                                });
                            ui.end_row();
                        }
                    });
            });
    }

    fn render_model_cards(&mut self, ui: &mut egui::Ui) {
        if let Some(ref err) = self.load_error {
            let mut dismiss = false;
            egui::Frame::group(ui.style())
                .fill(Color32::from_rgb(60, 26, 26))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(egui::Margin::symmetric(10, 6))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(err).color(Color32::from_rgb(255, 160, 160)));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("Dismiss").clicked() {
                                dismiss = true;
                            }
                        });
                    });
                });
            if dismiss {
                self.load_error = None;
            }
            ui.add_space(6.0);
        }

        // --- NAM Amp Card ---
        egui::Frame::group(ui.style())
            .fill(Color32::from_rgb(28, 31, 38))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(egui::Margin::same(12))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("NAM AMP MODEL").strong().size(14.0));
                    if self.loading_nam {
                        ui.spinner();
                        ui.label(RichText::new("Loading & prewarming...").color(Color32::from_rgb(120, 190, 255)));
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.checkbox(&mut self.amp_bypass, "Bypass Amp").changed() {
                            self.state.set_amp_bypass(self.amp_bypass);
                        }
                        if ui
                            .add_enabled(
                                self.nam_summary.is_some() && !self.loading_nam,
                                egui::Button::new("Clear"),
                            )
                            .clicked()
                        {
                            self.clear_nam();
                        }
                        if ui
                            .add_enabled(!self.loading_nam, egui::Button::new("Load .nam..."))
                            .clicked()
                        {
                            self.pick_and_load_nam();
                        }
                    });
                });

                ui.add_space(4.0);

                if let Some(ref nam) = self.nam_summary {
                    let name_color = if self.amp_bypass {
                        Color32::from_gray(130)
                    } else {
                        Color32::from_rgb(240, 210, 130)
                    };
                    ui.label(RichText::new(&nam.file_name).strong().size(15.0).color(name_color));
                    let resample_text = if nam.resampled {
                        format!(
                            " · Resampled -> {} Hz (+{} smp)",
                            self.active_sample_rate(),
                            nam.resampler_latency_samples
                        )
                    } else {
                        String::new()
                    };
                    ui.label(
                        RichText::new(format!(
                            "{} ({}) · {} Hz{resample_text}",
                            nam.architecture, nam.topology, nam.model_sample_rate
                        ))
                        .size(12.0)
                        .color(Color32::from_gray(160)),
                    );
                } else {
                    ui.label(
                        RichText::new("No NAM model loaded (Clean Passthrough)")
                            .italics()
                            .color(Color32::from_gray(140)),
                    );
                }
            });

        ui.add_space(8.0);

        // --- Cabinet IR Card ---
        egui::Frame::group(ui.style())
            .fill(Color32::from_rgb(28, 31, 38))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(egui::Margin::same(12))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("CABINET IR").strong().size(14.0));
                    if self.loading_cab {
                        ui.spinner();
                        ui.label(RichText::new("Loading IR...").color(Color32::from_rgb(120, 190, 255)));
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.checkbox(&mut self.ir_bypass, "Bypass IR").changed() {
                            self.state.set_ir_bypass(self.ir_bypass);
                        }
                        if ui
                            .add_enabled(
                                self.cab_summary.is_some() && !self.loading_cab,
                                egui::Button::new("Clear"),
                            )
                            .clicked()
                        {
                            self.clear_cab();
                        }
                        if ui
                            .add_enabled(!self.loading_cab, egui::Button::new("Load IR (.wav)..."))
                            .clicked()
                        {
                            self.pick_and_load_cab();
                        }
                    });
                });

                ui.add_space(4.0);

                if let Some(ref ir) = self.cab_summary {
                    let name_color = if self.ir_bypass {
                        Color32::from_gray(130)
                    } else {
                        Color32::from_rgb(130, 215, 240)
                    };
                    ui.label(RichText::new(&ir.file_name).strong().size(15.0).color(name_color));
                    let lat_ms = (ir.latency_samples as f64 / ir.sample_rate.max(1) as f64) * 1000.0;
                    ui.label(
                        RichText::new(format!(
                            "{} samples @ {} Hz · Partition {} ({:.2} ms latency)",
                            ir.ir_samples, ir.sample_rate, ir.partition_size, lat_ms
                        ))
                        .size(12.0)
                        .color(Color32::from_gray(160)),
                    );
                } else {
                    ui.label(
                        RichText::new("No Cabinet IR loaded")
                            .italics()
                            .color(Color32::from_gray(140)),
                    );
                }
            });
    }

    fn render_gain_and_meters(&mut self, ui: &mut egui::Ui) {
        egui::Frame::group(ui.style())
            .fill(Color32::from_rgb(28, 31, 38))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(egui::Margin::same(12))
            .show(ui, |ui| {
                ui.label(RichText::new("GAIN STAGING & LEVEL METERS").strong().size(14.0));
                ui.add_space(8.0);

                // Input Gain Slider
                ui.horizontal(|ui| {
                    ui.add_sized([105.0, 20.0], egui::Label::new("Input Gain"));
                    let slider = egui::Slider::new(&mut self.input_gain_db, -24.0..=36.0)
                        .suffix(" dB")
                        .fixed_decimals(1);
                    if ui.add_sized([ui.available_width() - 62.0, 20.0], slider).changed() {
                        self.state.set_input_gain_db(self.input_gain_db);
                    }
                    if ui.small_button("0 dB").clicked() {
                        self.input_gain_db = 0.0;
                        self.state.set_input_gain_db(0.0);
                    }
                });

                ui.add_space(4.0);

                // Output Volume Slider
                ui.horizontal(|ui| {
                    ui.add_sized([105.0, 20.0], egui::Label::new("Output Volume"));
                    let slider = egui::Slider::new(&mut self.output_volume_db, -48.0..=18.0)
                        .suffix(" dB")
                        .fixed_decimals(1);
                    if ui.add_sized([ui.available_width() - 62.0, 20.0], slider).changed() {
                        self.state.set_output_volume_db(self.output_volume_db);
                    }
                    if ui.small_button("0 dB").clicked() {
                        self.output_volume_db = 0.0;
                        self.state.set_output_volume_db(0.0);
                    }
                });

                ui.add_space(10.0);
                ui.separator();
                ui.add_space(8.0);

                // Input Level Meter
                let in_label = format!("Input (Ch{})", self.asio_config.input_channel + 1);
                draw_level_meter(ui, &in_label, &mut self.input_meter, "CLIP");

                ui.add_space(6.0);

                // Output Level Meter
                draw_level_meter(ui, "Output (Post)", &mut self.output_meter, "LIMIT");
            });
    }

    fn render_gate_and_eq_card(&mut self, ui: &mut egui::Ui) {
        egui::Frame::group(ui.style())
            .fill(Color32::from_rgb(28, 31, 38))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(egui::Margin::same(12))
            .show(ui, |ui| {
                // --- Pre-Amp Noise Gate ---
                ui.horizontal(|ui| {
                    ui.label(RichText::new("NOISE GATE (PRE-AMP)").strong().size(13.5));
                    if self.gate.enabled {
                        let open = self.state.gate_gain() > 0.5;
                        let (label, color) = if open {
                            ("OPEN", Color32::from_rgb(38, 145, 80))
                        } else {
                            ("GATED", Color32::from_rgb(175, 115, 35))
                        };
                        status_pill(ui, label, color);
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.checkbox(&mut self.gate.enabled, "Enable Gate").changed() {
                            self.state.set_gate_enabled(self.gate.enabled);
                        }
                    });
                });

                ui.add_space(4.0);
                ui.add_enabled_ui(self.gate.enabled, |ui| {
                    ui.horizontal(|ui| {
                        ui.add_sized([105.0, 20.0], egui::Label::new("Threshold"));
                        let slider = egui::Slider::new(&mut self.gate.threshold_db, -80.0..=-10.0)
                            .suffix(" dB")
                            .fixed_decimals(1);
                        if ui.add_sized([ui.available_width() - 62.0, 20.0], slider).changed() {
                            self.state.set_gate_threshold_db(self.gate.threshold_db);
                        }
                        if ui.small_button("-50 dB").clicked() {
                            self.gate.threshold_db = -50.0;
                            self.state.set_gate_threshold_db(-50.0);
                        }
                    });
                });

                ui.add_space(8.0);
                ui.separator();
                ui.add_space(6.0);

                // --- 3-Band Tone Stack EQ ---
                ui.horizontal(|ui| {
                    ui.label(RichText::new("3-BAND TONE STACK EQ").strong().size(13.5));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.checkbox(&mut self.eq.enabled, "Enable EQ").changed() {
                            self.state.set_eq_enabled(self.eq.enabled);
                        }
                        if ui.small_button("Flat (0 dB)").clicked() {
                            self.eq.bass_db = 0.0;
                            self.eq.mid_db = 0.0;
                            self.eq.treble_db = 0.0;
                            self.state.set_eq_bass_db(0.0);
                            self.state.set_eq_mid_db(0.0);
                            self.state.set_eq_treble_db(0.0);
                        }
                    });
                });

                ui.add_space(4.0);
                ui.add_enabled_ui(self.eq.enabled, |ui| {
                    ui.horizontal(|ui| {
                        ui.add_sized([105.0, 20.0], egui::Label::new("Bass (120 Hz)"));
                        let slider = egui::Slider::new(&mut self.eq.bass_db, -12.0..=12.0)
                            .suffix(" dB")
                            .fixed_decimals(1);
                        if ui.add_sized([ui.available_width() - 8.0, 20.0], slider).changed() {
                            self.state.set_eq_bass_db(self.eq.bass_db);
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.add_sized([105.0, 20.0], egui::Label::new("Mid (800 Hz)"));
                        let slider = egui::Slider::new(&mut self.eq.mid_db, -12.0..=12.0)
                            .suffix(" dB")
                            .fixed_decimals(1);
                        if ui.add_sized([ui.available_width() - 8.0, 20.0], slider).changed() {
                            self.state.set_eq_mid_db(self.eq.mid_db);
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.add_sized([105.0, 20.0], egui::Label::new("Treble (3.2 kHz)"));
                        let slider = egui::Slider::new(&mut self.eq.treble_db, -12.0..=12.0)
                            .suffix(" dB")
                            .fixed_decimals(1);
                        if ui.add_sized([ui.available_width() - 8.0, 20.0], slider).changed() {
                            self.state.set_eq_treble_db(self.eq.treble_db);
                        }
                    });
                });
            });
    }

    fn render_spatial_effects_card(&mut self, ui: &mut egui::Ui) {
        egui::Frame::group(ui.style())
            .fill(Color32::from_rgb(28, 31, 38))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(egui::Margin::same(12))
            .show(ui, |ui| {
                // --- Delay ---
                ui.horizontal(|ui| {
                    ui.label(RichText::new("DELAY (POST-CAB)").strong().size(13.5));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.checkbox(&mut self.delay.enabled, "Enable Delay").changed() {
                            self.state.set_delay_enabled(self.delay.enabled);
                        }
                    });
                });

                ui.add_space(4.0);
                ui.add_enabled_ui(self.delay.enabled, |ui| {
                    ui.horizontal(|ui| {
                        ui.add_sized([105.0, 20.0], egui::Label::new("Time"));
                        let slider = egui::Slider::new(&mut self.delay.time_ms, 20.0..=1000.0)
                            .suffix(" ms")
                            .fixed_decimals(0);
                        if ui.add_sized([ui.available_width() - 8.0, 20.0], slider).changed() {
                            self.state.set_delay_time_ms(self.delay.time_ms);
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.add_sized([105.0, 20.0], egui::Label::new("Feedback"));
                        let mut fb_pct = self.delay.feedback * 100.0;
                        let slider = egui::Slider::new(&mut fb_pct, 0.0..=85.0)
                            .suffix(" %")
                            .fixed_decimals(0);
                        if ui.add_sized([ui.available_width() - 8.0, 20.0], slider).changed() {
                            self.delay.feedback = fb_pct / 100.0;
                            self.state.set_delay_feedback(self.delay.feedback);
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.add_sized([105.0, 20.0], egui::Label::new("Mix"));
                        let mut mix_pct = self.delay.mix * 100.0;
                        let slider = egui::Slider::new(&mut mix_pct, 0.0..=100.0)
                            .suffix(" %")
                            .fixed_decimals(0);
                        if ui.add_sized([ui.available_width() - 8.0, 20.0], slider).changed() {
                            self.delay.mix = mix_pct / 100.0;
                            self.state.set_delay_mix(self.delay.mix);
                        }
                    });
                });

                ui.add_space(8.0);
                ui.separator();
                ui.add_space(6.0);

                // --- Reverb ---
                ui.horizontal(|ui| {
                    ui.label(RichText::new("REVERB (FREEVERB)").strong().size(13.5));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.checkbox(&mut self.reverb.enabled, "Enable Reverb").changed() {
                            self.state.set_reverb_enabled(self.reverb.enabled);
                        }
                    });
                });

                ui.add_space(4.0);
                ui.add_enabled_ui(self.reverb.enabled, |ui| {
                    ui.horizontal(|ui| {
                        ui.add_sized([105.0, 20.0], egui::Label::new("Room Size"));
                        let mut size_pct = self.reverb.room_size * 100.0;
                        let slider = egui::Slider::new(&mut size_pct, 0.0..=100.0)
                            .suffix(" %")
                            .fixed_decimals(0);
                        if ui.add_sized([ui.available_width() - 8.0, 20.0], slider).changed() {
                            self.reverb.room_size = size_pct / 100.0;
                            self.state.set_reverb_room_size(self.reverb.room_size);
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.add_sized([105.0, 20.0], egui::Label::new("Damping"));
                        let mut damp_pct = self.reverb.damping * 100.0;
                        let slider = egui::Slider::new(&mut damp_pct, 0.0..=100.0)
                            .suffix(" %")
                            .fixed_decimals(0);
                        if ui.add_sized([ui.available_width() - 8.0, 20.0], slider).changed() {
                            self.reverb.damping = damp_pct / 100.0;
                            self.state.set_reverb_damping(self.reverb.damping);
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.add_sized([105.0, 20.0], egui::Label::new("Mix"));
                        let mut mix_pct = self.reverb.mix * 100.0;
                        let slider = egui::Slider::new(&mut mix_pct, 0.0..=100.0)
                            .suffix(" %")
                            .fixed_decimals(0);
                        if ui.add_sized([ui.available_width() - 8.0, 20.0], slider).changed() {
                            self.reverb.mix = mix_pct / 100.0;
                            self.state.set_reverb_mix(self.reverb.mix);
                        }
                    });
                });
            });
    }
}

impl eframe::App for AmpApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // 1. Always drain old swapped-out DSP stages on the UI thread (never drop on audio thread).
        if let Some(ref mut host) = self.host {
            host.drain_dsp_trash();
        }

        // 2. Receive any completed background .nam / .wav loads and hot-swap them lock-free.
        self.poll_background_loads();

        // 3. Update level meters, smoothed DSP CPU telemetry, and optional tuner.
        self.update_meters_and_telemetry();
        self.update_tuner();

        // 4. Request smooth 60 FPS repaints while audio or loading is active.
        if self.host.is_some() || self.loading_nam || self.loading_cab {
            ctx.request_repaint_after(Duration::from_millis(16));
        }

        egui::CentralPanel::default()
            .frame(
                egui::Frame::central_panel(&ctx.style())
                    .fill(Color32::from_rgb(18, 20, 25))
                    .inner_margin(egui::Margin::same(14)),
            )
            .show(ctx, |ui| {
                self.render_header(ui);
                ui.add_space(8.0);
                self.render_asio_status_bar(ui);
                self.render_io_settings(ui);
                self.render_tuner_panel(ui);
                ui.add_space(8.0);

                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        self.render_model_cards(ui);
                        ui.add_space(8.0);
                        self.render_gate_and_eq_card(ui);
                        ui.add_space(8.0);
                        self.render_spatial_effects_card(ui);
                        ui.add_space(8.0);
                        self.render_gain_and_meters(ui);
                    });
            });
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.state.running.store(false, Ordering::Relaxed);
        self.stop_audio_engine();
    }
}

fn status_pill(ui: &mut egui::Ui, text: &str, color: Color32) {
    egui::Frame::new()
        .fill(color)
        .corner_radius(CornerRadius::same(10))
        .inner_margin(egui::Margin::symmetric(8, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(text).strong().size(11.0).color(Color32::WHITE));
        });
}

/// Converts a linear amplitude (`0.0..=1.0+`) into dBFS clamped at `-60.0 dB`.
fn linear_to_dbfs(linear: f32) -> f32 {
    if linear <= 1e-4 {
        -60.0
    } else {
        (20.0 * linear.log10()).clamp(-60.0, 6.0)
    }
}

/// Normalizes a dBFS value in `[-60.0, 0.0]` to `[0.0, 1.0]` for meter bar rendering.
fn dbfs_to_norm(db: f32) -> f32 {
    ((db + 60.0) / 60.0).clamp(0.0, 1.0)
}

fn draw_level_meter(ui: &mut egui::Ui, label: &str, meter: &mut MeterState, clip_badge: &str) {
    let db = linear_to_dbfs(meter.display_linear);
    let norm = dbfs_to_norm(db);
    let hold_norm = dbfs_to_norm(linear_to_dbfs(meter.peak_hold_linear));

    ui.horizontal(|ui| {
        ui.add_sized([105.0, 18.0], egui::Label::new(label));

        let bar_width = (ui.available_width() - 122.0).max(80.0);
        let (rect, _response) =
            ui.allocate_exact_size(Vec2::new(bar_width, 18.0), Sense::hover());

        let painter = ui.painter();
        painter.rect_filled(rect, 3.0, Color32::from_rgb(16, 18, 22));
        painter.rect_stroke(
            rect,
            3.0,
            Stroke::new(1.0_f32, Color32::from_rgb(52, 56, 66)),
            egui::StrokeKind::Inside,
        );

        // Draw segmented green / yellow / red fill
        if norm > 0.0 {
            let inner = rect.shrink(2.0);
            let fill_w = inner.width() * norm;

            // Thresholds: -12 dB (0.80) yellow, -3 dB (0.95) red
            let green_end = inner.width() * 0.80;
            let yellow_end = inner.width() * 0.95;

            let g_w = fill_w.min(green_end);
            if g_w > 0.0 {
                let r = egui::Rect::from_min_size(inner.min, Vec2::new(g_w, inner.height()));
                painter.rect_filled(r, 1.5, Color32::from_rgb(65, 200, 110));
            }
            if fill_w > green_end {
                let y_w = (fill_w - green_end).min(yellow_end - green_end);
                let r = egui::Rect::from_min_size(
                    egui::pos2(inner.min.x + green_end, inner.min.y),
                    Vec2::new(y_w, inner.height()),
                );
                painter.rect_filled(r, 0.0, Color32::from_rgb(235, 195, 65));
            }
            if fill_w > yellow_end {
                let r_w = fill_w - yellow_end;
                let r = egui::Rect::from_min_size(
                    egui::pos2(inner.min.x + yellow_end, inner.min.y),
                    Vec2::new(r_w, inner.height()),
                );
                painter.rect_filled(r, 0.0, Color32::from_rgb(235, 75, 75));
            }
        }

        // Peak-hold tick mark
        if hold_norm > 0.01 {
            let inner = rect.shrink(2.0);
            let x = inner.min.x + inner.width() * hold_norm;
            painter.line_segment(
                [egui::pos2(x, inner.min.y), egui::pos2(x, inner.max.y)],
                Stroke::new(2.0_f32, Color32::WHITE),
            );
        }

        // Numeric dBFS readout
        let db_text = if db <= -59.5 {
            "-inf dB".to_string()
        } else {
            format!("{db:+5.1} dB")
        };
        ui.add_sized(
            [60.0, 18.0],
            egui::Label::new(RichText::new(db_text).monospace().size(11.5)),
        );

        // Clickable CLIP / LIMIT warning indicator
        let (badge_bg, badge_fg) = if meter.clipped {
            (Color32::from_rgb(220, 50, 50), Color32::WHITE)
        } else {
            (Color32::from_rgb(40, 44, 52), Color32::from_gray(110))
        };
        let btn = egui::Button::new(RichText::new(clip_badge).strong().size(10.5).color(badge_fg))
            .fill(badge_bg)
            .min_size(Vec2::new(48.0, 18.0));
        if ui
            .add(btn)
            .on_hover_text("Click to clear clip indicator")
            .clicked()
        {
            meter.clear_clip();
        }
    });
}

/// Applies dark studio visuals and registers a Japanese-capable Windows system font fallback
/// so Japanese WASAPI device names (e.g. `スピーカー (INZONE H9...)`) and file paths render cleanly.
fn configure_visuals_and_fonts(ctx: &egui::Context) {
    ctx.set_visuals(egui::Visuals::dark());

    let mut fonts = FontDefinitions::default();
    let candidate_paths = [
        r"C:\Windows\Fonts\YuGothM.ttc",
        r"C:\Windows\Fonts\meiryo.ttc",
        r"C:\Windows\Fonts\msgothic.ttc",
    ];

    for path in candidate_paths {
        if let Ok(bytes) = std::fs::read(path) {
            fonts
                .font_data
                .insert("jp_fallback".to_owned(), Arc::new(FontData::from_owned(bytes)));
            if let Some(prop) = fonts.families.get_mut(&FontFamily::Proportional) {
                prop.push("jp_fallback".to_owned());
            }
            if let Some(mono) = fonts.families.get_mut(&FontFamily::Monospace) {
                mono.push("jp_fallback".to_owned());
            }
            ctx.set_fonts(fonts);
            break;
        }
    }
}
