use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use eframe::egui;
use tracing::{error, info, warn};

use crate::audio::asio_host::{
    AsioConfig, AsioHost, OutputMode, list_asio_devices, list_wasapi_output_devices,
};
use crate::config::{
    APP_CONFIG_VERSION, AppConfig, AudioIoConfig, RecorderConfig, TunerView, UiConfig,
    YoutubeConfig,
};
use crate::dsp::effects::{DelayParams, EqParams, NoiseGateParams, ReverbParams};
use crate::dsp::note_detector::{MAX_CAPO, NoteDetector, TuningPreset};
use crate::dsp::processor::{
    CabIrSummary, CabStage, MAX_PEDAL_SLOTS, NamModelSummary, NamStage, PedalSlotParams,
    PedalStage, ProcessorConfig, build_cab_stage, build_nam_stage, build_pedal_stage,
};
use crate::dsp::tuner::{GuitarTuner, TunerReading};
use crate::preset::{PRESET_FORMAT_VERSION, PedalPresetSlot, Preset};
use crate::recorder::engine::{RecorderCommand, RecordingWorkerEvent};
use crate::recorder::metronome::sanitize_bpm;
use crate::recorder::wav::{load_playback_track, save_wav_with_metadata};
use crate::recorder::{
    PlaybackTrack, RecordingMetadata, RecordingState, TimeSignature, default_recordings_dir,
    generate_recording_path,
};
use crate::state::{DspCommand, SharedState};
use crate::ui::tab_panel::TabPanel;
use crate::ui::theme::configure_visuals_and_fonts;
use crate::youtube::session::{
    MAX_HISTORY_ENTRIES, PlayerLifecycleState, PracticePlaybackSnapshot, PracticeSessionBus,
    PracticeSessionHandle, PracticeTransportCommand, YoutubeEntry, describe_youtube_error,
    record_history_entry, toggle_bookmark, update_entry_title,
};
use crate::youtube::url::{canonical_watch_url, extract_video_id};
use crate::youtube::webview::{WebViewCommand, WebViewEvent, YoutubeWebViewHost};

/// Active tab inside the collapsible Optional FX & Tools rack.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum OptionalTab {
    Pedals,
    GateEq,
    Spatial,
    Tuner,
    TabPlayer,
    All,
}

/// Initial configuration passed from CLI arguments and saved settings into the GUI application.
#[derive(Debug, Clone)]
pub struct GuiLaunchConfig {
    pub asio: AsioConfig,
    pub dsp: ProcessorConfig,
    pub initial_tone: Preset,
    pub initial_preset_name: Option<String>,
    pub ui: UiConfig,
    pub youtube: YoutubeConfig,
    pub recorder: RecorderConfig,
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
    PlaybackTrack {
        path: PathBuf,
        outcome: anyhow::Result<PlaybackTrack>,
    },
}

/// Entry discovered in the user's pedal/effector library folder.
#[derive(Debug, Clone)]
pub(super) struct PedalLibraryEntry {
    pub(super) display_name: String,
    pub(super) path: PathBuf,
}

/// Smoothed peak meter with peak-hold and latched clip indicator.
#[derive(Debug, Clone)]
pub(super) struct MeterState {
    pub(super) display_linear: f32,
    pub(super) peak_hold_linear: f32,
    peak_hold_time: Instant,
    pub(super) clipped: bool,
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

    pub(super) fn clear_clip(&mut self) {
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
pub(super) struct TelemetryDisplay {
    pub(super) dsp_avg_us: f64,
    pub(super) dsp_max_us: u64,
    pub(super) cpu_pct: f64,
    pub(super) block_frames: u32,
    pub(super) overruns: u64,
    pub(super) underruns: u64,
    stream_errors: u64,
    // Accumulators for the current ~250 ms display window
    acc_avg_sum: f64,
    acc_samples: u32,
    acc_max_us: u64,
}

pub struct AmpApp {
    pub(super) state: Arc<SharedState>,
    pub(super) host: Option<AsioHost>,

    // Audio I/O configuration & device lists
    pub(super) asio_config: AsioConfig,
    pub(super) dsp_config: ProcessorConfig,
    pub(super) asio_devices: Vec<String>,
    pub(super) wasapi_devices: Vec<String>,
    pub(super) audio_error: Option<String>,
    pub(super) show_io_settings: bool,

    // Cached DSP parameter values synced to SharedState atomics
    pub(super) input_gain_db: f32,
    pub(super) output_volume_db: f32,
    pub(super) amp_bypass: bool,
    pub(super) ir_bypass: bool,

    // Phase 4 Effects state
    pub(super) gate: NoiseGateParams,
    pub(super) eq: EqParams,
    pub(super) delay: DelayParams,
    pub(super) reverb: ReverbParams,

    // Phase 4 Tuner state
    pub(super) show_tuner: bool,
    pub(super) tuner: GuitarTuner,
    tuner_scratch: Vec<f32>,
    pub(super) tuner_reading: Option<TunerReading>,
    last_tuner_detect: Instant,
    last_tuner_reading_time: Option<Instant>,
    /// Needle or fretboard; only the analyzer of the active view runs.
    pub(super) tuner_view: TunerView,
    pub(super) tuner_tuning: TuningPreset,
    pub(super) tuner_capo: u8,
    pub(super) note_detector: NoteDetector,

    // Tab Player (separate WebView2 window)
    pub(super) tab: TabPanel,

    // Phase 4 Preset state
    pub(super) active_preset_name: Option<String>,
    pub(super) preset_status: Option<String>,

    // Phase 5 External Pedal / Effector state
    pub(super) pedals: [PedalSlotParams; MAX_PEDAL_SLOTS],
    pub(super) pedal_summaries: [Option<NamModelSummary>; MAX_PEDAL_SLOTS],
    pub(super) loading_pedals: [bool; MAX_PEDAL_SLOTS],
    pub(super) selected_pedal_slot: usize,
    pub(super) pedal_folder: Option<PathBuf>,
    pub(super) pedal_library: Vec<PedalLibraryEntry>,
    pub(super) pedal_filter: String,
    pub(super) show_pedal_library: bool,

    // Active model / IR metadata & async loading state
    pub(super) nam_summary: Option<NamModelSummary>,
    pub(super) cab_summary: Option<CabIrSummary>,
    pub(super) loading_nam: bool,
    pub(super) loading_cab: bool,
    pub(super) load_error: Option<String>,
    load_tx: Sender<LoadResult>,
    load_rx: Receiver<LoadResult>,

    // Real-time meters & telemetry
    pub(super) input_meter: MeterState,
    pub(super) output_meter: MeterState,
    pub(super) telemetry: TelemetryDisplay,
    last_frame: Instant,
    last_telemetry_flush: Instant,

    // Optional FX & Tools collapsible drawer state
    pub(super) show_optional_fx: bool,
    pub(super) optional_tab: OptionalTab,

    // About / License modal dialog state
    pub(super) show_about: bool,
    pub(super) about_show_full_license: bool,

    // YouTube Practice Session state (official IFrame Player via WebView2)
    pub(super) show_youtube_panel: bool,
    pub(super) youtube_url_input: String,
    pub(super) youtube_state: PracticePlaybackSnapshot,
    pub(super) youtube_history: Vec<YoutubeEntry>,
    pub(super) youtube_bookmarks: Vec<YoutubeEntry>,
    pub(super) youtube_show_bookmarks: bool,
    pub(super) youtube_seek_dragging: bool,
    pub(super) youtube_seek_preview: f64,
    youtube_host: Option<YoutubeWebViewHost>,
    youtube_bus: PracticeSessionBus,
    last_ab_loop_seek: Option<Instant>,
    prev_youtube_lifecycle: PlayerLifecycleState,

    // Guitar Recording, Playback & Metronome state
    pub(super) show_recorder_panel: bool,
    pub(super) metronome_enabled: bool,
    pub(super) metronome_bpm: f32,
    pub(super) metronome_time_sig: TimeSignature,
    pub(super) metronome_volume: f32,
    pub(super) metronome_count_in_bars: u8,
    pub(super) metronome_sync_to_track: bool,
    pub(super) metronome_current_beat: u32,
    metronome_last_beat_counter: u64,
    pub(super) metronome_beat_flash_at: Option<Instant>,
    tap_tempo_times: Vec<Instant>,
    pub(super) playback_track: Option<Arc<PlaybackTrack>>,
    pub(super) playback_volume: f32,
    pub(super) playback_muted: bool,
    pub(super) playback_loop: bool,
    pub(super) playback_seek_dragging: bool,
    pub(super) playback_seek_preview: f64,
    pub(super) recording_meter: MeterState,
    pub(super) playback_meter: MeterState,
    pub(super) recordings_dir: Option<PathBuf>,
    pub(super) recorder_status: Option<String>,
    pub(super) recorder_error: Option<String>,
    pub(super) loading_track: bool,
    pub(super) youtube_sync_enabled: bool,
    pub(super) youtube_sync_offset_ms: i32,

    // Persistent config auto-save & startup fallback notices
    config_path: Option<PathBuf>,
    window_size: Option<[f32; 2]>,
    last_saved_config: AppConfig,
    pending_config_save_since: Option<Instant>,
    last_config_check: Instant,
    pub(super) startup_warnings: Vec<String>,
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
                    "Pedal {} file not found ('{}') 窶・skipped.",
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
                "NAM amp file not found ('{}') 窶・skipped.",
                p.display()
            ));
            dsp_config.nam_path = None;
        }
        if let Some(ref p) = dsp_config.ir_path
            && !p.exists()
        {
            warn!(path = %p.display(), "Initial IR path does not exist; skipping");
            startup_warnings.push(format!(
                "Cabinet IR file not found ('{}') 窶・skipped.",
                p.display()
            ));
            dsp_config.ir_path = None;
        }

        let resolved_pedal_folder = match tone.pedal_folder.clone() {
            Some(p) if p.is_dir() => Some(p),
            Some(p) => {
                warn!(path = %p.display(), "Saved pedal folder does not exist; falling back to default");
                startup_warnings.push(format!(
                    "Saved pedal folder not found ('{}') 窶・using default.",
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

        let youtube_state = PracticePlaybackSnapshot {
            playback_rate: if launch.youtube.playback_rate.is_finite() {
                launch.youtube.playback_rate.clamp(0.25, 2.0)
            } else {
                1.0
            },
            volume: launch.youtube.volume.min(100),
            ..Default::default()
        };
        let youtube_bus = PracticeSessionBus::new(youtube_state.clone());
        let youtube_url_input = launch.youtube.last_url.unwrap_or_default();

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
            tuner_view: launch.ui.tuner_view,
            tuner_tuning: launch.ui.tuner_tuning,
            tuner_capo: launch.ui.tuner_capo.min(MAX_CAPO),
            note_detector: NoteDetector::new(),
            tab: TabPanel::new(launch.ui.last_tab_path.clone()),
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
            show_optional_fx: launch.ui.show_optional_fx,
            optional_tab: OptionalTab::GateEq,
            show_about: false,
            about_show_full_license: false,
            show_youtube_panel: launch.ui.show_youtube_panel,
            youtube_url_input,
            youtube_state,
            youtube_history: launch.youtube.history,
            youtube_bookmarks: launch.youtube.bookmarks,
            youtube_show_bookmarks: false,
            youtube_seek_dragging: false,
            youtube_seek_preview: 0.0,
            youtube_host: None,
            youtube_bus,
            last_ab_loop_seek: None,
            prev_youtube_lifecycle: PlayerLifecycleState::Closed,
            show_recorder_panel: launch.ui.show_recorder_panel,
            metronome_enabled: false,
            metronome_bpm: sanitize_bpm(launch.recorder.bpm),
            metronome_time_sig: launch.recorder.time_signature.sanitized(),
            metronome_volume: launch.recorder.metronome_volume.clamp(0.0, 1.5),
            metronome_count_in_bars: launch.recorder.count_in_bars.min(2),
            metronome_sync_to_track: launch.recorder.metronome_sync_to_track,
            metronome_current_beat: 1,
            metronome_last_beat_counter: 0,
            metronome_beat_flash_at: None,
            tap_tempo_times: Vec::new(),
            playback_track: None,
            playback_volume: launch.recorder.playback_volume.clamp(0.0, 1.5),
            playback_muted: false,
            playback_loop: launch.recorder.playback_loop,
            playback_seek_dragging: false,
            playback_seek_preview: 0.0,
            recording_meter: MeterState::new(0.95),
            playback_meter: MeterState::new(0.95),
            recordings_dir: launch
                .recorder
                .recordings_dir
                .or_else(default_recordings_dir),
            recorder_status: None,
            recorder_error: None,
            loading_track: false,
            youtube_sync_enabled: launch.recorder.youtube_sync_enabled,
            youtube_sync_offset_ms: launch.recorder.youtube_sync_offset_ms.clamp(-500, 500),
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
                tuner_view: self.tuner_view,
                tuner_tuning: self.tuner_tuning,
                tuner_capo: self.tuner_capo,
                show_io_settings: self.show_io_settings,
                show_pedal_library: Some(self.show_pedal_library),
                show_optional_fx: self.show_optional_fx,
                show_youtube_panel: self.show_youtube_panel,
                show_recorder_panel: self.show_recorder_panel,
                last_tab_path: self.tab.path.clone(),
            },
            youtube: YoutubeConfig {
                last_url: if self.youtube_url_input.trim().is_empty() {
                    None
                } else {
                    Some(self.youtube_url_input.trim().to_string())
                },
                history: self.youtube_history.clone(),
                bookmarks: self.youtube_bookmarks.clone(),
                playback_rate: self.youtube_state.playback_rate,
                volume: self.youtube_state.volume,
            },
            recorder: RecorderConfig {
                bpm: self.metronome_bpm,
                time_signature: self.metronome_time_sig,
                metronome_volume: self.metronome_volume,
                count_in_bars: self.metronome_count_in_bars,
                metronome_sync_to_track: self.metronome_sync_to_track,
                playback_volume: self.playback_volume,
                playback_loop: self.playback_loop,
                youtube_sync_enabled: self.youtube_sync_enabled,
                youtube_sync_offset_ms: self.youtube_sync_offset_ms,
                recordings_dir: self.recordings_dir.clone(),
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

    pub(super) fn reset_to_defaults(&mut self) {
        let defaults = AppConfig::default();
        self.asio_config = AsioConfig::from(&defaults.audio);
        self.dsp_config.ir_partition_size = defaults.ir_partition_size;
        self.dsp_config.ir_normalize = defaults.ir_normalize;
        self.apply_preset(defaults.tone, None);
        self.pedal_folder = Self::default_pedal_dir();
        self.rescan_pedal_folder();
        self.show_pedal_library = !self.pedal_library.is_empty();
        self.show_tuner = false;
        self.tuner_view = TunerView::default();
        self.tuner_tuning = TuningPreset::default();
        self.tuner_capo = 0;
        self.show_optional_fx = false;
        self.state.set_tuner_enabled(false);
        self.clear_tuner();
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

        self.state.set_metronome_enabled(self.metronome_enabled);
        self.state.set_metronome_bpm(self.metronome_bpm);
        self.state
            .set_metronome_time_signature(self.metronome_time_sig);
        self.state.set_metronome_volume(self.metronome_volume);
        self.state
            .set_metronome_sync_to_track(self.metronome_sync_to_track);
        self.state.set_playback_volume(self.playback_volume);
        self.state.set_playback_muted(self.playback_muted);
        self.state.set_playback_loop(self.playback_loop);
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

    pub(super) fn save_preset_dialog(&mut self) {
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

    pub(super) fn load_preset_dialog(&mut self) {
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
        for (idx, slot) in self.pedals.iter_mut().enumerate().take(MAX_PEDAL_SLOTS) {
            *slot = preset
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

    pub(super) fn refresh_device_lists(&mut self) {
        self.asio_devices = list_asio_devices().unwrap_or_default();
        self.wasapi_devices = list_wasapi_output_devices().unwrap_or_default();
    }

    pub(super) fn stop_audio_engine(&mut self) {
        if self.state.recording_state() != RecordingState::Idle {
            self.recorder_stop_recording();
        }
        if let Some(mut host) = self.host.take() {
            host.drain_dsp_trash();
            drop(host);
            info!("Audio engine stopped from GUI");
        }
        self.state.set_recording_state(RecordingState::Idle);
        self.state.set_playback_playing(false);
        self.input_meter.reset();
        self.output_meter.reset();
        self.recording_meter.reset();
        self.playback_meter.reset();
        self.clear_tuner();
    }

    pub(super) fn start_audio_engine(&mut self) {
        self.stop_audio_engine();
        self.state.reset_counters();
        self.audio_error = None;

        match AsioHost::start(&self.asio_config, &self.dsp_config, Arc::clone(&self.state)) {
            Ok(mut host) => {
                self.pedal_summaries = host.info.dsp_summary.pedals.clone();
                self.nam_summary = host.info.dsp_summary.nam_model.clone();
                self.cab_summary = host.info.dsp_summary.cab_ir.clone();
                if let Some(ref track) = self.playback_track {
                    let _ = host
                        .send_recorder_command(RecorderCommand::LoadTrack(Some(Arc::clone(track))));
                }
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

    pub(super) fn active_sample_rate(&self) -> u32 {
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

    pub(super) fn pick_pedal_folder(&mut self) {
        let mut dialog =
            rfd::FileDialog::new().set_title("Select Pedal / Effector Folder (.nam / .namb)");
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

    pub(super) fn rescan_pedal_folder(&mut self) {
        if let Some(ref dir) = self.pedal_folder {
            self.pedal_library = scan_pedal_folder(dir);
        } else {
            self.pedal_library.clear();
        }
    }

    pub(super) fn pick_and_load_pedal(&mut self, slot: usize) {
        if slot >= MAX_PEDAL_SLOTS {
            return;
        }
        let mut dialog = rfd::FileDialog::new()
            .set_title(format!(
                "Select Pedal / Effector (.nam / .namb) for Slot {}",
                slot + 1
            ))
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

    pub(super) fn spawn_load_pedal(&mut self, slot: usize, path: PathBuf) {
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

    pub(super) fn clear_pedal(&mut self, slot: usize) {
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
            warn!(
                slot = slot + 1,
                "DSP command queue full while clearing pedal"
            );
            self.load_error = Some("DSP command queue is busy; try again.".to_string());
        }
    }

    pub(super) fn swap_pedal_slots(&mut self, a: usize, b: usize) {
        if a >= MAX_PEDAL_SLOTS || b >= MAX_PEDAL_SLOTS || a == b {
            return;
        }
        self.dsp_config.pedal_paths.swap(a, b);
        self.pedals.swap(a, b);
        self.pedal_summaries.swap(a, b);
        self.loading_pedals.swap(a, b);

        for idx in [a, b] {
            self.state.set_pedal_enabled(idx, self.pedals[idx].enabled);
            self.state
                .set_pedal_level_db(idx, self.pedals[idx].level_db);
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

    pub(super) fn pick_and_load_nam(&mut self) {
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

    pub(super) fn clear_nam(&mut self) {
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

    pub(super) fn pick_and_load_cab(&mut self) {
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

    pub(super) fn clear_cab(&mut self) {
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
                                if let Err(cmd) =
                                    host.send_dsp_command(DspCommand::SetNam(Some(stage)))
                                {
                                    drop(cmd);
                                    self.load_error = Some(
                                        "Audio thread queue full; could not swap NAM model."
                                            .to_string(),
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
                                if let Err(cmd) =
                                    host.send_dsp_command(DspCommand::SetCab(Some(stage)))
                                {
                                    drop(cmd);
                                    self.load_error = Some(
                                        "Audio thread queue full; could not swap Cabinet IR."
                                            .to_string(),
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
                                self.load_error =
                                    Some(format!("Pedal Slot {} load failed: {err:#}", slot + 1));
                            }
                        }
                    }
                }
                LoadResult::PlaybackTrack { path, outcome } => {
                    self.loading_track = false;
                    match outcome {
                        Ok(track) => {
                            let arc_track = Arc::new(track);
                            self.set_loaded_playback_track(arc_track);
                            self.recorder_status = Some(format!(
                                "Loaded '{}'",
                                path.file_name()
                                    .map(|s| s.to_string_lossy().into_owned())
                                    .unwrap_or_else(|| path.display().to_string())
                            ));
                            self.recorder_error = None;
                        }
                        Err(err) => {
                            error!(error = %err, "Failed to load WAV playback track");
                            self.recorder_error = Some(format!("WAV load failed: {err:#}"));
                        }
                    }
                }
            }
        }
    }

    fn update_meters_and_telemetry(&mut self) {
        let now = Instant::now();
        let dt = now
            .duration_since(self.last_frame)
            .as_secs_f32()
            .clamp(0.001, 0.1);
        self.last_frame = now;

        let snap = self.state.take_meter_snapshot();

        self.input_meter.update(snap.selected_in_peak, dt, now);
        self.output_meter.update(snap.output_peak, dt, now);
        self.recording_meter
            .update(self.state.take_recording_peak(), dt, now);
        self.playback_meter
            .update(self.state.take_playback_peak(), dt, now);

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

    /// Forgets buffered input and the shown reading of both tuner views.
    pub(super) fn clear_tuner(&mut self) {
        self.tuner.clear();
        self.tuner_reading = None;
        self.note_detector.clear();
    }

    pub(super) fn set_tuner_view(&mut self, view: TunerView) {
        if view != self.tuner_view {
            self.tuner_view = view;
            self.clear_tuner();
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
                let samples = &self.tuner_scratch[..n];
                match self.tuner_view {
                    TunerView::Needle => self.tuner.push_samples(samples),
                    TunerView::Fretboard => self.note_detector.push_samples(samples),
                }
            }
        }

        if now.duration_since(self.last_tuner_detect) >= Duration::from_millis(45) {
            self.last_tuner_detect = now;
            if self.tuner_view == TunerView::Fretboard {
                self.note_detector.analyze(sr);
                return;
            }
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

    // -------------------------------------------------------------------------
    // YouTube Practice Session Controller (Official IFrame Player API / WebView2)
    // -------------------------------------------------------------------------

    /// Returns a cloneable synchronization handle for future Recording/Playback integration.
    #[allow(dead_code)]
    pub fn practice_session_handle(&self) -> PracticeSessionHandle {
        self.youtube_bus.handle()
    }

    fn ensure_youtube_window(&mut self) -> bool {
        if let Some(ref host) = self.youtube_host {
            if host.send(WebViewCommand::Show) {
                self.youtube_state.window_open = true;
                return true;
            }
            // Worker thread died; respawn cleanly.
            self.youtube_host = None;
        }

        match YoutubeWebViewHost::spawn() {
            Ok(host) => {
                self.youtube_host = Some(host);
                self.youtube_state.window_open = true;
                self.youtube_state.last_error = None;
                if self.youtube_state.lifecycle == PlayerLifecycleState::Closed {
                    self.youtube_state.lifecycle = PlayerLifecycleState::Unstarted;
                }
                true
            }
            Err(err) => {
                error!(error = %err, "Failed to open YouTube WebView2 player window");
                self.youtube_state.window_open = false;
                self.youtube_state.lifecycle = PlayerLifecycleState::Error;
                self.youtube_state.last_error = Some(format!("{err:#}"));
                false
            }
        }
    }

    pub(super) fn youtube_open_or_focus_window(&mut self) {
        if self.ensure_youtube_window()
            && let Some(video_id) = self.youtube_state.video_id.clone()
            && self.youtube_state.lifecycle == PlayerLifecycleState::Closed
        {
            self.youtube_load_video_id(video_id, self.youtube_state.video_title.clone(), false);
        }
    }

    pub(super) fn youtube_close_window(&mut self) {
        if let Some(ref host) = self.youtube_host {
            let _ = host.send(WebViewCommand::HideAndPause);
        }
        self.youtube_state.window_open = false;
        self.youtube_state.lifecycle = PlayerLifecycleState::Closed;
    }

    pub(super) fn youtube_load_from_input(&mut self) {
        let raw = self.youtube_url_input.trim().to_string();
        if raw.is_empty() {
            self.youtube_state.last_error =
                Some("Enter a YouTube URL or 11-character Video ID.".to_string());
            return;
        }
        let Some(video_id) = extract_video_id(&raw) else {
            self.youtube_state.last_error = Some(
                "Could not parse a YouTube Video ID. Paste a youtube.com/watch?v=..., youtu.be/..., or 11-char ID."
                    .to_string(),
            );
            return;
        };
        self.youtube_load_video_id(video_id, None, true);
    }

    pub(super) fn youtube_load_video_id(
        &mut self,
        video_id: String,
        title: Option<String>,
        autoplay: bool,
    ) {
        if !self.ensure_youtube_window() {
            return;
        }

        let switched_video = self.youtube_state.video_id.as_deref() != Some(video_id.as_str());
        if switched_video {
            self.youtube_state.ab_loop.clear();
            self.youtube_state.current_time_secs = 0.0;
            self.youtube_state.duration_secs = 0.0;
            self.youtube_state.video_title = title.clone();
        }

        let canonical = canonical_watch_url(&video_id);
        self.youtube_url_input = canonical;
        self.youtube_state.video_id = Some(video_id.clone());
        self.youtube_state.last_error = None;

        record_history_entry(
            &mut self.youtube_history,
            YoutubeEntry::new(video_id.clone(), title),
            MAX_HISTORY_ENTRIES,
        );

        if let Some(ref host) = self.youtube_host {
            let _ = host.send(WebViewCommand::SetVolume(self.youtube_state.volume));
            let _ = host.send(WebViewCommand::SetMuted(self.youtube_state.muted));
            let _ = host.send(WebViewCommand::SetPlaybackRate(
                self.youtube_state.playback_rate,
            ));
            let _ = host.send(WebViewCommand::LoadVideo { video_id, autoplay });
        }
    }

    pub(super) fn youtube_dispatch(&mut self, cmd: PracticeTransportCommand) {
        match cmd {
            PracticeTransportCommand::LoadVideo { video_id, autoplay } => {
                self.youtube_load_video_id(video_id, None, autoplay);
            }
            PracticeTransportCommand::Play => {
                if self.ensure_youtube_window()
                    && let Some(ref host) = self.youtube_host
                {
                    let _ = host.send(WebViewCommand::Play);
                }
            }
            PracticeTransportCommand::Pause => {
                if let Some(ref host) = self.youtube_host {
                    let _ = host.send(WebViewCommand::Pause);
                }
            }
            PracticeTransportCommand::TogglePlayPause => {
                if self.youtube_state.lifecycle.is_playing() {
                    self.youtube_dispatch(PracticeTransportCommand::Pause);
                } else {
                    self.youtube_dispatch(PracticeTransportCommand::Play);
                }
            }
            PracticeTransportCommand::SeekTo(secs) => {
                let target = if secs.is_finite() && secs >= 0.0 {
                    secs
                } else {
                    0.0
                };
                self.youtube_state.current_time_secs = target;
                if let Some(ref host) = self.youtube_host {
                    let _ = host.send(WebViewCommand::SeekTo(target));
                }
            }
            PracticeTransportCommand::Restart => {
                let target = self.youtube_state.ab_loop.restart_position();
                if self.ensure_youtube_window()
                    && let Some(ref host) = self.youtube_host
                {
                    self.youtube_state.current_time_secs = target;
                    let _ = host.send(WebViewCommand::SeekTo(target));
                    let _ = host.send(WebViewCommand::Play);
                }
            }
            PracticeTransportCommand::SetPlaybackRate(rate) => {
                let clamped = if rate.is_finite() {
                    rate.clamp(0.25, 2.0)
                } else {
                    1.0
                };
                self.youtube_state.playback_rate = clamped;
                if let Some(ref host) = self.youtube_host {
                    let _ = host.send(WebViewCommand::SetPlaybackRate(clamped));
                }
            }
            PracticeTransportCommand::SetVolume(vol) => {
                let clamped = vol.min(100);
                self.youtube_state.volume = clamped;
                if let Some(ref host) = self.youtube_host {
                    let _ = host.send(WebViewCommand::SetVolume(clamped));
                }
            }
            PracticeTransportCommand::SetMuted(muted) => {
                self.youtube_state.muted = muted;
                if let Some(ref host) = self.youtube_host {
                    let _ = host.send(WebViewCommand::SetMuted(muted));
                }
            }
            PracticeTransportCommand::OpenWindow => {
                self.youtube_open_or_focus_window();
            }
            PracticeTransportCommand::CloseWindow => {
                self.youtube_close_window();
            }
        }
    }

    pub(super) fn youtube_is_current_bookmarked(&self) -> bool {
        let Some(ref vid) = self.youtube_state.video_id else {
            return false;
        };
        self.youtube_bookmarks.iter().any(|e| e.video_id == *vid)
    }

    pub(super) fn youtube_toggle_current_bookmark(&mut self) {
        let Some(vid) = self.youtube_state.video_id.clone() else {
            return;
        };
        let entry = YoutubeEntry::new(vid, self.youtube_state.video_title.clone());
        toggle_bookmark(&mut self.youtube_bookmarks, entry);
    }

    fn poll_youtube_events(&mut self) {
        // 1. Drain any transport commands queued by external subsystems (e.g. future recorder).
        for cmd in self.youtube_bus.drain_commands() {
            self.youtube_dispatch(cmd);
        }

        // 2. Drain events emitted by the WebView2 YouTube player window.
        let events = self
            .youtube_host
            .as_ref()
            .map(YoutubeWebViewHost::drain_events)
            .unwrap_or_default();

        let now = Instant::now();
        for ev in events {
            match ev {
                WebViewEvent::WindowOpened => {
                    self.youtube_state.window_open = true;
                    if self.youtube_state.lifecycle == PlayerLifecycleState::Closed {
                        self.youtube_state.lifecycle = PlayerLifecycleState::Unstarted;
                    }
                }
                WebViewEvent::WindowClosed => {
                    self.youtube_state.window_open = false;
                    self.youtube_state.lifecycle = PlayerLifecycleState::Closed;
                }
                WebViewEvent::PlayerReady => {
                    self.youtube_state.last_error = None;
                }
                WebViewEvent::StateUpdate {
                    lifecycle,
                    current_time_secs,
                    duration_secs,
                    playback_rate,
                    available_rates,
                    volume,
                    muted,
                    video_id,
                    title,
                } => {
                    self.youtube_state.lifecycle = lifecycle;
                    if !self.youtube_seek_dragging {
                        self.youtube_state.current_time_secs = current_time_secs;
                    }
                    self.youtube_state.duration_secs = duration_secs;
                    self.youtube_state.playback_rate = playback_rate;
                    if !available_rates.is_empty() {
                        self.youtube_state.available_rates = available_rates;
                    }
                    self.youtube_state.volume = volume;
                    self.youtube_state.muted = muted;

                    if let Some(vid) = video_id {
                        self.youtube_state.video_id = Some(vid.clone());
                        if let Some(ref t) = title {
                            self.youtube_state.video_title = Some(t.clone());
                            update_entry_title(&mut self.youtube_history, &vid, t);
                            update_entry_title(&mut self.youtube_bookmarks, &vid, t);
                        }
                    } else if let Some(t) = title {
                        self.youtube_state.video_title = Some(t);
                    }

                    // Enforce A-B repeat via official IFrame API `seekTo(point_a, true)`.
                    if lifecycle == PlayerLifecycleState::Playing
                        && let Some(target_a) =
                            self.youtube_state.ab_loop.loop_target(current_time_secs)
                    {
                        let debounced = self
                            .last_ab_loop_seek
                            .is_some_and(|t| now.duration_since(t) < Duration::from_millis(400));
                        if !debounced {
                            self.last_ab_loop_seek = Some(now);
                            if let Some(ref host) = self.youtube_host {
                                let _ = host.send(WebViewCommand::SeekTo(target_a));
                            }
                        }
                    }
                }
                WebViewEvent::YoutubeError(code) => {
                    self.youtube_state.lifecycle = PlayerLifecycleState::Error;
                    self.youtube_state.last_error = Some(describe_youtube_error(code));
                }
                WebViewEvent::RuntimeError(msg) => {
                    self.youtube_state.last_error = Some(msg);
                }
            }
        }

        // 3. Publish latest playback state snapshot to any observers.
        self.youtube_bus.publish_snapshot(&self.youtube_state);

        // 4. Optional YouTube <-> Track playback synchronization.
        let new_lifecycle = self.youtube_state.lifecycle;
        if self.youtube_sync_enabled && new_lifecycle != self.prev_youtube_lifecycle {
            if new_lifecycle == PlayerLifecycleState::Playing
                && self.playback_track.is_some()
                && !self.state.playback_playing()
                && self.state.recording_state() == RecordingState::Idle
            {
                self.recorder_play_with_sync_offset();
            } else if matches!(
                new_lifecycle,
                PlayerLifecycleState::Paused | PlayerLifecycleState::Ended
            ) && self.state.playback_playing()
            {
                self.recorder_pause_track();
            }
        }
        self.prev_youtube_lifecycle = new_lifecycle;
    }

    // -------------------------------------------------------------------------
    // Guitar Recording, Playback & Metronome Controller
    // -------------------------------------------------------------------------

    pub(super) fn recorder_start_recording(&mut self) {
        let Some(ref mut host) = self.host else {
            self.recorder_error = Some("Start the audio engine before recording.".to_string());
            return;
        };

        let dir = self
            .recordings_dir
            .clone()
            .or_else(default_recordings_dir)
            .unwrap_or_else(|| PathBuf::from("recordings"));
        let wav_path = generate_recording_path(&dir);
        let sample_rate = host.info.output_sample_rate;
        let metadata = RecordingMetadata {
            bpm: sanitize_bpm(self.metronome_bpm),
            time_signature: self.metronome_time_sig.sanitized(),
            sample_rate,
            total_samples: 0,
            youtube_video_id: self.youtube_state.video_id.clone(),
            youtube_sync_offset_ms: self.youtube_sync_offset_ms,
            ..Default::default()
        };

        self.state.reset_recording_dropped();
        self.recorder_error = None;
        self.recorder_status = Some(format!(
            "Recording to '{}'...",
            wav_path
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| wav_path.display().to_string())
        ));

        host.start_recording_worker(wav_path, metadata);
        if host
            .send_recorder_command(RecorderCommand::StartRecording {
                bpm: self.metronome_bpm,
                time_signature: self.metronome_time_sig,
                count_in_bars: self.metronome_count_in_bars,
            })
            .is_err()
        {
            host.stop_recording_worker();
            self.recorder_error = Some("Audio command queue is busy; try again.".to_string());
        }
    }

    pub(super) fn recorder_stop_recording(&mut self) {
        if let Some(ref mut host) = self.host {
            let _ = host.send_recorder_command(RecorderCommand::StopRecording);
            host.stop_recording_worker();
        }
    }

    pub(super) fn set_loaded_playback_track(&mut self, track: Arc<PlaybackTrack>) {
        // Automatically adopt the track's recorded BPM and time signature when sync is enabled.
        if self.metronome_sync_to_track {
            if let Some(bpm) = track.bpm() {
                self.metronome_bpm = sanitize_bpm(bpm);
                self.state.set_metronome_bpm(self.metronome_bpm);
            }
            if let Some(ts) = track.time_signature() {
                self.metronome_time_sig = ts.sanitized();
                self.state
                    .set_metronome_time_signature(self.metronome_time_sig);
            }
        }

        if let Some(ref mut host) = self.host {
            let _ =
                host.send_recorder_command(RecorderCommand::LoadTrack(Some(Arc::clone(&track))));
        } else {
            self.state
                .set_playback_total_samples(track.samples.len() as u64);
            self.state.set_playback_position_samples(0);
            self.state.set_playback_playing(false);
        }
        self.playback_track = Some(track);
    }

    pub(super) fn recorder_clear_track(&mut self) {
        self.playback_track = None;
        self.recorder_status = None;
        self.recorder_error = None;
        if let Some(ref mut host) = self.host {
            let _ = host.send_recorder_command(RecorderCommand::LoadTrack(None));
        } else {
            self.state.set_playback_playing(false);
            self.state.set_playback_position_samples(0);
            self.state.set_playback_total_samples(0);
        }
    }

    pub(super) fn recorder_play_track(&mut self) {
        if self.playback_track.is_none() {
            return;
        }
        if let Some(ref mut host) = self.host {
            let _ = host.send_recorder_command(RecorderCommand::PlayTrack);
        } else {
            self.recorder_error =
                Some("Start the audio engine to play back recordings.".to_string());
        }
    }

    pub(super) fn recorder_play_with_sync_offset(&mut self) {
        if self.playback_track.is_none() {
            return;
        }
        let sr = self.active_sample_rate() as f64;
        let offset_samples = ((self.youtube_sync_offset_ms as f64 / 1000.0) * sr).round() as isize;
        if let Some(ref mut host) = self.host {
            let _ =
                host.send_recorder_command(RecorderCommand::StartSyncedPlayback { offset_samples });
        }
    }

    pub(super) fn recorder_pause_track(&mut self) {
        if let Some(ref mut host) = self.host {
            let _ = host.send_recorder_command(RecorderCommand::PauseTrack);
        }
    }

    pub(super) fn recorder_stop_track(&mut self) {
        if let Some(ref mut host) = self.host {
            let _ = host.send_recorder_command(RecorderCommand::StopTrack);
        }
    }

    pub(super) fn recorder_seek_secs(&mut self, secs: f64) {
        let sr = self
            .playback_track
            .as_ref()
            .map(|t| t.sample_rate)
            .unwrap_or_else(|| self.active_sample_rate());
        let sample_pos = (secs.max(0.0) * sr as f64).round() as usize;
        if let Some(ref mut host) = self.host {
            let _ = host.send_recorder_command(RecorderCommand::SeekTrack(sample_pos));
        }
    }

    pub(super) fn recorder_sync_play_with_youtube(&mut self) {
        if self.youtube_state.video_id.is_some() {
            self.youtube_dispatch(PracticeTransportCommand::Play);
            self.prev_youtube_lifecycle = PlayerLifecycleState::Playing;
        }
        self.recorder_play_with_sync_offset();
    }

    pub(super) fn recorder_sync_record_with_youtube(&mut self) {
        if self.youtube_state.video_id.is_some() {
            self.youtube_dispatch(PracticeTransportCommand::Play);
            self.prev_youtube_lifecycle = PlayerLifecycleState::Playing;
        }
        self.recorder_start_recording();
    }

    pub(super) fn recorder_tap_tempo(&mut self) {
        let now = Instant::now();
        if let Some(&last) = self.tap_tempo_times.last()
            && now.duration_since(last) > Duration::from_secs(2)
        {
            self.tap_tempo_times.clear();
        }
        self.tap_tempo_times.push(now);
        if self.tap_tempo_times.len() > 6 {
            self.tap_tempo_times.remove(0);
        }
        if self.tap_tempo_times.len() >= 2 {
            let total = self
                .tap_tempo_times
                .last()
                .unwrap()
                .duration_since(*self.tap_tempo_times.first().unwrap())
                .as_secs_f64();
            let intervals = (self.tap_tempo_times.len() - 1) as f64;
            if total > 0.05 {
                let bpm = sanitize_bpm(((60.0 * intervals) / total) as f32);
                self.metronome_bpm = (bpm * 2.0).round() / 2.0;
                self.state.set_metronome_bpm(self.metronome_bpm);
            }
        }
    }

    pub(super) fn recorder_pick_and_load_wav(&mut self) {
        let mut dialog = rfd::FileDialog::new()
            .set_title("Load Recorded Guitar Track (.wav)")
            .add_filter("WAV Audio", &["wav", "WAV"]);

        if let Some(dir) = self
            .recordings_dir
            .as_ref()
            .filter(|p| p.is_dir())
            .cloned()
            .or_else(Self::initial_asset_dir)
        {
            dialog = dialog.set_directory(dir);
        }

        let Some(path) = dialog.pick_file() else {
            return;
        };

        self.loading_track = true;
        self.recorder_error = None;
        let target_sr = self.active_sample_rate();
        let tx = self.load_tx.clone();
        std::thread::spawn(move || {
            let outcome = load_playback_track(&path, target_sr);
            let _ = tx.send(LoadResult::PlaybackTrack { path, outcome });
        });
    }

    pub(super) fn recorder_save_track_as(&mut self) {
        let Some(ref track) = self.playback_track else {
            return;
        };
        let mut dialog = rfd::FileDialog::new()
            .set_title("Save Guitar Recording (.wav)")
            .add_filter("WAV Audio", &["wav"])
            .set_file_name(&track.display_name);

        if let Some(dir) = self.recordings_dir.as_ref().filter(|p| p.is_dir()) {
            dialog = dialog.set_directory(dir);
        }

        let Some(mut path) = dialog.save_file() else {
            return;
        };
        if path.extension().is_none() {
            path.set_extension("wav");
        }

        let meta = track.metadata.clone().unwrap_or_else(|| RecordingMetadata {
            bpm: self.metronome_bpm,
            time_signature: self.metronome_time_sig,
            sample_rate: track.sample_rate,
            total_samples: track.samples.len(),
            ..Default::default()
        });

        match save_wav_with_metadata(&path, &track.samples, track.sample_rate, Some(&meta)) {
            Ok(()) => {
                self.recorder_status = Some(format!(
                    "Saved '{}'",
                    path.file_name()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_else(|| path.display().to_string())
                ));
                self.recorder_error = None;
            }
            Err(err) => {
                error!(error = %err, "Failed to save WAV recording");
                self.recorder_error = Some(format!("Save failed: {err:#}"));
            }
        }
    }

    pub(super) fn recorder_open_recordings_folder(&mut self) {
        let Some(dir) = self.recordings_dir.clone().or_else(default_recordings_dir) else {
            return;
        };
        let _ = std::fs::create_dir_all(&dir);
        #[cfg(windows)]
        {
            let _ = std::process::Command::new("explorer").arg(&dir).spawn();
        }
    }

    fn poll_recorder_events(&mut self) {
        let (beat, counter) = self.state.metronome_beat_state();
        if counter != self.metronome_last_beat_counter {
            self.metronome_last_beat_counter = counter;
            self.metronome_current_beat = beat;
            self.metronome_beat_flash_at = Some(Instant::now());
        }

        let events = self
            .host
            .as_ref()
            .map(AsioHost::drain_recording_events)
            .unwrap_or_default();

        for ev in events {
            match ev {
                RecordingWorkerEvent::Completed { wav_path, track } => {
                    let dur = track.duration_secs();
                    let bpm_info = track
                        .bpm()
                        .map(|b| format!(" · {b:.0} BPM"))
                        .unwrap_or_default();
                    self.set_loaded_playback_track(track);
                    self.recorder_status = Some(format!(
                        "Recorded '{}' ({dur:.1}s{bpm_info})",
                        wav_path
                            .file_name()
                            .map(|s| s.to_string_lossy().into_owned())
                            .unwrap_or_else(|| wav_path.display().to_string())
                    ));
                    self.recorder_error = None;
                }
                RecordingWorkerEvent::Error(msg) => {
                    self.recorder_error = Some(msg);
                }
            }
        }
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

        // 2b. Poll YouTube Practice Player WebView2 events & external session commands.
        self.poll_youtube_events();

        // 2c. Poll the Tab Player window (loaded tab, notes being played).
        self.poll_tab_events();

        // 2d. Poll Recording worker completions & metronome beat flashes.
        self.poll_recorder_events();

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
            || self.tab.playing
            || self.loading_nam
            || self.loading_cab
            || self.loading_track
            || self.loading_pedals.iter().any(|&l| l)
        {
            ctx.request_repaint_after(Duration::from_millis(16));
        } else if self.youtube_state.window_open || self.tab.window_open {
            ctx.request_repaint_after(Duration::from_millis(200));
        } else if self.pending_config_save_since.is_some() {
            ctx.request_repaint_after(Duration::from_millis(250));
        }

        self.render_ui(ctx);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.save_app_config_now();
        self.tab.shutdown();
        if let Some(ref mut yt) = self.youtube_host {
            yt.shutdown();
        }
        self.state.running.store(false, Ordering::Relaxed);
        self.stop_audio_engine();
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
                .is_some_and(|ext| {
                    ext.eq_ignore_ascii_case("nam") || ext.eq_ignore_ascii_case("namb")
                });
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
