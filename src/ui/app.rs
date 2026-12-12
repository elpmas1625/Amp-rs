use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, RichText, Sense, Stroke, Vec2};
use tracing::{error, info, warn};

use crate::audio::asio_host::{
    AsioConfig, AsioHost, OutputMode, list_asio_devices, list_wasapi_output_devices,
};
use crate::config::{APP_CONFIG_VERSION, AppConfig, AudioIoConfig, UiConfig};
use crate::dsp::effects::{DelayParams, EqParams, NoiseGateParams, ReverbParams};
use crate::dsp::processor::{
    CabIrSummary, CabStage, MAX_PEDAL_SLOTS, NamModelSummary, NamStage, PedalSlotParams,
    PedalStage, ProcessorConfig, build_cab_stage, build_nam_stage, build_pedal_stage,
};
use crate::dsp::tuner::{GuitarTuner, TunerReading};
use crate::preset::{PRESET_FORMAT_VERSION, PedalPresetSlot, Preset};
use crate::state::{DspCommand, SharedState};

/// Initial configuration passed from CLI arguments and saved settings into the GUI application.
#[derive(Debug, Clone)]
pub struct GuiLaunchConfig {
    pub asio: AsioConfig,
    pub dsp: ProcessorConfig,
    pub initial_tone: Preset,
    pub initial_preset_name: Option<String>,
    pub ui: UiConfig,
    pub config_path: Option<PathBuf>,
    pub startup_warnings: Vec<String>,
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
    Pedal {
        slot: usize,
        path: PathBuf,
        outcome: anyhow::Result<(Box<PedalStage>, NamModelSummary)>,
    },
}

/// Entry discovered in the user's pedal/effector library folder.
#[derive(Debug, Clone)]
struct PedalLibraryEntry {
    display_name: String,
    path: PathBuf,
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

    // Phase 5 External Pedal / Effector state
    pedals: [PedalSlotParams; MAX_PEDAL_SLOTS],
    pedal_summaries: [Option<NamModelSummary>; MAX_PEDAL_SLOTS],
    loading_pedals: [bool; MAX_PEDAL_SLOTS],
    selected_pedal_slot: usize,
    pedal_folder: Option<PathBuf>,
    pedal_library: Vec<PedalLibraryEntry>,
    pedal_filter: String,
    show_pedal_library: bool,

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

    // Persistent config auto-save & startup fallback notices
    config_path: Option<PathBuf>,
    window_size: Option<[f32; 2]>,
    last_saved_config: AppConfig,
    pending_config_save_since: Option<Instant>,
    last_config_check: Instant,
    startup_warnings: Vec<String>,
}

impl AmpApp {
    pub fn new(cc: &eframe::CreationContext<'_>, launch: GuiLaunchConfig) -> Self {
        configure_visuals_and_fonts(&cc.egui_ctx);

        let state = Arc::new(SharedState::new());
        let mut startup_warnings = launch.startup_warnings;
        let tone = &launch.initial_tone;
        let mut dsp_config = launch.dsp;

        let mut pedals = [PedalSlotParams::default(); MAX_PEDAL_SLOTS];
        for (idx, slot) in tone.pedals.iter().take(MAX_PEDAL_SLOTS).enumerate() {
            pedals[idx] = PedalSlotParams {
                enabled: slot.enabled,
                level_db: slot.level_db,
                mix: slot.mix,
            };
        }

        let input_gain_db = tone.input_gain_db;
        let output_volume_db = tone.output_volume_db;
        let amp_bypass = tone.amp_bypass;
        let ir_bypass = tone.ir_bypass;
        let gate = NoiseGateParams {
            enabled: tone.gate_enabled,
            threshold_db: tone.gate_threshold_db,
        };
        let eq = EqParams {
            enabled: tone.eq_enabled,
            bass_db: tone.eq_bass_db,
            mid_db: tone.eq_mid_db,
            treble_db: tone.eq_treble_db,
        };
        let delay = DelayParams {
            enabled: tone.delay_enabled,
            time_ms: tone.delay_time_ms,
            feedback: tone.delay_feedback,
            mix: tone.delay_mix,
        };
        let reverb = ReverbParams {
            enabled: tone.reverb_enabled,
            room_size: tone.reverb_room_size,
            damping: tone.reverb_damping,
            mix: tone.reverb_mix,
        };

        // Ensure paths that no longer exist on disk don't prevent startup, and notify the user.
        for (idx, maybe_path) in dsp_config.pedal_paths.iter_mut().enumerate() {
            if let Some(p) = maybe_path.as_ref()
                && !p.exists()
            {
                warn!(slot = idx + 1, path = %p.display(), "Initial pedal path does not exist; skipping");
                startup_warnings.push(format!(
                    "Pedal {} file not found ('{}') — skipped.",
                    idx + 1,
                    p.display()
                ));
                *maybe_path = None;
            }
        }
        if let Some(ref p) = dsp_config.nam_path
            && !p.exists()
        {
            warn!(path = %p.display(), "Initial NAM path does not exist; skipping");
            startup_warnings.push(format!(
                "NAM amp file not found ('{}') — skipped.",
                p.display()
            ));
            dsp_config.nam_path = None;
        }
        if let Some(ref p) = dsp_config.ir_path
            && !p.exists()
        {
            warn!(path = %p.display(), "Initial IR path does not exist; skipping");
            startup_warnings.push(format!(
                "Cabinet IR file not found ('{}') — skipped.",
                p.display()
            ));
            dsp_config.ir_path = None;
        }

        let resolved_pedal_folder = match tone.pedal_folder.clone() {
            Some(p) if p.is_dir() => Some(p),
            Some(p) => {
                warn!(path = %p.display(), "Saved pedal folder does not exist; falling back to default");
                startup_warnings.push(format!(
                    "Saved pedal folder not found ('{}') — using default.",
                    p.display()
                ));
                Self::default_pedal_dir()
            }
            None => Self::default_pedal_dir(),
        };
        let pedal_library = resolved_pedal_folder
            .as_deref()
            .map(scan_pedal_folder)
            .unwrap_or_default();
        let show_pedal_library = launch
            .ui
            .show_pedal_library
            .unwrap_or(!pedal_library.is_empty());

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
            show_io_settings: launch.ui.show_io_settings,
            input_gain_db,
            output_volume_db,
            amp_bypass,
            ir_bypass,
            gate,
            eq,
            delay,
            reverb,
            show_tuner: launch.ui.show_tuner,
            tuner: GuitarTuner::new(),
            tuner_scratch: vec![0.0_f32; 2048],
            tuner_reading: None,
            last_tuner_detect: now,
            last_tuner_reading_time: None,
            active_preset_name: launch.initial_preset_name,
            preset_status: None,
            pedals,
            pedal_summaries: std::array::from_fn(|_| None),
            loading_pedals: [false; MAX_PEDAL_SLOTS],
            selected_pedal_slot: 0,
            pedal_folder: resolved_pedal_folder,
            pedal_library,
            pedal_filter: String::new(),
            show_pedal_library,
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
            config_path: launch.config_path,
            window_size: launch.ui.sanitized_window_size(),
            last_saved_config: AppConfig::default(),
            pending_config_save_since: None,
            last_config_check: now,
            startup_warnings,
        };

        app.sync_all_params_to_state();
        app.start_audio_engine();
        app.check_device_fallback_notices();
        app.last_saved_config = app.build_current_app_config();
        app
    }

    fn check_device_fallback_notices(&mut self) {
        if let Some(ref host) = self.host {
            if let Some(ref hint) = self.asio_config.device_hint
                && !host
                    .info
                    .input_device_name
                    .to_lowercase()
                    .contains(&hint.to_lowercase())
            {
                self.startup_warnings.push(format!(
                    "Saved ASIO device '{hint}' was not found; fell back to '{}'.",
                    host.info.input_device_name
                ));
                self.show_io_settings = true;
            }
            if self.asio_config.output_mode == OutputMode::Wasapi
                && let Some(ref hint) = self.asio_config.output_device_hint
                && !host
                    .info
                    .output_device_name
                    .to_lowercase()
                    .contains(&hint.to_lowercase())
            {
                self.startup_warnings.push(format!(
                    "Saved WASAPI output device '{hint}' was not found; fell back to '{}'.",
                    host.info.output_device_name
                ));
                self.show_io_settings = true;
            }
        }
    }

    fn build_current_app_config(&self) -> AppConfig {
        AppConfig {
            version: APP_CONFIG_VERSION,
            audio: AudioIoConfig::from(&self.asio_config),
            tone: self.build_current_preset(),
            active_preset_name: self.active_preset_name.clone(),
            ir_partition_size: self.dsp_config.ir_partition_size,
            ir_normalize: self.dsp_config.ir_normalize,
            ui: UiConfig {
                window_size: self.window_size,
                show_tuner: self.show_tuner,
                show_io_settings: self.show_io_settings,
                show_pedal_library: Some(self.show_pedal_library),
            },
        }
    }

    fn save_app_config_now(&mut self) {
        let Some(ref path) = self.config_path else {
            return;
        };
        let current = self.build_current_app_config();
        match current.save_to_file(path) {
            Ok(()) => {
                self.last_saved_config = current;
                self.pending_config_save_since = None;
                info!(path = %path.display(), "Saved app config");
            }
            Err(err) => {
                warn!(path = %path.display(), error = %err, "Failed to auto-save app config");
            }
        }
    }

    fn maybe_autosave_config(&mut self) {
        if self.config_path.is_none() {
            return;
        }
        let now = Instant::now();
        if now.duration_since(self.last_config_check) < Duration::from_millis(250) {
            return;
        }
        self.last_config_check = now;

        let current = self.build_current_app_config();
        if current != self.last_saved_config {
            match self.pending_config_save_since {
                None => {
                    self.pending_config_save_since = Some(now);
                }
                Some(since) if now.duration_since(since) >= Duration::from_secs(1) => {
                    self.save_app_config_now();
                }
                Some(_) => {}
            }
        } else {
            self.pending_config_save_since = None;
        }
    }

    fn reset_to_defaults(&mut self) {
        let defaults = AppConfig::default();
        self.asio_config = AsioConfig::from(&defaults.audio);
        self.dsp_config.ir_partition_size = defaults.ir_partition_size;
        self.dsp_config.ir_normalize = defaults.ir_normalize;
        self.apply_preset(defaults.tone, None);
        self.pedal_folder = Self::default_pedal_dir();
        self.rescan_pedal_folder();
        self.show_pedal_library = !self.pedal_library.is_empty();
        self.show_tuner = false;
        self.state.set_tuner_enabled(false);
        self.tuner.clear();
        self.tuner_reading = None;
        self.startup_warnings.clear();
        self.preset_status = Some("Settings reset to defaults".to_string());
        self.save_app_config_now();
        self.start_audio_engine();
    }

    fn sync_all_params_to_state(&self) {
        self.state.set_input_gain_db(self.input_gain_db);
        self.state.set_output_volume_db(self.output_volume_db);
        self.state.set_amp_bypass(self.amp_bypass);
        self.state.set_ir_bypass(self.ir_bypass);

        for (idx, p) in self.pedals.iter().enumerate() {
            self.state.set_pedal_enabled(idx, p.enabled);
            self.state.set_pedal_level_db(idx, p.level_db);
            self.state.set_pedal_mix(idx, p.mix);
        }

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
        let pedals = (0..MAX_PEDAL_SLOTS)
            .map(|i| PedalPresetSlot {
                path: self.dsp_config.pedal_paths[i].clone(),
                enabled: self.pedals[i].enabled,
                level_db: self.pedals[i].level_db,
                mix: self.pedals[i].mix,
            })
            .collect();

        Preset {
            version: PRESET_FORMAT_VERSION,
            nam_path: self.dsp_config.nam_path.clone(),
            ir_path: self.dsp_config.ir_path.clone(),
            input_gain_db: self.input_gain_db,
            output_volume_db: self.output_volume_db,
            amp_bypass: self.amp_bypass,
            ir_bypass: self.ir_bypass,
            pedals,
            pedal_folder: self.pedal_folder.clone(),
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

        // Restore pedal slot parameters
        for idx in 0..MAX_PEDAL_SLOTS {
            self.pedals[idx] = preset
                .pedals
                .get(idx)
                .map(|s| PedalSlotParams {
                    enabled: s.enabled,
                    level_db: s.level_db,
                    mix: s.mix,
                })
                .unwrap_or_default();
        }
        if let Some(folder) = preset.pedal_folder.filter(|p| p.is_dir()) {
            self.pedal_folder = Some(folder);
            self.rescan_pedal_folder();
        }

        self.sync_all_params_to_state();

        // Hot-swap pedal models if changed
        for idx in 0..MAX_PEDAL_SLOTS {
            let target_path = preset.pedals.get(idx).and_then(|s| s.path.clone());
            if target_path != self.dsp_config.pedal_paths[idx] {
                match target_path {
                    Some(path) => self.spawn_load_pedal(idx, path),
                    None => self.clear_pedal(idx),
                }
            }
        }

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
                self.pedal_summaries = host.info.dsp_summary.pedals.clone();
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

    fn default_pedal_dir() -> Option<PathBuf> {
        let candidate = PathBuf::from("assets").join("pedals");
        if candidate.is_dir() {
            std::fs::canonicalize(candidate).ok()
        } else {
            None
        }
    }

    fn pick_pedal_folder(&mut self) {
        let mut dialog = rfd::FileDialog::new()
            .set_title("Select Pedal / Effector Folder (.nam / .namb)");
        if let Some(dir) = self
            .pedal_folder
            .clone()
            .filter(|p| p.is_dir())
            .or_else(Self::default_pedal_dir)
            .or_else(Self::initial_asset_dir)
        {
            dialog = dialog.set_directory(dir);
        }
        let Some(folder) = dialog.pick_folder() else {
            return;
        };
        self.pedal_folder = Some(folder);
        self.rescan_pedal_folder();
        self.show_pedal_library = true;
    }

    fn rescan_pedal_folder(&mut self) {
        if let Some(ref dir) = self.pedal_folder {
            self.pedal_library = scan_pedal_folder(dir);
        } else {
            self.pedal_library.clear();
        }
    }

    fn pick_and_load_pedal(&mut self, slot: usize) {
        if slot >= MAX_PEDAL_SLOTS {
            return;
        }
        let mut dialog = rfd::FileDialog::new()
            .set_title(format!("Select Pedal / Effector (.nam / .namb) for Slot {}", slot + 1))
            .add_filter("NAM Pedal Model", &["nam", "namb"]);

        if let Some(dir) = self.dsp_config.pedal_paths[slot]
            .as_ref()
            .and_then(|p| p.parent())
            .filter(|p| p.is_dir())
            .map(|p| p.to_path_buf())
            .or_else(|| self.pedal_folder.clone().filter(|p| p.is_dir()))
            .or_else(Self::default_pedal_dir)
            .or_else(Self::initial_asset_dir)
        {
            dialog = dialog.set_directory(dir);
        }

        let Some(path) = dialog.pick_file() else {
            return;
        };

        self.spawn_load_pedal(slot, path);
    }

    fn spawn_load_pedal(&mut self, slot: usize, path: PathBuf) {
        if slot >= MAX_PEDAL_SLOTS {
            return;
        }
        self.loading_pedals[slot] = true;
        self.load_error = None;

        let host_sr = self.active_sample_rate();
        let tx = self.load_tx.clone();
        std::thread::spawn(move || {
            let outcome = build_pedal_stage(&path, host_sr);
            let _ = tx.send(LoadResult::Pedal {
                slot,
                path,
                outcome,
            });
        });
    }

    fn clear_pedal(&mut self, slot: usize) {
        if slot >= MAX_PEDAL_SLOTS {
            return;
        }
        self.dsp_config.pedal_paths[slot] = None;
        self.pedal_summaries[slot] = None;
        self.loading_pedals[slot] = false;
        self.load_error = None;

        if let Some(ref mut host) = self.host
            && host
                .send_dsp_command(DspCommand::SetPedal { slot, stage: None })
                .is_err()
        {
            warn!(slot = slot + 1, "DSP command queue full while clearing pedal");
            self.load_error = Some("DSP command queue is busy; try again.".to_string());
        }
    }

    fn swap_pedal_slots(&mut self, a: usize, b: usize) {
        if a >= MAX_PEDAL_SLOTS || b >= MAX_PEDAL_SLOTS || a == b {
            return;
        }
        self.dsp_config.pedal_paths.swap(a, b);
        self.pedals.swap(a, b);
        self.pedal_summaries.swap(a, b);
        self.loading_pedals.swap(a, b);

        for idx in [a, b] {
            self.state.set_pedal_enabled(idx, self.pedals[idx].enabled);
            self.state.set_pedal_level_db(idx, self.pedals[idx].level_db);
            self.state.set_pedal_mix(idx, self.pedals[idx].mix);
        }

        if self.selected_pedal_slot == a {
            self.selected_pedal_slot = b;
        } else if self.selected_pedal_slot == b {
            self.selected_pedal_slot = a;
        }

        if let Some(ref mut host) = self.host
            && host.send_dsp_command(DspCommand::SwapPedals(a, b)).is_err()
        {
            warn!("DSP command queue full while swapping pedal slots");
            self.load_error = Some("DSP command queue is busy; try again.".to_string());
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
                LoadResult::Pedal {
                    slot,
                    path,
                    outcome,
                } => {
                    if slot < MAX_PEDAL_SLOTS {
                        self.loading_pedals[slot] = false;
                        match outcome {
                            Ok((stage, summary)) => {
                                self.dsp_config.pedal_paths[slot] = Some(path);
                                self.pedal_summaries[slot] = Some(summary);
                                self.load_error = None;
                                if let Some(ref mut host) = self.host {
                                    if let Err(cmd) = host.send_dsp_command(DspCommand::SetPedal {
                                        slot,
                                        stage: Some(stage),
                                    }) {
                                        drop(cmd);
                                        self.load_error = Some(
                                            "Audio thread queue full; could not swap pedal model."
                                                .to_string(),
                                        );
                                    }
                                } else {
                                    drop(stage);
                                }
                            }
                            Err(err) => {
                                error!(slot = slot + 1, error = %err, "Failed to load pedal model");
                                self.load_error = Some(format!(
                                    "Pedal Slot {} load failed: {err:#}",
                                    slot + 1
                                ));
                            }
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
                "Pedals · NAM · Cab IR · FX · Tuner".to_string()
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

        if !self.startup_warnings.is_empty() {
            ui.add_space(4.0);
            let mut dismiss = false;
            egui::Frame::group(ui.style())
                .fill(Color32::from_rgb(56, 42, 22))
                .stroke(Stroke::new(1.0_f32, Color32::from_rgb(185, 130, 45)))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(egui::Margin::symmetric(10, 6))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            for warning in &self.startup_warnings {
                                ui.label(
                                    RichText::new(format!("⚠ {warning}"))
                                        .size(11.5)
                                        .color(Color32::from_rgb(245, 210, 120)),
                                );
                            }
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("Dismiss").clicked() {
                                dismiss = true;
                            }
                        });
                    });
                });
            if dismiss {
                self.startup_warnings.clear();
            }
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
                        if ui
                            .button("Reset Defaults")
                            .on_hover_text(
                                "Reset audio I/O, tone, and effect settings to factory defaults",
                            )
                            .clicked()
                        {
                            self.reset_to_defaults();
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

    fn render_pedalboard_card(&mut self, ui: &mut egui::Ui) {
        let active_count = (0..MAX_PEDAL_SLOTS)
            .filter(|&i| self.pedal_summaries[i].is_some() && self.pedals[i].enabled)
            .count();

        let mut action_load_dialog: Option<usize> = None;
        let mut action_clear: Option<usize> = None;
        let mut action_swap: Option<(usize, usize)> = None;
        let mut action_quick_load: Option<(usize, PathBuf)> = None;

        egui::Frame::group(ui.style())
            .fill(Color32::from_rgb(28, 31, 38))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(egui::Margin::same(12))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("PRE-AMP PEDALS / EFFECTORS (.nam / .namb)")
                            .strong()
                            .size(14.0),
                    );
                    if active_count > 0 {
                        status_pill(
                            ui,
                            &format!("{active_count} ACTIVE"),
                            Color32::from_rgb(38, 145, 80),
                        );
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let lib_label = if self.show_pedal_library {
                            "Library ▲"
                        } else {
                            "Library ▼"
                        };
                        if ui.button(lib_label).clicked() {
                            self.show_pedal_library = !self.show_pedal_library;
                        }
                        if self.pedal_folder.is_some() && ui.button("Rescan").clicked() {
                            self.rescan_pedal_folder();
                        }
                        if ui.button("Folder...").clicked() {
                            self.pick_pedal_folder();
                        }
                    });
                });

                ui.add_space(6.0);

                for slot in 0..MAX_PEDAL_SLOTS {
                    let is_selected = self.selected_pedal_slot == slot;
                    let is_loaded = self.pedal_summaries[slot].is_some();
                    let is_loading = self.loading_pedals[slot];
                    let enabled = self.pedals[slot].enabled;

                    let border_color = if is_selected {
                        Color32::from_rgb(90, 155, 230)
                    } else {
                        Color32::from_rgb(48, 52, 62)
                    };

                    egui::Frame::new()
                        .fill(Color32::from_rgb(22, 25, 31))
                        .stroke(Stroke::new(if is_selected { 1.5_f32 } else { 1.0_f32 }, border_color))
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(egui::Margin::symmetric(10, 8))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                let slot_label = format!("Slot {}", slot + 1);
                                if ui
                                    .selectable_label(
                                        is_selected,
                                        RichText::new(slot_label).strong().size(12.5),
                                    )
                                    .on_hover_text("Select target slot for quick-select library")
                                    .clicked()
                                {
                                    self.selected_pedal_slot = slot;
                                }

                                if is_loading {
                                    ui.spinner();
                                    ui.label(
                                        RichText::new("Loading pedal...")
                                            .size(12.0)
                                            .color(Color32::from_rgb(120, 190, 255)),
                                    );
                                } else if let Some(ref summary) = self.pedal_summaries[slot] {
                                    let name_color = if enabled {
                                        Color32::from_rgb(245, 195, 110)
                                    } else {
                                        Color32::from_gray(130)
                                    };
                                    ui.label(
                                        RichText::new(&summary.file_name)
                                            .strong()
                                            .size(13.0)
                                            .color(name_color),
                                    );
                                } else {
                                    ui.label(
                                        RichText::new("Empty")
                                            .italics()
                                            .size(12.0)
                                            .color(Color32::from_gray(120)),
                                    );
                                }

                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        let (toggle_text, toggle_bg, toggle_fg) =
                                            if enabled && is_loaded {
                                                (
                                                    "ON",
                                                    Color32::from_rgb(38, 145, 80),
                                                    Color32::WHITE,
                                                )
                                            } else if enabled {
                                                (
                                                    "ON",
                                                    Color32::from_rgb(55, 72, 62),
                                                    Color32::from_gray(190),
                                                )
                                            } else {
                                                (
                                                    "BYPASS",
                                                    Color32::from_rgb(52, 56, 66),
                                                    Color32::from_gray(160),
                                                )
                                            };
                                        let toggle_btn = egui::Button::new(
                                            RichText::new(toggle_text)
                                                .strong()
                                                .size(11.0)
                                                .color(toggle_fg),
                                        )
                                        .fill(toggle_bg)
                                        .min_size(Vec2::new(56.0, 20.0));
                                        if ui.add(toggle_btn).clicked() {
                                            self.pedals[slot].enabled = !self.pedals[slot].enabled;
                                            self.state
                                                .set_pedal_enabled(slot, self.pedals[slot].enabled);
                                        }

                                        if ui
                                            .add_enabled(
                                                is_loaded && !is_loading,
                                                egui::Button::new("Clear").small(),
                                            )
                                            .clicked()
                                        {
                                            action_clear = Some(slot);
                                        }

                                        if ui
                                            .add_enabled(
                                                !is_loading,
                                                egui::Button::new("Load...").small(),
                                            )
                                            .clicked()
                                        {
                                            action_load_dialog = Some(slot);
                                        }

                                        if slot + 1 < MAX_PEDAL_SLOTS
                                            && ui
                                                .add_enabled(
                                                    !is_loading && !self.loading_pedals[slot + 1],
                                                    egui::Button::new("↓").small(),
                                                )
                                                .on_hover_text("Move pedal down in chain")
                                                .clicked()
                                        {
                                            action_swap = Some((slot, slot + 1));
                                        }

                                        if slot > 0
                                            && ui
                                                .add_enabled(
                                                    !is_loading && !self.loading_pedals[slot - 1],
                                                    egui::Button::new("↑").small(),
                                                )
                                                .on_hover_text("Move pedal up in chain")
                                                .clicked()
                                        {
                                            action_swap = Some((slot - 1, slot));
                                        }
                                    },
                                );
                            });

                            if let Some(ref summary) = self.pedal_summaries[slot] {
                                ui.add_space(4.0);
                                let resample_text = if summary.resampled {
                                    format!(
                                        " · Resampled -> {} Hz (+{} smp)",
                                        self.active_sample_rate(),
                                        summary.resampler_latency_samples
                                    )
                                } else {
                                    String::new()
                                };
                                ui.label(
                                    RichText::new(format!(
                                        "{} ({}) · {} Hz{resample_text}",
                                        summary.architecture,
                                        summary.topology,
                                        summary.model_sample_rate
                                    ))
                                    .size(11.0)
                                    .color(Color32::from_gray(145)),
                                );

                                ui.add_space(4.0);
                                ui.add_enabled_ui(enabled, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.add_sized([46.0, 18.0], egui::Label::new("Level"));
                                        let lvl_slider = egui::Slider::new(
                                            &mut self.pedals[slot].level_db,
                                            -24.0..=24.0,
                                        )
                                        .suffix(" dB")
                                        .fixed_decimals(1);
                                        if ui.add_sized([155.0, 18.0], lvl_slider).changed() {
                                            self.state.set_pedal_level_db(
                                                slot,
                                                self.pedals[slot].level_db,
                                            );
                                        }
                                        if ui.small_button("0 dB").clicked() {
                                            self.pedals[slot].level_db = 0.0;
                                            self.state.set_pedal_level_db(slot, 0.0);
                                        }

                                        ui.add_space(10.0);
                                        ui.add_sized([34.0, 18.0], egui::Label::new("Mix"));
                                        let mut mix_pct = self.pedals[slot].mix * 100.0;
                                        let mix_slider =
                                            egui::Slider::new(&mut mix_pct, 0.0..=100.0)
                                                .suffix(" %")
                                                .fixed_decimals(0);
                                        if ui
                                            .add_sized(
                                                [(ui.available_width() - 8.0).max(90.0), 18.0],
                                                mix_slider,
                                            )
                                            .changed()
                                        {
                                            self.pedals[slot].mix = mix_pct / 100.0;
                                            self.state
                                                .set_pedal_mix(slot, self.pedals[slot].mix);
                                        }
                                    });
                                });
                            }
                        });

                    if slot + 1 < MAX_PEDAL_SLOTS {
                        ui.add_space(5.0);
                    }
                }

                // Quick-Select Pedal Folder Browser
                if self.show_pedal_library {
                    ui.add_space(8.0);
                    ui.separator();
                    ui.add_space(6.0);

                    if let Some(ref folder) = self.pedal_folder {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(format!(
                                    "Library -> Slot {} ({} files)",
                                    self.selected_pedal_slot + 1,
                                    self.pedal_library.len()
                                ))
                                .strong()
                                .size(12.0),
                            );
                            ui.label(
                                RichText::new(folder.display().to_string())
                                    .size(11.0)
                                    .color(Color32::from_gray(135)),
                            );
                        });

                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            ui.label("Filter:");
                            ui.add_sized(
                                [(ui.available_width() - 56.0).max(120.0), 20.0],
                                egui::TextEdit::singleline(&mut self.pedal_filter)
                                    .hint_text("Filter pedal models by filename..."),
                            );
                            if !self.pedal_filter.is_empty() && ui.small_button("×").clicked() {
                                self.pedal_filter.clear();
                            }
                        });

                        ui.add_space(4.0);

                        let filter_lower = self.pedal_filter.to_ascii_lowercase();
                        let active_slot_path =
                            self.dsp_config.pedal_paths[self.selected_pedal_slot].as_ref();

                        if self.pedal_library.is_empty() {
                            ui.label(
                                RichText::new(
                                    "No .nam / .namb files found in the selected folder.",
                                )
                                .italics()
                                .size(12.0)
                                .color(Color32::from_gray(140)),
                            );
                        } else {
                            egui::ScrollArea::vertical()
                                .id_salt("pedal_library_scroll")
                                .max_height(165.0)
                                .auto_shrink([false, true])
                                .show(ui, |ui| {
                                    let mut shown = 0usize;
                                    for entry in &self.pedal_library {
                                        if !filter_lower.is_empty()
                                            && !entry
                                                .display_name
                                                .to_ascii_lowercase()
                                                .contains(&filter_lower)
                                        {
                                            continue;
                                        }
                                        shown += 1;
                                        let is_current = active_slot_path
                                            .is_some_and(|p| p == &entry.path);
                                        if ui
                                            .selectable_label(is_current, &entry.display_name)
                                            .clicked()
                                        {
                                            action_quick_load =
                                                Some((self.selected_pedal_slot, entry.path.clone()));
                                        }
                                    }
                                    if shown == 0 {
                                        ui.label(
                                            RichText::new("No matching pedal files.")
                                                .italics()
                                                .size(12.0)
                                                .color(Color32::from_gray(140)),
                                        );
                                    }
                                });
                        }
                    } else {
                        ui.label(
                            RichText::new(
                                "Select a folder containing your .nam / .namb pedal files for 1-click loading, or use Load... on any slot.",
                            )
                            .italics()
                            .size(12.0)
                            .color(Color32::from_gray(145)),
                        );
                    }
                }
            });

        if let Some(slot) = action_load_dialog {
            self.selected_pedal_slot = slot;
            self.pick_and_load_pedal(slot);
        }
        if let Some(slot) = action_clear {
            self.clear_pedal(slot);
        }
        if let Some((a, b)) = action_swap {
            self.swap_pedal_slots(a, b);
        }
        if let Some((slot, path)) = action_quick_load {
            if !self.pedals[slot].enabled {
                self.pedals[slot].enabled = true;
                self.state.set_pedal_enabled(slot, true);
            }
            self.spawn_load_pedal(slot, path);
        }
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

        // 3b. Track window size and perform debounced auto-save when settings change.
        if let Some(rect) = ctx.input(|i| i.viewport().inner_rect) {
            let size = [rect.width().round(), rect.height().round()];
            if size[0] >= 100.0 && size[1] >= 100.0 {
                self.window_size = Some(size);
            }
        }
        self.maybe_autosave_config();

        // 4. Request smooth 60 FPS repaints while audio or loading is active.
        if self.host.is_some()
            || self.loading_nam
            || self.loading_cab
            || self.loading_pedals.iter().any(|&l| l)
        {
            ctx.request_repaint_after(Duration::from_millis(16));
        } else if self.pending_config_save_since.is_some() {
            ctx.request_repaint_after(Duration::from_millis(250));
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
                        self.render_pedalboard_card(ui);
                        ui.add_space(8.0);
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
        self.save_app_config_now();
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

/// Scans `root` (and subdirectories up to depth 2) for `.nam` / `.namb` pedal files.
fn scan_pedal_folder(root: &Path) -> Vec<PedalLibraryEntry> {
    let mut entries = Vec::new();
    collect_pedal_files(root, root, 0, 2, &mut entries);
    entries.sort_by(|a, b| {
        a.display_name
            .to_ascii_lowercase()
            .cmp(&b.display_name.to_ascii_lowercase())
    });
    entries
}

fn collect_pedal_files(
    root: &Path,
    dir: &Path,
    depth: usize,
    max_depth: usize,
    out: &mut Vec<PedalLibraryEntry>,
) {
    let Ok(read_dir) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in read_dir.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if depth < max_depth {
                collect_pedal_files(root, &path, depth + 1, max_depth, out);
            }
        } else if path.is_file() {
            let is_nam = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("nam") || ext.eq_ignore_ascii_case("namb"));
            if is_nam {
                let display_name = path
                    .strip_prefix(root)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .replace('\\', "/");
                out.push(PedalLibraryEntry { display_name, path });
            }
        }
    }
}
