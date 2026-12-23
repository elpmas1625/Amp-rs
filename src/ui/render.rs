use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Color32, CornerRadius, Margin, Pos2, Rect, RichText, Sense, Stroke, Vec2,
};

use crate::audio::asio_host::OutputMode;
use crate::config::TunerView;
use crate::dsp::processor::MAX_PEDAL_SLOTS;
use crate::license::{
    APP_DESCRIPTION, APP_LICENSE_ID, APP_NAME, APP_REPOSITORY, APP_VERSION, GPL_V3_TEXT,
    LICENSE_NOTICE, THIRD_PARTY_NOTICES,
};
use crate::recorder::metronome::{MAX_BPM, MIN_BPM};
use crate::recorder::{RecordingState, TimeSignature, format_time_mmss_tenths};
use crate::ui::app::{AmpApp, OptionalTab};
use crate::ui::theme::{Palette, accent_button, rack_card, section_title, sub_card};
use crate::ui::widgets::{
    KnobSpec, led_indicator, meter_db_scale, power_toggle, rotary_knob, segmented_level_meter,
    status_chip, status_pill_led,
};
use crate::youtube::session::{
    PLAYBACK_RATE_PRESETS, PlayerLifecycleState, PracticeTransportCommand,
};
use crate::youtube::url::format_timestamp;

impl AmpApp {
    pub(super) fn active_pedal_count(&self) -> usize {
        (0..MAX_PEDAL_SLOTS)
            .filter(|&i| self.pedal_summaries[i].is_some() && self.pedals[i].enabled)
            .count()
    }

    pub(super) fn active_optional_module_count(&self) -> usize {
        let mut count = 0;
        if self.active_pedal_count() > 0 {
            count += 1;
        }
        if self.gate.enabled {
            count += 1;
        }
        if self.eq.enabled {
            count += 1;
        }
        if self.delay.enabled {
            count += 1;
        }
        if self.reverb.enabled {
            count += 1;
        }
        if self.show_tuner {
            count += 1;
        }
        count
    }

    pub(super) fn open_optional_tab(&mut self, tab: OptionalTab) {
        self.show_optional_fx = true;
        self.optional_tab = tab;
        if tab == OptionalTab::Tuner && !self.show_tuner {
            self.show_tuner = true;
            self.state.set_tuner_enabled(true);
        }
    }

    pub(super) fn render_ui(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default()
            .frame(
                egui::Frame::central_panel(&ctx.style())
                    .fill(Palette::BG_CANVAS)
                    .inner_margin(Margin::same(14)),
            )
            .show(ctx, |ui| {
                self.render_header(ui);
                ui.add_space(8.0);
                self.render_status_and_signal_chain(ui);
                self.render_io_settings(ui);
                ui.add_space(10.0);

                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        // --- ESSENTIAL CORE (Always Visible) ---
                        self.render_amp_and_cab_section(ui);
                        ui.add_space(10.0);
                        self.render_gain_and_meters(ui);
                        ui.add_space(10.0);

                        // --- YOUTUBE PRACTICE SESSION (Collapsible) ---
                        if self.show_youtube_panel {
                            self.render_youtube_practice_panel(ui);
                            ui.add_space(10.0);
                        }

                        // --- GUITAR RECORDER & METRONOME (Collapsible) ---
                        if self.show_recorder_panel {
                            self.render_recorder_panel(ui);
                            ui.add_space(10.0);
                        }

                        // --- OPTIONAL FX & TOOLS (Collapsed by Default) ---
                        self.render_optional_fx_section(ui);
                    });
            });

        self.render_about_modal(ctx);
    }

    fn render_header(&mut self, ui: &mut egui::Ui) {
        egui::Frame::new()
            .fill(Palette::BG_HEADER)
            .stroke(Stroke::new(1.0_f32, Palette::BORDER))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    // Brand badge + Title
                    led_indicator(
                        ui,
                        if self.host.is_some() {
                            Palette::ACCENT_AMBER
                        } else {
                            Palette::LED_OFF
                        },
                        self.host.is_some(),
                        4.0,
                    );
                    ui.label(
                        RichText::new("Amp-rs")
                            .strong()
                            .size(19.0)
                            .color(Palette::TEXT_PRIMARY),
                    );

                    // Active Preset Pill
                    let preset_text = match self.active_preset_name {
                        Some(ref name) => format!("Preset · {name}"),
                        None => "Default Rig".to_string(),
                    };
                    egui::Frame::new()
                        .fill(Palette::BG_SUBCARD)
                        .stroke(Stroke::new(1.0_f32, Palette::BORDER))
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin::symmetric(8, 2))
                        .show(ui, |ui| {
                            ui.label(RichText::new(preset_text).size(11.5).color(
                                if self.active_preset_name.is_some() {
                                    Palette::ACCENT_AMBER
                                } else {
                                    Palette::TEXT_MUTED
                                },
                            ));
                        });

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        // About / License dialog toggle
                        let about_btn = if self.show_about {
                            accent_button("About", Palette::BG_CONTROL_ACTIVE, Color32::WHITE)
                        } else {
                            egui::Button::new(RichText::new("About").size(12.0))
                        };
                        if ui
                            .add(about_btn)
                            .on_hover_text("About Amp-rs & GNU GPL v3.0 License")
                            .clicked()
                        {
                            self.show_about = !self.show_about;
                        }

                        // Audio I/O toggle
                        let io_label = if self.show_io_settings {
                            "Audio I/O ▲"
                        } else {
                            "Audio I/O ▼"
                        };
                        let io_btn = if self.show_io_settings {
                            accent_button(io_label, Palette::BG_CONTROL_ACTIVE, Color32::WHITE)
                        } else {
                            egui::Button::new(RichText::new(io_label).size(12.0))
                        };
                        if ui.add(io_btn).clicked() {
                            self.show_io_settings = !self.show_io_settings;
                            if self.show_io_settings {
                                self.refresh_device_lists();
                            }
                        }

                        // Recorder & Metronome toggle
                        let rec_state = self.state.recording_state();
                        let track_playing = self.state.playback_playing();
                        let rec_label = if rec_state == RecordingState::Recording {
                            "REC ●"
                        } else if rec_state == RecordingState::CountIn {
                            "COUNT-IN"
                        } else if self.show_recorder_panel {
                            "Rec / Metro ▲"
                        } else if track_playing {
                            "Rec / Metro ▶"
                        } else {
                            "Rec / Metro ▼"
                        };
                        let rec_btn = if rec_state == RecordingState::Recording {
                            accent_button(rec_label, Palette::LED_RED_BG, Palette::LED_RED)
                        } else if rec_state == RecordingState::CountIn {
                            accent_button(rec_label, Palette::LED_WARN_BG, Palette::LED_WARN)
                        } else if self.show_recorder_panel {
                            accent_button(rec_label, Palette::BG_CONTROL_ACTIVE, Color32::WHITE)
                        } else if track_playing {
                            accent_button(rec_label, Palette::ACCENT_CYAN_DIM, Color32::WHITE)
                        } else {
                            egui::Button::new(RichText::new(rec_label).size(12.0))
                        };
                        if ui
                            .add(rec_btn)
                            .on_hover_text(
                                "Guitar-only Recorder, Playback & Sample-Accurate Metronome",
                            )
                            .clicked()
                        {
                            self.show_recorder_panel = !self.show_recorder_panel;
                        }

                        // YouTube Practice Session toggle
                        let yt_label = if self.show_youtube_panel {
                            "YouTube ▲"
                        } else if self.youtube_state.lifecycle.is_playing() {
                            "YouTube ●"
                        } else {
                            "YouTube ▼"
                        };
                        let yt_btn = if self.show_youtube_panel {
                            accent_button(yt_label, Palette::BG_CONTROL_ACTIVE, Color32::WHITE)
                        } else if self.youtube_state.lifecycle.is_playing() {
                            accent_button(yt_label, Palette::LED_GREEN_BG, Color32::WHITE)
                        } else {
                            egui::Button::new(RichText::new(yt_label).size(12.0))
                        };
                        if ui
                            .add(yt_btn)
                            .on_hover_text(
                                "YouTube Practice Session (Official IFrame Player in WebView2)",
                            )
                            .clicked()
                        {
                            self.show_youtube_panel = !self.show_youtube_panel;
                        }

                        // Preset controls
                        if ui.button("Save Preset").clicked() {
                            self.save_preset_dialog();
                        }
                        if ui.button("Load Preset").clicked() {
                            self.load_preset_dialog();
                        }

                        ui.separator();

                        // Audio Engine Start / Stop + LED status pill
                        if self.host.is_some() {
                            if ui.button("Stop").clicked() {
                                self.stop_audio_engine();
                            }
                            status_pill_led(
                                ui,
                                "RUNNING",
                                Palette::LED_GREEN,
                                Palette::LED_GREEN_BG,
                                true,
                            );
                        } else {
                            if ui
                                .add(accent_button(
                                    "Start Audio",
                                    Palette::LED_GREEN_BG,
                                    Color32::WHITE,
                                ))
                                .clicked()
                            {
                                self.start_audio_engine();
                            }
                            status_pill_led(
                                ui,
                                "STOPPED",
                                Palette::LED_RED,
                                Palette::LED_RED_BG,
                                true,
                            );
                        }
                    });
                });
            });

        if let Some(ref msg) = self.preset_status {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                led_indicator(ui, Palette::LED_GREEN, true, 2.8);
                ui.label(RichText::new(msg).size(11.5).color(Palette::LED_GREEN));
            });
        }

        if !self.startup_warnings.is_empty() {
            ui.add_space(6.0);
            let mut dismiss = false;
            egui::Frame::new()
                .fill(Palette::LED_WARN_BG)
                .stroke(Stroke::new(1.0_f32, Palette::LED_WARN))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::symmetric(10, 6))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            for warning in &self.startup_warnings {
                                ui.label(
                                    RichText::new(format!("⚠ {warning}"))
                                        .size(11.5)
                                        .color(Color32::from_rgb(250, 224, 150)),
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

    fn render_status_and_signal_chain(&mut self, ui: &mut egui::Ui) {
        egui::Frame::new()
            .fill(Palette::BG_SUBCARD)
            .stroke(Stroke::new(1.0_f32, Palette::BORDER))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(Margin::symmetric(12, 8))
            .show(ui, |ui| {
                // Row 1: Audio I/O & DSP Telemetry
                if let Some(ref host) = self.host {
                    let info = &host.info;
                    let buffer_str = if let Some(frames) = info.actual_buffer_frames {
                        let ms = (frames as f64 / info.output_sample_rate as f64) * 1000.0;
                        format!("{frames} smp ({ms:.2} ms)")
                    } else if self.telemetry.block_frames > 0 {
                        let frames = self.telemetry.block_frames;
                        let ms = (frames as f64 / info.output_sample_rate as f64) * 1000.0;
                        format!("{frames} smp ({ms:.2} ms)")
                    } else {
                        format!("{:?}", info.buffer_size)
                    };

                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new("IN").strong().size(10.5).color(Palette::TEXT_MUTED));
                        ui.label(
                            RichText::new(format!(
                                "{} (Ch{})",
                                info.input_device_name,
                                info.selected_input_channel + 1
                            ))
                            .size(11.5)
                            .color(Palette::TEXT_PRIMARY),
                        );

                        ui.label(RichText::new("·").color(Palette::TEXT_MUTED));
                        ui.label(RichText::new("OUT").strong().size(10.5).color(Palette::TEXT_MUTED));
                        ui.label(
                            RichText::new(format!(
                                "{:?} · {}",
                                info.output_mode, info.output_device_name
                            ))
                            .size(11.5)
                            .color(Palette::TEXT_PRIMARY),
                        );

                        ui.label(RichText::new("·").color(Palette::TEXT_MUTED));
                        ui.label(
                            RichText::new(format!("{} Hz", info.output_sample_rate))
                                .monospace()
                                .size(11.5)
                                .color(Palette::TEXT_SECONDARY),
                        );
                        ui.label(RichText::new("·").color(Palette::TEXT_MUTED));
                        ui.label(
                            RichText::new(buffer_str)
                                .monospace()
                                .size(11.5)
                                .color(Palette::TEXT_SECONDARY),
                        );

                        ui.label(RichText::new("·").color(Palette::TEXT_MUTED));
                        let cpu_color = if self.telemetry.cpu_pct >= 75.0 {
                            Palette::LED_RED
                        } else if self.telemetry.cpu_pct >= 50.0 {
                            Palette::LED_WARN
                        } else {
                            Palette::LED_GREEN
                        };
                        ui.label(
                            RichText::new(format!(
                                "DSP {:.0}µs ({:.1}%)",
                                self.telemetry.dsp_avg_us, self.telemetry.cpu_pct
                            ))
                            .monospace()
                            .size(11.5)
                            .color(cpu_color),
                        )
                        .on_hover_text(format!(
                            "DSP avg: {:.1} µs · max: {} µs · CPU budget: {:.1}%",
                            self.telemetry.dsp_avg_us,
                            self.telemetry.dsp_max_us,
                            self.telemetry.cpu_pct
                        ));

                        ui.label(RichText::new("·").color(Palette::TEXT_MUTED));
                        let xruns = self.telemetry.overruns + self.telemetry.underruns;
                        let xrun_color = if xruns > 0 {
                            Palette::LED_WARN
                        } else {
                            Palette::TEXT_MUTED
                        };
                        let xrun_text = format!(
                            "Xruns {}/{}",
                            self.telemetry.overruns, self.telemetry.underruns
                        );
                        if ui
                            .add(
                                egui::Label::new(
                                    RichText::new(xrun_text)
                                        .monospace()
                                        .size(11.0)
                                        .color(xrun_color),
                                )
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
                        RichText::new(
                            "Audio engine is stopped. Click 'Start Audio' or open 'Audio I/O' to select devices.",
                        )
                        .size(12.0)
                        .color(Palette::TEXT_SECONDARY),
                    );
                }

                if let Some(ref err) = self.audio_error {
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(format!("Audio Error: {err}"))
                            .size(11.5)
                            .color(Palette::LED_RED),
                    );
                }

                ui.add_space(6.0);
                ui.separator();
                ui.add_space(5.0);

                // Row 2: Live Interactive Signal Chain Strip
                let active_pedals = self.active_pedal_count();
                let amp_active = self.nam_summary.is_some() && !self.amp_bypass;
                let cab_active = self.cab_summary.is_some() && !self.ir_bypass;

                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 5.0;
                    ui.label(
                        RichText::new("CHAIN")
                            .strong()
                            .size(10.0)
                            .color(Palette::TEXT_MUTED),
                    );

                    let pedal_lbl = if active_pedals > 0 {
                        format!("Pedals ({active_pedals})")
                    } else {
                        "Pedals".to_string()
                    };
                    if status_chip(
                        ui,
                        &pedal_lbl,
                        Palette::LED_GREEN,
                        active_pedals > 0,
                        self.show_optional_fx && self.optional_tab == OptionalTab::Pedals,
                    )
                    .on_hover_text("Open Pre-Amp Pedals (Optional)")
                    .clicked()
                    {
                        self.open_optional_tab(OptionalTab::Pedals);
                    }

                    chain_arrow(ui);

                    if status_chip(
                        ui,
                        "Gate",
                        Palette::LED_GREEN,
                        self.gate.enabled,
                        self.show_optional_fx && self.optional_tab == OptionalTab::GateEq,
                    )
                    .on_hover_text("Open Noise Gate (Optional)")
                    .clicked()
                    {
                        self.open_optional_tab(OptionalTab::GateEq);
                    }

                    chain_arrow(ui);

                    if status_chip(ui, "NAM Amp", Palette::ACCENT_AMBER, amp_active, false)
                        .on_hover_text("Click to toggle NAM Amp bypass")
                        .clicked()
                    {
                        self.amp_bypass = !self.amp_bypass;
                        self.state.set_amp_bypass(self.amp_bypass);
                    }

                    chain_arrow(ui);

                    if status_chip(
                        ui,
                        "EQ",
                        Palette::ACCENT_VIOLET,
                        self.eq.enabled,
                        self.show_optional_fx && self.optional_tab == OptionalTab::GateEq,
                    )
                    .on_hover_text("Open 3-Band EQ (Optional)")
                    .clicked()
                    {
                        self.open_optional_tab(OptionalTab::GateEq);
                    }

                    chain_arrow(ui);

                    if status_chip(ui, "Cab IR", Palette::ACCENT_CYAN, cab_active, false)
                        .on_hover_text("Click to toggle Cabinet IR bypass")
                        .clicked()
                    {
                        self.ir_bypass = !self.ir_bypass;
                        self.state.set_ir_bypass(self.ir_bypass);
                    }

                    chain_arrow(ui);

                    if status_chip(
                        ui,
                        "Delay",
                        Palette::ACCENT_CYAN,
                        self.delay.enabled,
                        self.show_optional_fx && self.optional_tab == OptionalTab::Spatial,
                    )
                    .on_hover_text("Open Delay (Optional)")
                    .clicked()
                    {
                        self.open_optional_tab(OptionalTab::Spatial);
                    }

                    chain_arrow(ui);

                    if status_chip(
                        ui,
                        "Reverb",
                        Palette::ACCENT_CYAN,
                        self.reverb.enabled,
                        self.show_optional_fx && self.optional_tab == OptionalTab::Spatial,
                    )
                    .on_hover_text("Open Reverb (Optional)")
                    .clicked()
                    {
                        self.open_optional_tab(OptionalTab::Spatial);
                    }
                });
            });
    }

    fn render_io_settings(&mut self, ui: &mut egui::Ui) {
        if !self.show_io_settings {
            return;
        }

        ui.add_space(8.0);
        rack_card(ui, Some(Palette::BORDER_STRONG), |ui| {
            ui.horizontal(|ui| {
                ui.label(section_title("AUDIO I/O SETTINGS"));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add(accent_button(
                            "Apply & Reconnect",
                            Palette::ACCENT_CYAN_DIM,
                            Color32::WHITE,
                        ))
                        .clicked()
                    {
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

            ui.add_space(8.0);

            egui::Grid::new("audio_io_grid")
                .num_columns(2)
                .spacing([14.0, 8.0])
                .show(ui, |ui| {
                    ui.label(RichText::new("ASIO Input Device").color(Palette::TEXT_SECONDARY));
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
                                .selectable_label(
                                    self.asio_config.device_hint.is_none(),
                                    "(Default ASIO)",
                                )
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

                    ui.label(RichText::new("Input Channel").color(Palette::TEXT_SECONDARY));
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

                    ui.label(RichText::new("Output Mode").color(Palette::TEXT_SECONDARY));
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
                        ui.label(
                            RichText::new("WASAPI Output Device").color(Palette::TEXT_SECONDARY),
                        );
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

    /// Essential Section 1: NAM Amp Model & Cabinet IR side-by-side (or stacked on narrow windows).
    fn render_amp_and_cab_section(&mut self, ui: &mut egui::Ui) {
        if let Some(ref err) = self.load_error {
            let mut dismiss = false;
            egui::Frame::new()
                .fill(Palette::LED_RED_BG)
                .stroke(Stroke::new(1.0_f32, Palette::LED_RED))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::symmetric(10, 6))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(err)
                                .size(12.0)
                                .color(Color32::from_rgb(255, 190, 190)),
                        );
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
            ui.add_space(8.0);
        }

        if ui.available_width() >= 640.0 {
            ui.columns(2, |cols| {
                self.render_nam_card(&mut cols[0]);
                self.render_cab_card(&mut cols[1]);
            });
        } else {
            self.render_nam_card(ui);
            ui.add_space(8.0);
            self.render_cab_card(ui);
        }
    }

    fn render_nam_card(&mut self, ui: &mut egui::Ui) {
        let is_active = self.nam_summary.is_some() && !self.amp_bypass;
        let accent = if is_active {
            Some(Color32::from_rgba_unmultiplied(
                Palette::ACCENT_AMBER.r(),
                Palette::ACCENT_AMBER.g(),
                Palette::ACCENT_AMBER.b(),
                125,
            ))
        } else {
            None
        };

        rack_card(ui, accent, |ui| {
            ui.set_min_height(106.0);

            ui.horizontal(|ui| {
                led_indicator(ui, Palette::ACCENT_AMBER, is_active, 3.6);
                ui.label(section_title("NAM AMP MODEL"));
                if self.loading_nam {
                    ui.spinner();
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let mut engaged = !self.amp_bypass;
                    if power_toggle(ui, &mut engaged, "ACTIVE", "BYPASS", Palette::ACCENT_AMBER) {
                        self.amp_bypass = !engaged;
                        self.state.set_amp_bypass(self.amp_bypass);
                    }
                });
            });

            ui.add_space(8.0);

            if self.loading_nam {
                ui.label(
                    RichText::new("Loading & prewarming neural model...")
                        .size(13.0)
                        .color(Palette::ACCENT_CYAN),
                );
            } else if let Some(ref nam) = self.nam_summary {
                let name_color = if self.amp_bypass {
                    Palette::TEXT_MUTED
                } else {
                    Palette::ACCENT_AMBER
                };
                ui.add(
                    egui::Label::new(
                        RichText::new(&nam.file_name)
                            .strong()
                            .size(15.0)
                            .color(name_color),
                    )
                    .truncate(),
                )
                .on_hover_text(&nam.file_name);

                let resample_text = if nam.resampled {
                    format!(
                        " · Resampled → {} Hz (+{} smp)",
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
                    .size(11.5)
                    .color(Palette::TEXT_MUTED),
                );
            } else {
                ui.label(
                    RichText::new("No NAM model loaded")
                        .strong()
                        .size(14.0)
                        .color(Palette::TEXT_MUTED),
                );
                ui.label(
                    RichText::new("Clean passthrough · Load a .nam / .namb file")
                        .size(11.5)
                        .color(Palette::TEXT_MUTED),
                );
            }

            ui.add_space(10.0);

            ui.horizontal(|ui| {
                if ui
                    .add_enabled(
                        !self.loading_nam,
                        accent_button("Load .nam...", Palette::ACCENT_AMBER_DIM, Color32::WHITE),
                    )
                    .clicked()
                {
                    self.pick_and_load_nam();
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
            });
        });
    }

    fn render_cab_card(&mut self, ui: &mut egui::Ui) {
        let is_active = self.cab_summary.is_some() && !self.ir_bypass;
        let accent = if is_active {
            Some(Color32::from_rgba_unmultiplied(
                Palette::ACCENT_CYAN.r(),
                Palette::ACCENT_CYAN.g(),
                Palette::ACCENT_CYAN.b(),
                125,
            ))
        } else {
            None
        };

        rack_card(ui, accent, |ui| {
            ui.set_min_height(106.0);

            ui.horizontal(|ui| {
                led_indicator(ui, Palette::ACCENT_CYAN, is_active, 3.6);
                ui.label(section_title("CABINET IR"));
                if self.loading_cab {
                    ui.spinner();
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let mut engaged = !self.ir_bypass;
                    if power_toggle(ui, &mut engaged, "ACTIVE", "BYPASS", Palette::ACCENT_CYAN) {
                        self.ir_bypass = !engaged;
                        self.state.set_ir_bypass(self.ir_bypass);
                    }
                });
            });

            ui.add_space(8.0);

            if self.loading_cab {
                ui.label(
                    RichText::new("Loading cabinet impulse response...")
                        .size(13.0)
                        .color(Palette::ACCENT_CYAN),
                );
            } else if let Some(ref ir) = self.cab_summary {
                let name_color = if self.ir_bypass {
                    Palette::TEXT_MUTED
                } else {
                    Palette::ACCENT_CYAN
                };
                ui.add(
                    egui::Label::new(
                        RichText::new(&ir.file_name)
                            .strong()
                            .size(15.0)
                            .color(name_color),
                    )
                    .truncate(),
                )
                .on_hover_text(&ir.file_name);

                let lat_ms = (ir.latency_samples as f64 / ir.sample_rate.max(1) as f64) * 1000.0;
                ui.label(
                    RichText::new(format!(
                        "{} smp @ {} Hz · Part {} ({:.2} ms)",
                        ir.ir_samples, ir.sample_rate, ir.partition_size, lat_ms
                    ))
                    .size(11.5)
                    .color(Palette::TEXT_MUTED),
                );
            } else {
                ui.label(
                    RichText::new("No Cabinet IR loaded")
                        .strong()
                        .size(14.0)
                        .color(Palette::TEXT_MUTED),
                );
                ui.label(
                    RichText::new("Direct amp output · Load a mono .wav IR file")
                        .size(11.5)
                        .color(Palette::TEXT_MUTED),
                );
            }

            ui.add_space(10.0);

            ui.horizontal(|ui| {
                if ui
                    .add_enabled(
                        !self.loading_cab,
                        accent_button(
                            "Load IR (.wav)...",
                            Palette::ACCENT_CYAN_DIM,
                            Color32::WHITE,
                        ),
                    )
                    .clicked()
                {
                    self.pick_and_load_cab();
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
            });
        });
    }

    /// Essential Section 2: Tactile Rotary Gain/Volume Knobs + Segmented Studio Level Meters.
    fn render_gain_and_meters(&mut self, ui: &mut egui::Ui) {
        rack_card(ui, None, |ui| {
            ui.horizontal(|ui| {
                ui.label(section_title("GAIN STAGING & LEVEL METERS"));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        RichText::new("Double-click knob to reset to 0 dB")
                            .size(10.5)
                            .color(Palette::TEXT_MUTED),
                    );
                });
            });

            ui.add_space(10.0);

            ui.horizontal(|ui| {
                // Left: Hardware rotary knobs for Input Gain & Output Volume
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 12.0;

                    if rotary_knob(
                        ui,
                        &mut self.input_gain_db,
                        KnobSpec {
                            label: "INPUT GAIN",
                            unit: " dB",
                            decimals: 1,
                            signed: true,
                            range: -24.0..=36.0,
                            default_value: 0.0,
                            accent: Palette::ACCENT_AMBER,
                            bipolar: true,
                            diameter: 54.0,
                        },
                    ) {
                        self.state.set_input_gain_db(self.input_gain_db);
                    }

                    if rotary_knob(
                        ui,
                        &mut self.output_volume_db,
                        KnobSpec {
                            label: "OUTPUT VOL",
                            unit: " dB",
                            decimals: 1,
                            signed: true,
                            range: -48.0..=18.0,
                            default_value: 0.0,
                            accent: Palette::ACCENT_CYAN,
                            bipolar: true,
                            diameter: 54.0,
                        },
                    ) {
                        self.state.set_output_volume_db(self.output_volume_db);
                    }
                });

                ui.add_space(8.0);
                ui.separator();
                ui.add_space(8.0);

                // Right: Segmented LED meters + dB scale
                ui.vertical(|ui| {
                    let in_label = format!("Input (Ch{})", self.asio_config.input_channel + 1);
                    if segmented_level_meter(
                        ui,
                        &in_label,
                        self.input_meter.display_linear,
                        self.input_meter.peak_hold_linear,
                        self.input_meter.clipped,
                        "CLIP",
                    ) {
                        self.input_meter.clear_clip();
                    }

                    ui.add_space(6.0);

                    if segmented_level_meter(
                        ui,
                        "Output (Post)",
                        self.output_meter.display_linear,
                        self.output_meter.peak_hold_linear,
                        self.output_meter.clipped,
                        "LIMIT",
                    ) {
                        self.output_meter.clear_clip();
                    }

                    ui.add_space(2.0);
                    meter_db_scale(ui);
                });
            });
        });
    }

    /// Optional Section (Collapsed by Default):
    /// Displays live active LED indicators even when collapsed, and expands to reveal
    /// Pre-Amp Pedals, Noise Gate & 3-Band EQ, Delay & Reverb, and Chromatic Tuner.
    fn render_optional_fx_section(&mut self, ui: &mut egui::Ui) {
        let active_pedals = self.active_pedal_count();
        let active_modules = self.active_optional_module_count();

        let border = if active_modules > 0 {
            Some(Color32::from_rgba_unmultiplied(
                Palette::LED_GREEN.r(),
                Palette::LED_GREEN.g(),
                Palette::LED_GREEN.b(),
                95,
            ))
        } else {
            None
        };

        rack_card(ui, border, |ui| {
            // Drawer Header Row
            ui.horizontal_wrapped(|ui| {
                let toggle_text = if self.show_optional_fx {
                    "▾ OPTIONAL FX & TOOLS"
                } else {
                    "▸ OPTIONAL FX & TOOLS"
                };
                if ui
                    .add(
                        egui::Button::new(
                            RichText::new(toggle_text)
                                .strong()
                                .size(12.0)
                                .color(Palette::TEXT_PRIMARY),
                        )
                        .fill(Palette::BG_SUBCARD)
                        .stroke(Stroke::new(1.0_f32, Palette::BORDER))
                        .corner_radius(CornerRadius::same(6)),
                    )
                    .on_hover_text(if self.show_optional_fx {
                        "Collapse Optional FX & Tools"
                    } else {
                        "Expand Optional FX & Tools (Pedals, Gate, EQ, Delay, Reverb, Tuner, Tab Player)"
                    })
                    .clicked()
                {
                    self.show_optional_fx = !self.show_optional_fx;
                }

                if active_modules > 0 {
                    status_pill_led(
                        ui,
                        &format!("{active_modules} ACTIVE"),
                        Palette::LED_GREEN,
                        Palette::LED_GREEN_BG,
                        true,
                    );
                } else {
                    status_pill_led(ui, "ALL OFF", Palette::LED_OFF, Palette::BG_SUBCARD, false);
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if !self.show_optional_fx {
                        // Collapsed quick-status LED chips (click any chip to jump right in)
                        if status_chip(
                            ui,
                            "Tab Player",
                            Palette::LED_GREEN,
                            self.tab.window_open,
                            false,
                        )
                        .on_hover_text("Open Tab Player")
                        .clicked()
                        {
                            self.open_optional_tab(OptionalTab::TabPlayer);
                        }
                        if status_chip(ui, "Tuner", Palette::LED_GREEN, self.show_tuner, false)
                            .on_hover_text("Open Chromatic Tuner")
                            .clicked()
                        {
                            self.open_optional_tab(OptionalTab::Tuner);
                        }
                        if status_chip(
                            ui,
                            "Reverb",
                            Palette::ACCENT_CYAN,
                            self.reverb.enabled,
                            false,
                        )
                        .on_hover_text("Open Reverb")
                        .clicked()
                        {
                            self.open_optional_tab(OptionalTab::Spatial);
                        }
                        if status_chip(ui, "Delay", Palette::ACCENT_CYAN, self.delay.enabled, false)
                            .on_hover_text("Open Delay")
                            .clicked()
                        {
                            self.open_optional_tab(OptionalTab::Spatial);
                        }
                        if status_chip(ui, "EQ", Palette::ACCENT_VIOLET, self.eq.enabled, false)
                            .on_hover_text("Open 3-Band EQ")
                            .clicked()
                        {
                            self.open_optional_tab(OptionalTab::GateEq);
                        }
                        if status_chip(ui, "Gate", Palette::LED_GREEN, self.gate.enabled, false)
                            .on_hover_text("Open Noise Gate")
                            .clicked()
                        {
                            self.open_optional_tab(OptionalTab::GateEq);
                        }
                        let pedal_lbl = if active_pedals > 0 {
                            format!("Pedals ({active_pedals})")
                        } else {
                            "Pedals".to_string()
                        };
                        if status_chip(ui, &pedal_lbl, Palette::LED_GREEN, active_pedals > 0, false)
                            .on_hover_text("Open Pre-Amp Pedals")
                            .clicked()
                        {
                            self.open_optional_tab(OptionalTab::Pedals);
                        }
                    } else {
                        // Expanded segmented tab bar
                        if status_chip(
                            ui,
                            "All",
                            Palette::ACCENT_AMBER,
                            active_modules > 0,
                            self.optional_tab == OptionalTab::All,
                        )
                        .clicked()
                        {
                            self.optional_tab = OptionalTab::All;
                        }
                        if status_chip(
                            ui,
                            "Tab Player",
                            Palette::LED_GREEN,
                            self.tab.window_open,
                            self.optional_tab == OptionalTab::TabPlayer,
                        )
                        .clicked()
                        {
                            self.optional_tab = OptionalTab::TabPlayer;
                        }
                        if status_chip(
                            ui,
                            "Tuner",
                            Palette::LED_GREEN,
                            self.show_tuner,
                            self.optional_tab == OptionalTab::Tuner,
                        )
                        .clicked()
                        {
                            self.optional_tab = OptionalTab::Tuner;
                        }
                        if status_chip(
                            ui,
                            "Delay & Reverb",
                            Palette::ACCENT_CYAN,
                            self.delay.enabled || self.reverb.enabled,
                            self.optional_tab == OptionalTab::Spatial,
                        )
                        .clicked()
                        {
                            self.optional_tab = OptionalTab::Spatial;
                        }
                        if status_chip(
                            ui,
                            "Gate & EQ",
                            Palette::ACCENT_VIOLET,
                            self.gate.enabled || self.eq.enabled,
                            self.optional_tab == OptionalTab::GateEq,
                        )
                        .clicked()
                        {
                            self.optional_tab = OptionalTab::GateEq;
                        }
                        let pedal_lbl = if active_pedals > 0 {
                            format!("Pedals ({active_pedals})")
                        } else {
                            "Pedals".to_string()
                        };
                        if status_chip(
                            ui,
                            &pedal_lbl,
                            Palette::LED_GREEN,
                            active_pedals > 0,
                            self.optional_tab == OptionalTab::Pedals,
                        )
                        .clicked()
                        {
                            self.optional_tab = OptionalTab::Pedals;
                        }
                    }
                });
            });

            if !self.show_optional_fx {
                return;
            }

            ui.add_space(10.0);
            ui.separator();
            ui.add_space(10.0);

            match self.optional_tab {
                OptionalTab::Pedals => self.render_pedalboard_module(ui),
                OptionalTab::GateEq => self.render_gate_and_eq_module(ui),
                OptionalTab::Spatial => self.render_spatial_effects_module(ui),
                OptionalTab::Tuner => self.render_tuner_module(ui),
                OptionalTab::TabPlayer => self.render_tab_player_module(ui),
                OptionalTab::All => {
                    self.render_pedalboard_module(ui);
                    ui.add_space(10.0);
                    self.render_gate_and_eq_module(ui);
                    ui.add_space(10.0);
                    self.render_spatial_effects_module(ui);
                    ui.add_space(10.0);
                    self.render_tuner_module(ui);
                    ui.add_space(10.0);
                    self.render_tab_player_module(ui);
                }
            }
        });
    }

    fn render_pedalboard_module(&mut self, ui: &mut egui::Ui) {
        let mut action_load_dialog: Option<usize> = None;
        let mut action_clear: Option<usize> = None;
        let mut action_swap: Option<(usize, usize)> = None;
        let mut action_quick_load: Option<(usize, PathBuf)> = None;

        ui.horizontal(|ui| {
            ui.label(section_title("PRE-AMP PEDALS / EFFECTORS (.nam / .namb)"));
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
                Palette::ACCENT_CYAN
            } else if is_loaded && enabled {
                Color32::from_rgba_unmultiplied(
                    Palette::LED_GREEN.r(),
                    Palette::LED_GREEN.g(),
                    Palette::LED_GREEN.b(),
                    120,
                )
            } else {
                Palette::BORDER
            };

            sub_card(
                ui,
                border_color,
                if is_selected { 1.4 } else { 1.0 },
                |ui| {
                    ui.horizontal(|ui| {
                        let slot_label = format!("Slot {}", slot + 1);
                        if ui
                            .selectable_label(
                                is_selected,
                                RichText::new(slot_label).strong().size(12.0),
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
                                    .color(Palette::ACCENT_CYAN),
                            );
                        } else if let Some(ref summary) = self.pedal_summaries[slot] {
                            let name_color = if enabled {
                                Palette::ACCENT_AMBER
                            } else {
                                Palette::TEXT_MUTED
                            };
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&summary.file_name)
                                        .strong()
                                        .size(13.0)
                                        .color(name_color),
                                )
                                .truncate(),
                            )
                            .on_hover_text(&summary.file_name);
                        } else {
                            ui.label(
                                RichText::new("Empty slot")
                                    .italics()
                                    .size(12.0)
                                    .color(Palette::TEXT_MUTED),
                            );
                        }

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let mut slot_on = self.pedals[slot].enabled;
                            let led_col = if is_loaded {
                                Palette::LED_GREEN
                            } else {
                                Palette::TEXT_MUTED
                            };
                            if power_toggle(ui, &mut slot_on, "ON", "BYPASS", led_col) {
                                self.pedals[slot].enabled = slot_on;
                                self.state.set_pedal_enabled(slot, slot_on);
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
                                .add_enabled(!is_loading, egui::Button::new("Load...").small())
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
                        });
                    });

                    if let Some(ref summary) = self.pedal_summaries[slot] {
                        ui.add_space(4.0);
                        let resample_text = if summary.resampled {
                            format!(
                                " · Resampled → {} Hz (+{} smp)",
                                self.active_sample_rate(),
                                summary.resampler_latency_samples
                            )
                        } else {
                            String::new()
                        };
                        ui.label(
                            RichText::new(format!(
                                "{} ({}) · {} Hz{resample_text}",
                                summary.architecture, summary.topology, summary.model_sample_rate
                            ))
                            .size(11.0)
                            .color(Palette::TEXT_MUTED),
                        );

                        ui.add_space(6.0);
                        ui.add_enabled_ui(enabled, |ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 16.0;
                                if rotary_knob(
                                    ui,
                                    &mut self.pedals[slot].level_db,
                                    KnobSpec {
                                        label: "LEVEL",
                                        unit: " dB",
                                        decimals: 1,
                                        signed: true,
                                        range: -24.0..=24.0,
                                        default_value: 0.0,
                                        accent: Palette::LED_GREEN,
                                        bipolar: true,
                                        diameter: 40.0,
                                    },
                                ) {
                                    self.state
                                        .set_pedal_level_db(slot, self.pedals[slot].level_db);
                                }

                                let mut mix_pct = self.pedals[slot].mix * 100.0;
                                if rotary_knob(
                                    ui,
                                    &mut mix_pct,
                                    KnobSpec {
                                        label: "MIX",
                                        unit: " %",
                                        decimals: 0,
                                        signed: false,
                                        range: 0.0..=100.0,
                                        default_value: 100.0,
                                        accent: Palette::LED_GREEN,
                                        bipolar: false,
                                        diameter: 40.0,
                                    },
                                ) {
                                    self.pedals[slot].mix = mix_pct / 100.0;
                                    self.state.set_pedal_mix(slot, self.pedals[slot].mix);
                                }
                            });
                        });
                    }
                },
            );

            if slot + 1 < MAX_PEDAL_SLOTS {
                ui.add_space(6.0);
            }
        }

        // Quick-Select Pedal Folder Browser
        if self.show_pedal_library {
            ui.add_space(8.0);
            sub_card(ui, Palette::BORDER, 1.0, |ui| {
                if let Some(ref folder) = self.pedal_folder {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!(
                                "Library → Slot {} ({} files)",
                                self.selected_pedal_slot + 1,
                                self.pedal_library.len()
                            ))
                            .strong()
                            .size(12.0),
                        );
                        ui.label(
                            RichText::new(folder.display().to_string())
                                .size(11.0)
                                .color(Palette::TEXT_MUTED),
                        );
                    });

                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Filter:").color(Palette::TEXT_SECONDARY));
                        ui.add_sized(
                            [(ui.available_width() - 56.0).max(120.0), 22.0],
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
                            RichText::new("No .nam / .namb files found in the selected folder.")
                                .italics()
                                .size(12.0)
                                .color(Palette::TEXT_MUTED),
                        );
                    } else {
                        egui::ScrollArea::vertical()
                            .id_salt("pedal_library_scroll")
                            .max_height(155.0)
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
                                    let is_current =
                                        active_slot_path.is_some_and(|p| p == &entry.path);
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
                                            .color(Palette::TEXT_MUTED),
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
                        .color(Palette::TEXT_MUTED),
                    );
                }
            });
        }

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

    fn render_gate_and_eq_module(&mut self, ui: &mut egui::Ui) {
        if ui.available_width() >= 580.0 {
            ui.columns(2, |cols| {
                self.render_noise_gate_subcard(&mut cols[0]);
                self.render_eq_subcard(&mut cols[1]);
            });
        } else {
            self.render_noise_gate_subcard(ui);
            ui.add_space(8.0);
            self.render_eq_subcard(ui);
        }
    }

    fn render_noise_gate_subcard(&mut self, ui: &mut egui::Ui) {
        let border = if self.gate.enabled {
            Color32::from_rgba_unmultiplied(
                Palette::LED_GREEN.r(),
                Palette::LED_GREEN.g(),
                Palette::LED_GREEN.b(),
                120,
            )
        } else {
            Palette::BORDER
        };

        sub_card(ui, border, 1.0, |ui| {
            ui.set_min_height(132.0);
            ui.horizontal(|ui| {
                ui.label(section_title("NOISE GATE (PRE-AMP)"));
                if self.gate.enabled {
                    let open = self.state.gate_gain() > 0.5;
                    if open {
                        status_pill_led(
                            ui,
                            "OPEN",
                            Palette::LED_GREEN,
                            Palette::LED_GREEN_BG,
                            true,
                        );
                    } else {
                        status_pill_led(ui, "GATED", Palette::LED_WARN, Palette::LED_WARN_BG, true);
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if power_toggle(ui, &mut self.gate.enabled, "ON", "OFF", Palette::LED_GREEN) {
                        self.state.set_gate_enabled(self.gate.enabled);
                    }
                });
            });

            ui.add_space(10.0);
            ui.add_enabled_ui(self.gate.enabled, |ui| {
                ui.horizontal(|ui| {
                    if rotary_knob(
                        ui,
                        &mut self.gate.threshold_db,
                        KnobSpec {
                            label: "THRESHOLD",
                            unit: " dB",
                            decimals: 1,
                            signed: false,
                            range: -80.0..=-10.0,
                            default_value: -50.0,
                            accent: Palette::LED_GREEN,
                            bipolar: false,
                            diameter: 52.0,
                        },
                    ) {
                        self.state.set_gate_threshold_db(self.gate.threshold_db);
                    }

                    ui.add_space(12.0);
                    ui.vertical(|ui| {
                        ui.add_space(14.0);
                        ui.label(
                            RichText::new("Silences pickup hum between notes.")
                                .size(11.5)
                                .color(Palette::TEXT_MUTED),
                        );
                        ui.add_space(6.0);
                        if ui.small_button("Reset (-50 dB)").clicked() {
                            self.gate.threshold_db = -50.0;
                            self.state.set_gate_threshold_db(-50.0);
                        }
                    });
                });
            });
        });
    }

    fn render_eq_subcard(&mut self, ui: &mut egui::Ui) {
        let border = if self.eq.enabled {
            Color32::from_rgba_unmultiplied(
                Palette::ACCENT_VIOLET.r(),
                Palette::ACCENT_VIOLET.g(),
                Palette::ACCENT_VIOLET.b(),
                130,
            )
        } else {
            Palette::BORDER
        };

        sub_card(ui, border, 1.0, |ui| {
            ui.set_min_height(132.0);
            ui.horizontal(|ui| {
                ui.label(section_title("3-BAND TONE STACK EQ"));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if power_toggle(
                        ui,
                        &mut self.eq.enabled,
                        "ON",
                        "OFF",
                        Palette::ACCENT_VIOLET,
                    ) {
                        self.state.set_eq_enabled(self.eq.enabled);
                    }
                    if ui.small_button("Flat").clicked() {
                        self.eq.bass_db = 0.0;
                        self.eq.mid_db = 0.0;
                        self.eq.treble_db = 0.0;
                        self.state.set_eq_bass_db(0.0);
                        self.state.set_eq_mid_db(0.0);
                        self.state.set_eq_treble_db(0.0);
                    }
                });
            });

            ui.add_space(10.0);
            ui.add_enabled_ui(self.eq.enabled, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 12.0;

                    if rotary_knob(
                        ui,
                        &mut self.eq.bass_db,
                        KnobSpec {
                            label: "BASS 120Hz",
                            unit: " dB",
                            decimals: 1,
                            signed: true,
                            range: -12.0..=12.0,
                            default_value: 0.0,
                            accent: Palette::ACCENT_VIOLET,
                            bipolar: true,
                            diameter: 50.0,
                        },
                    ) {
                        self.state.set_eq_bass_db(self.eq.bass_db);
                    }

                    if rotary_knob(
                        ui,
                        &mut self.eq.mid_db,
                        KnobSpec {
                            label: "MID 800Hz",
                            unit: " dB",
                            decimals: 1,
                            signed: true,
                            range: -12.0..=12.0,
                            default_value: 0.0,
                            accent: Palette::ACCENT_VIOLET,
                            bipolar: true,
                            diameter: 50.0,
                        },
                    ) {
                        self.state.set_eq_mid_db(self.eq.mid_db);
                    }

                    if rotary_knob(
                        ui,
                        &mut self.eq.treble_db,
                        KnobSpec {
                            label: "TREBLE 3.2k",
                            unit: " dB",
                            decimals: 1,
                            signed: true,
                            range: -12.0..=12.0,
                            default_value: 0.0,
                            accent: Palette::ACCENT_VIOLET,
                            bipolar: true,
                            diameter: 50.0,
                        },
                    ) {
                        self.state.set_eq_treble_db(self.eq.treble_db);
                    }
                });
            });
        });
    }

    fn render_spatial_effects_module(&mut self, ui: &mut egui::Ui) {
        if ui.available_width() >= 580.0 {
            ui.columns(2, |cols| {
                self.render_delay_subcard(&mut cols[0]);
                self.render_reverb_subcard(&mut cols[1]);
            });
        } else {
            self.render_delay_subcard(ui);
            ui.add_space(8.0);
            self.render_reverb_subcard(ui);
        }
    }

    fn render_delay_subcard(&mut self, ui: &mut egui::Ui) {
        let border = if self.delay.enabled {
            Color32::from_rgba_unmultiplied(
                Palette::ACCENT_CYAN.r(),
                Palette::ACCENT_CYAN.g(),
                Palette::ACCENT_CYAN.b(),
                130,
            )
        } else {
            Palette::BORDER
        };

        sub_card(ui, border, 1.0, |ui| {
            ui.set_min_height(132.0);
            ui.horizontal(|ui| {
                ui.label(section_title("DELAY (POST-CAB)"));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if power_toggle(
                        ui,
                        &mut self.delay.enabled,
                        "ON",
                        "OFF",
                        Palette::ACCENT_CYAN,
                    ) {
                        self.state.set_delay_enabled(self.delay.enabled);
                    }
                });
            });

            ui.add_space(10.0);
            ui.add_enabled_ui(self.delay.enabled, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 12.0;

                    if rotary_knob(
                        ui,
                        &mut self.delay.time_ms,
                        KnobSpec {
                            label: "TIME",
                            unit: " ms",
                            decimals: 0,
                            signed: false,
                            range: 20.0..=1000.0,
                            default_value: 350.0,
                            accent: Palette::ACCENT_CYAN,
                            bipolar: false,
                            diameter: 50.0,
                        },
                    ) {
                        self.state.set_delay_time_ms(self.delay.time_ms);
                    }

                    let mut fb_pct = self.delay.feedback * 100.0;
                    if rotary_knob(
                        ui,
                        &mut fb_pct,
                        KnobSpec {
                            label: "FEEDBACK",
                            unit: " %",
                            decimals: 0,
                            signed: false,
                            range: 0.0..=85.0,
                            default_value: 35.0,
                            accent: Palette::ACCENT_CYAN,
                            bipolar: false,
                            diameter: 50.0,
                        },
                    ) {
                        self.delay.feedback = fb_pct / 100.0;
                        self.state.set_delay_feedback(self.delay.feedback);
                    }

                    let mut mix_pct = self.delay.mix * 100.0;
                    if rotary_knob(
                        ui,
                        &mut mix_pct,
                        KnobSpec {
                            label: "MIX",
                            unit: " %",
                            decimals: 0,
                            signed: false,
                            range: 0.0..=100.0,
                            default_value: 25.0,
                            accent: Palette::ACCENT_CYAN,
                            bipolar: false,
                            diameter: 50.0,
                        },
                    ) {
                        self.delay.mix = mix_pct / 100.0;
                        self.state.set_delay_mix(self.delay.mix);
                    }
                });
            });
        });
    }

    fn render_reverb_subcard(&mut self, ui: &mut egui::Ui) {
        let border = if self.reverb.enabled {
            Color32::from_rgba_unmultiplied(
                Palette::ACCENT_CYAN.r(),
                Palette::ACCENT_CYAN.g(),
                Palette::ACCENT_CYAN.b(),
                130,
            )
        } else {
            Palette::BORDER
        };

        sub_card(ui, border, 1.0, |ui| {
            ui.set_min_height(132.0);
            ui.horizontal(|ui| {
                ui.label(section_title("REVERB (FREEVERB)"));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if power_toggle(
                        ui,
                        &mut self.reverb.enabled,
                        "ON",
                        "OFF",
                        Palette::ACCENT_CYAN,
                    ) {
                        self.state.set_reverb_enabled(self.reverb.enabled);
                    }
                });
            });

            ui.add_space(10.0);
            ui.add_enabled_ui(self.reverb.enabled, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 12.0;

                    let mut size_pct = self.reverb.room_size * 100.0;
                    if rotary_knob(
                        ui,
                        &mut size_pct,
                        KnobSpec {
                            label: "ROOM SIZE",
                            unit: " %",
                            decimals: 0,
                            signed: false,
                            range: 0.0..=100.0,
                            default_value: 50.0,
                            accent: Palette::ACCENT_CYAN,
                            bipolar: false,
                            diameter: 50.0,
                        },
                    ) {
                        self.reverb.room_size = size_pct / 100.0;
                        self.state.set_reverb_room_size(self.reverb.room_size);
                    }

                    let mut damp_pct = self.reverb.damping * 100.0;
                    if rotary_knob(
                        ui,
                        &mut damp_pct,
                        KnobSpec {
                            label: "DAMPING",
                            unit: " %",
                            decimals: 0,
                            signed: false,
                            range: 0.0..=100.0,
                            default_value: 50.0,
                            accent: Palette::ACCENT_CYAN,
                            bipolar: false,
                            diameter: 50.0,
                        },
                    ) {
                        self.reverb.damping = damp_pct / 100.0;
                        self.state.set_reverb_damping(self.reverb.damping);
                    }

                    let mut mix_pct = self.reverb.mix * 100.0;
                    if rotary_knob(
                        ui,
                        &mut mix_pct,
                        KnobSpec {
                            label: "MIX",
                            unit: " %",
                            decimals: 0,
                            signed: false,
                            range: 0.0..=100.0,
                            default_value: 20.0,
                            accent: Palette::ACCENT_CYAN,
                            bipolar: false,
                            diameter: 50.0,
                        },
                    ) {
                        self.reverb.mix = mix_pct / 100.0;
                        self.state.set_reverb_mix(self.reverb.mix);
                    }
                });
            });
        });
    }

    fn render_tuner_module(&mut self, ui: &mut egui::Ui) {
        let border = if self.show_tuner {
            Color32::from_rgba_unmultiplied(
                Palette::LED_GREEN.r(),
                Palette::LED_GREEN.g(),
                Palette::LED_GREEN.b(),
                120,
            )
        } else {
            Palette::BORDER
        };

        sub_card(ui, border, 1.0, |ui| {
            ui.horizontal(|ui| {
                ui.label(section_title("CHROMATIC TUNER (A4 = 440 Hz)"));
                if self.tuner_view == TunerView::Needle {
                    ui.label(
                        RichText::new("E2 · A2 · D3 · G3 · B3 · E4")
                            .size(11.0)
                            .color(Palette::TEXT_MUTED)
                            .monospace(),
                    );
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if power_toggle(ui, &mut self.show_tuner, "ON", "OFF", Palette::LED_GREEN) {
                        self.state.set_tuner_enabled(self.show_tuner);
                        if !self.show_tuner {
                            self.clear_tuner();
                        }
                    }
                    let mut view = self.tuner_view;
                    ui.selectable_value(&mut view, TunerView::Fretboard, "Fretboard")
                        .on_hover_text("Show the note or chord you play on a fretboard");
                    ui.selectable_value(&mut view, TunerView::Needle, "Needle")
                        .on_hover_text("Tune one string at a time");
                    self.set_tuner_view(view);
                });
            });

            ui.add_space(8.0);

            if !self.show_tuner {
                ui.label(
                    RichText::new(
                        "Tuner is off. Enable ON to detect pitch from your guitar input.",
                    )
                    .italics()
                    .size(12.0)
                    .color(Palette::TEXT_MUTED),
                );
                return;
            }

            if self.tuner_view == TunerView::Fretboard {
                self.render_tuner_fretboard(ui);
                return;
            }

            let (note_str, hz_str, cents_val, in_tune) = match self.tuner_reading {
                Some(r) => (
                    format!("{}{}", r.note_name, r.octave),
                    format!("{:.1} Hz", r.frequency_hz),
                    Some(r.cents),
                    r.cents.abs() <= 3.5,
                ),
                None => (
                    "--".to_string(),
                    "Play a single string...".to_string(),
                    None,
                    false,
                ),
            };

            ui.horizontal(|ui| {
                let note_color = if in_tune {
                    Palette::LED_GREEN
                } else if cents_val.is_some() {
                    Palette::ACCENT_AMBER
                } else {
                    Palette::TEXT_MUTED
                };

                egui::Frame::new()
                    .fill(Palette::BG_WELL)
                    .stroke(Stroke::new(
                        1.0_f32,
                        if in_tune {
                            Palette::LED_GREEN
                        } else {
                            Palette::BORDER
                        },
                    ))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::symmetric(12, 6))
                    .show(ui, |ui| {
                        ui.add_sized(
                            [68.0, 38.0],
                            egui::Label::new(
                                RichText::new(note_str)
                                    .strong()
                                    .size(30.0)
                                    .color(note_color),
                            ),
                        );
                    });

                ui.add_space(8.0);

                ui.vertical(|ui| {
                    let bar_w = ui.available_width().max(180.0);
                    let (rect, _) = ui.allocate_exact_size(Vec2::new(bar_w, 26.0), Sense::hover());
                    let p = ui.painter();
                    p.rect_filled(rect, CornerRadius::same(5), Palette::BG_WELL);
                    p.rect_stroke(
                        rect,
                        CornerRadius::same(5),
                        Stroke::new(1.0_f32, Palette::BORDER),
                        egui::StrokeKind::Inside,
                    );

                    let center_x = rect.center().x;

                    // Subtle tick marks (-50, -25, 0, +25, +50)
                    for tick in [-0.5_f32, 0.0, 0.5] {
                        let tx = center_x + tick * (rect.width() * 0.5 - 6.0);
                        p.line_segment(
                            [
                                Pos2::new(tx, rect.min.y + 3.0),
                                Pos2::new(tx, rect.max.y - 3.0),
                            ],
                            Stroke::new(
                                if tick == 0.0 { 1.5_f32 } else { 1.0_f32 },
                                if tick == 0.0 {
                                    Palette::TEXT_SECONDARY
                                } else {
                                    Palette::BORDER
                                },
                            ),
                        );
                    }

                    // Green center in-tune target band (±3.5 cents)
                    let band_half = (3.5 / 50.0) * (rect.width() * 0.5);
                    let target_rect = Rect::from_min_max(
                        Pos2::new(center_x - band_half, rect.min.y + 2.0),
                        Pos2::new(center_x + band_half, rect.max.y - 2.0),
                    );
                    p.rect_filled(
                        target_rect,
                        CornerRadius::same(2),
                        Color32::from_rgba_unmultiplied(
                            56,
                            214,
                            124,
                            if in_tune { 105 } else { 42 },
                        ),
                    );

                    // Moving glowing needle
                    if let Some(cents) = cents_val {
                        let norm = (cents / 50.0).clamp(-1.0, 1.0);
                        let needle_x = center_x + norm * (rect.width() * 0.5 - 6.0);
                        let needle_color = if in_tune {
                            Palette::LED_GREEN
                        } else if cents.abs() <= 15.0 {
                            Palette::LED_WARN
                        } else {
                            Palette::LED_RED
                        };
                        p.line_segment(
                            [
                                Pos2::new(needle_x, rect.min.y + 2.0),
                                Pos2::new(needle_x, rect.max.y - 2.0),
                            ],
                            Stroke::new(3.5_f32, needle_color),
                        );
                    }

                    ui.add_space(3.0);
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(hz_str)
                                .monospace()
                                .size(11.5)
                                .color(Palette::TEXT_SECONDARY),
                        );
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
                                    .strong()
                                    .size(11.5)
                                    .color(note_color),
                            );
                        }
                    });
                });
            });
        });
    }

    fn render_about_modal(&mut self, ctx: &egui::Context) {
        if !self.show_about {
            return;
        }

        let mut open = self.show_about;
        egui::Window::new(format!("About {APP_NAME} & License"))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(580.0)
            .default_height(460.0)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("{APP_NAME} v{APP_VERSION}"))
                            .strong()
                            .size(18.0)
                            .color(Palette::TEXT_PRIMARY),
                    );
                    egui::Frame::new()
                        .fill(Palette::BG_SUBCARD)
                        .stroke(Stroke::new(1.0_f32, Palette::BORDER))
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin::symmetric(8, 2))
                        .show(ui, |ui| {
                            ui.label(
                                RichText::new(APP_LICENSE_ID)
                                    .strong()
                                    .size(11.5)
                                    .color(Palette::ACCENT_AMBER),
                            );
                        });
                });
                ui.label(
                    RichText::new(APP_DESCRIPTION)
                        .size(12.0)
                        .color(Palette::TEXT_SECONDARY),
                );
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("Source Code:")
                            .size(12.0)
                            .color(Palette::TEXT_MUTED),
                    );
                    ui.hyperlink(APP_REPOSITORY);
                });

                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let overview_btn = if !self.about_show_full_license {
                        accent_button(
                            "Overview & Notices",
                            Palette::BG_CONTROL_ACTIVE,
                            Color32::WHITE,
                        )
                    } else {
                        egui::Button::new(RichText::new("Overview & Notices").size(12.0))
                    };
                    if ui.add(overview_btn).clicked() {
                        self.about_show_full_license = false;
                    }

                    let full_btn = if self.about_show_full_license {
                        accent_button(
                            "GNU GPL v3.0 Full Text",
                            Palette::BG_CONTROL_ACTIVE,
                            Color32::WHITE,
                        )
                    } else {
                        egui::Button::new(RichText::new("GNU GPL v3.0 Full Text").size(12.0))
                    };
                    if ui.add(full_btn).clicked() {
                        self.about_show_full_license = true;
                    }
                });
                ui.separator();

                if !self.about_show_full_license {
                    egui::ScrollArea::vertical()
                        .id_salt("about_overview_scroll")
                        .auto_shrink([false, false])
                        .max_height(310.0)
                        .show(ui, |ui| {
                            sub_card(ui, Palette::BORDER, 1.0, |ui| {
                                ui.label(section_title("LICENSE & WARRANTY"));
                                ui.add_space(4.0);
                                ui.label(
                                    RichText::new(LICENSE_NOTICE)
                                        .size(12.0)
                                        .color(Palette::TEXT_PRIMARY),
                                );
                            });

                            ui.add_space(8.0);

                            sub_card(ui, Palette::BORDER, 1.0, |ui| {
                                ui.label(section_title("THIRD-PARTY NOTICES & TRADEMARKS"));
                                ui.add_space(4.0);
                                ui.label(
                                    RichText::new(THIRD_PARTY_NOTICES)
                                        .size(11.5)
                                        .color(Palette::TEXT_SECONDARY),
                                );
                            });

                            ui.add_space(6.0);
                            ui.label(
                                RichText::new(
                                    "Tip: Run `amp-rs.exe --license` from a terminal to print the full license text.",
                                )
                                .size(11.0)
                                .color(Palette::TEXT_MUTED),
                            );
                        });
                } else {
                    egui::ScrollArea::vertical()
                        .id_salt("about_gpl_full_scroll")
                        .auto_shrink([false, false])
                        .max_height(310.0)
                        .show(ui, |ui| {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(GPL_V3_TEXT)
                                        .monospace()
                                        .size(11.0)
                                        .color(Palette::TEXT_SECONDARY),
                                )
                                .wrap(),
                            );
                        });
                }

                ui.add_space(6.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Close").clicked() {
                        self.show_about = false;
                    }
                });
            });

        if !open {
            self.show_about = false;
        }
    }

    fn render_youtube_practice_panel(&mut self, ui: &mut egui::Ui) {
        let lifecycle = self.youtube_state.lifecycle;
        let (pill_fg, pill_bg) = match lifecycle {
            PlayerLifecycleState::Playing => (Palette::LED_GREEN, Palette::LED_GREEN_BG),
            PlayerLifecycleState::Buffering => (Palette::ACCENT_CYAN, Palette::BG_SUBCARD),
            PlayerLifecycleState::Paused | PlayerLifecycleState::Cued => {
                (Palette::ACCENT_AMBER, Palette::BG_SUBCARD)
            }
            PlayerLifecycleState::Error => (Palette::LED_RED, Palette::LED_RED_BG),
            PlayerLifecycleState::Closed
            | PlayerLifecycleState::Unstarted
            | PlayerLifecycleState::Ended => (Palette::TEXT_MUTED, Palette::BG_SUBCARD),
        };

        let card_accent = if lifecycle == PlayerLifecycleState::Playing {
            Some(Palette::LED_GREEN)
        } else {
            None
        };
        rack_card(ui, card_accent, |ui| {
            // Header Row: Title, Status Pill, Window Controls
            ui.horizontal(|ui| {
                ui.label(section_title("YOUTUBE PRACTICE SESSION"));
                ui.add_space(6.0);
                status_pill_led(
                    ui,
                    lifecycle.label(),
                    pill_fg,
                    pill_bg,
                    lifecycle == PlayerLifecycleState::Playing
                        || lifecycle == PlayerLifecycleState::Buffering,
                );

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if self.youtube_state.window_open {
                        if ui
                            .button("Close Player")
                            .on_hover_text("Pause playback and hide the YouTube player window")
                            .clicked()
                        {
                            self.youtube_close_window();
                        }
                        if ui
                            .button("Focus Player")
                            .on_hover_text("Bring the visible YouTube player window to front")
                            .clicked()
                        {
                            self.youtube_open_or_focus_window();
                        }
                    } else if ui
                        .add(accent_button(
                            "Open Player Window",
                            Palette::BG_CONTROL_ACTIVE,
                            Color32::WHITE,
                        ))
                        .on_hover_text(
                            "Open the official YouTube IFrame Player in a separate visible window",
                        )
                        .clicked()
                    {
                        self.youtube_open_or_focus_window();
                    }
                });
            });

            ui.add_space(6.0);

            // URL / Video ID Input Row
            ui.horizontal(|ui| {
                let input_w = (ui.available_width() - 175.0).max(160.0);
                let resp = ui.add_sized(
                    [input_w, 24.0],
                    egui::TextEdit::singleline(&mut self.youtube_url_input).hint_text(
                        "YouTube URL or Video ID (youtube.com/watch?v=..., youtu.be/...)",
                    ),
                );
                let enter_pressed =
                    resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));

                if enter_pressed
                    || ui
                        .add(accent_button(
                            "Load & Play",
                            Palette::LED_GREEN_BG,
                            Color32::WHITE,
                        ))
                        .clicked()
                {
                    self.youtube_load_from_input();
                }

                let has_video = self.youtube_state.video_id.is_some();
                let is_bookmarked = self.youtube_is_current_bookmarked();
                let star_label = if is_bookmarked {
                    "★ Saved"
                } else {
                    "☆ Save"
                };
                if ui
                    .add_enabled(has_video, egui::Button::new(star_label))
                    .on_hover_text("Bookmark this video URL locally (no media data is stored)")
                    .clicked()
                {
                    self.youtube_toggle_current_bookmark();
                }
            });

            // Error notice (if any)
            if let Some(ref err_msg) = self.youtube_state.last_error {
                ui.add_space(6.0);
                egui::Frame::new()
                    .fill(Palette::LED_RED_BG)
                    .stroke(Stroke::new(1.0_f32, Palette::LED_RED))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::symmetric(8, 5))
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new(format!("⚠ {err_msg}"))
                                .size(11.5)
                                .color(Color32::from_rgb(255, 200, 200)),
                        );
                    });
            }

            ui.add_space(8.0);

            // Transport, Seek, Speed & A-B Loop controls
            let controls_enabled =
                self.youtube_state.window_open && self.youtube_state.video_id.is_some();
            sub_card(ui, Palette::BORDER, 1.0, |ui| {
                // Now Playing title
                let now_playing = match (
                    self.youtube_state.video_title.as_deref(),
                    self.youtube_state.video_id.as_deref(),
                ) {
                    (Some(title), Some(id)) if !title.trim().is_empty() => {
                        format!("{title}  ({id})")
                    }
                    (_, Some(id)) => format!("Video ID: {id}"),
                    _ => "No video loaded — paste a YouTube URL above to begin.".to_string(),
                };
                ui.label(RichText::new(now_playing).size(12.0).strong().color(
                    if self.youtube_state.video_id.is_some() {
                        Palette::TEXT_PRIMARY
                    } else {
                        Palette::TEXT_MUTED
                    },
                ));

                ui.add_space(6.0);

                // Seek bar
                let duration = self.youtube_state.duration_secs.max(0.0);
                let mut display_time = if self.youtube_seek_dragging {
                    self.youtube_seek_preview
                } else {
                    self.youtube_state.current_time_secs
                };
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format_timestamp(display_time))
                            .monospace()
                            .size(11.5)
                            .color(Palette::TEXT_SECONDARY),
                    );

                    let slider_w = (ui.available_width() - 60.0).max(120.0);
                    let max_val = if duration > 0.0 { duration } else { 1.0 };
                    ui.scope(|ui| {
                        ui.spacing_mut().slider_width = slider_w;
                        let resp = ui.add_enabled(
                            controls_enabled && duration > 0.0,
                            egui::Slider::new(&mut display_time, 0.0..=max_val).show_value(false),
                        );
                        if resp.dragged() {
                            self.youtube_seek_dragging = true;
                            self.youtube_seek_preview = display_time;
                        } else if resp.drag_stopped() {
                            self.youtube_seek_dragging = false;
                            self.youtube_dispatch(PracticeTransportCommand::SeekTo(display_time));
                        } else if resp.changed() {
                            self.youtube_dispatch(PracticeTransportCommand::SeekTo(display_time));
                        }
                    });

                    ui.label(
                        RichText::new(format_timestamp(duration))
                            .monospace()
                            .size(11.5)
                            .color(Palette::TEXT_MUTED),
                    );
                });

                ui.add_space(6.0);

                // Transport + Volume row
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add_enabled(controls_enabled, egui::Button::new("|<<"))
                        .on_hover_text("Restart from beginning (or Loop Point A if enabled)")
                        .clicked()
                    {
                        self.youtube_dispatch(PracticeTransportCommand::Restart);
                    }
                    if ui
                        .add_enabled(controls_enabled, egui::Button::new("-5s"))
                        .clicked()
                    {
                        let target = (self.youtube_state.current_time_secs - 5.0).max(0.0);
                        self.youtube_dispatch(PracticeTransportCommand::SeekTo(target));
                    }

                    let play_label = if lifecycle.is_playing() {
                        "⏸ Pause"
                    } else {
                        "▶ Play"
                    };
                    if ui
                        .add_enabled(
                            controls_enabled,
                            accent_button(
                                play_label,
                                if lifecycle.is_playing() {
                                    Palette::ACCENT_AMBER
                                } else {
                                    Palette::LED_GREEN_BG
                                },
                                Color32::WHITE,
                            ),
                        )
                        .clicked()
                    {
                        self.youtube_dispatch(PracticeTransportCommand::TogglePlayPause);
                    }

                    if ui
                        .add_enabled(controls_enabled, egui::Button::new("+5s"))
                        .clicked()
                    {
                        let target = (self.youtube_state.current_time_secs + 5.0)
                            .min(duration.max(self.youtube_state.current_time_secs + 5.0));
                        self.youtube_dispatch(PracticeTransportCommand::SeekTo(target));
                    }

                    ui.separator();

                    // Mute & Volume
                    let mute_label = if self.youtube_state.muted {
                        "🔇 Muted"
                    } else {
                        "🔊 Vol"
                    };
                    if ui
                        .add_enabled(controls_enabled, egui::Button::new(mute_label))
                        .clicked()
                    {
                        self.youtube_dispatch(PracticeTransportCommand::SetMuted(
                            !self.youtube_state.muted,
                        ));
                    }

                    let mut vol = self.youtube_state.volume as i32;
                    ui.scope(|ui| {
                        ui.spacing_mut().slider_width = 90.0;
                        if ui
                            .add_enabled(
                                controls_enabled,
                                egui::Slider::new(&mut vol, 0..=100).suffix("%"),
                            )
                            .changed()
                        {
                            self.youtube_dispatch(PracticeTransportCommand::SetVolume(
                                vol.clamp(0, 100) as u8,
                            ));
                        }
                    });
                });

                ui.add_space(6.0);
                ui.separator();
                ui.add_space(6.0);

                // Practice Support: Playback Speed & A-B Loop
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new("SPEED")
                            .strong()
                            .size(10.5)
                            .color(Palette::TEXT_MUTED),
                    );
                    for &rate in PLAYBACK_RATE_PRESETS {
                        let selected = (self.youtube_state.playback_rate - rate).abs() < 0.02;
                        let label = format!("{rate:.2}x")
                            .trim_end_matches('0')
                            .trim_end_matches('.')
                            .to_string();
                        let label = if label.ends_with('x') {
                            label
                        } else {
                            format!("{label}x")
                        };
                        let btn = if selected {
                            accent_button(&label, Palette::BG_CONTROL_ACTIVE, Color32::WHITE)
                        } else {
                            egui::Button::new(RichText::new(&label).size(11.5))
                        };
                        if ui.add_enabled(controls_enabled, btn).clicked() {
                            self.youtube_dispatch(PracticeTransportCommand::SetPlaybackRate(rate));
                        }
                    }
                });

                ui.add_space(6.0);

                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new("A-B LOOP")
                            .strong()
                            .size(10.5)
                            .color(Palette::TEXT_MUTED),
                    );
                    if ui
                        .add_enabled(controls_enabled, egui::Button::new("Set A"))
                        .on_hover_text("Set loop start point A to current playback position")
                        .clicked()
                    {
                        self.youtube_state
                            .ab_loop
                            .set_a(self.youtube_state.current_time_secs);
                    }
                    if ui
                        .add_enabled(controls_enabled, egui::Button::new("Set B"))
                        .on_hover_text("Set loop end point B to current playback position")
                        .clicked()
                    {
                        self.youtube_state
                            .ab_loop
                            .set_b(self.youtube_state.current_time_secs);
                    }

                    let ab_valid = self.youtube_state.ab_loop.is_valid();
                    let loop_on = self.youtube_state.ab_loop.enabled && ab_valid;
                    let loop_btn = if loop_on {
                        accent_button("Loop: ON", Palette::LED_GREEN_BG, Color32::WHITE)
                    } else {
                        egui::Button::new(RichText::new("Loop: OFF").size(11.5))
                    };
                    if ui
                        .add_enabled(controls_enabled && ab_valid, loop_btn)
                        .clicked()
                    {
                        self.youtube_state.ab_loop.enabled = !self.youtube_state.ab_loop.enabled;
                    }

                    if ui
                        .add_enabled(
                            self.youtube_state.ab_loop.point_a.is_some()
                                || self.youtube_state.ab_loop.point_b.is_some(),
                            egui::Button::new("Clear"),
                        )
                        .clicked()
                    {
                        self.youtube_state.ab_loop.clear();
                    }

                    let a_str = self
                        .youtube_state
                        .ab_loop
                        .point_a
                        .map(format_timestamp)
                        .unwrap_or_else(|| "--:--".to_string());
                    let b_str = self
                        .youtube_state
                        .ab_loop
                        .point_b
                        .map(format_timestamp)
                        .unwrap_or_else(|| "--:--".to_string());
                    ui.label(
                        RichText::new(format!("[ {a_str} → {b_str} ]"))
                            .monospace()
                            .size(11.5)
                            .color(if loop_on {
                                Palette::LED_GREEN
                            } else {
                                Palette::TEXT_MUTED
                            }),
                    );
                });
            });

            // Bookmarks & Recent History
            if !self.youtube_history.is_empty() || !self.youtube_bookmarks.is_empty() {
                ui.add_space(6.0);
                sub_card(ui, Palette::BORDER, 1.0, |ui| {
                    ui.horizontal(|ui| {
                        let recent_label = format!("Recent ({})", self.youtube_history.len());
                        let bm_label = format!("Bookmarks ({})", self.youtube_bookmarks.len());

                        if ui
                            .selectable_label(!self.youtube_show_bookmarks, recent_label)
                            .clicked()
                        {
                            self.youtube_show_bookmarks = false;
                        }
                        if ui
                            .selectable_label(self.youtube_show_bookmarks, bm_label)
                            .clicked()
                        {
                            self.youtube_show_bookmarks = true;
                        }
                    });

                    ui.add_space(4.0);

                    let mut load_request: Option<(String, Option<String>)> = None;
                    let mut remove_idx: Option<usize> = None;

                    egui::ScrollArea::vertical()
                        .id_salt("youtube_entries_scroll")
                        .max_height(96.0)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            let entries = if self.youtube_show_bookmarks {
                                &self.youtube_bookmarks
                            } else {
                                &self.youtube_history
                            };
                            if entries.is_empty() {
                                ui.label(
                                    RichText::new("No saved items yet.")
                                        .size(11.0)
                                        .color(Palette::TEXT_MUTED),
                                );
                            }
                            for (idx, entry) in entries.iter().enumerate() {
                                ui.horizontal(|ui| {
                                    let is_current = self.youtube_state.video_id.as_deref()
                                        == Some(entry.video_id.as_str());
                                    let text = RichText::new(entry.display_label())
                                        .size(11.5)
                                        .color(if is_current {
                                            Palette::ACCENT_AMBER
                                        } else {
                                            Palette::TEXT_PRIMARY
                                        });
                                    if ui
                                        .add(egui::Button::new(text).frame(false))
                                        .on_hover_text(&entry.url)
                                        .clicked()
                                    {
                                        load_request =
                                            Some((entry.video_id.clone(), entry.title.clone()));
                                    }
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if ui
                                                .small_button("×")
                                                .on_hover_text("Remove entry")
                                                .clicked()
                                            {
                                                remove_idx = Some(idx);
                                            }
                                        },
                                    );
                                });
                            }
                        });

                    if let Some(idx) = remove_idx {
                        if self.youtube_show_bookmarks {
                            if idx < self.youtube_bookmarks.len() {
                                self.youtube_bookmarks.remove(idx);
                            }
                        } else if idx < self.youtube_history.len() {
                            self.youtube_history.remove(idx);
                        }
                    }
                    if let Some((vid, title)) = load_request {
                        self.youtube_load_video_id(vid, title, true);
                    }
                });
            }

            // Audio Coexistence Guidance (OS-level WASAPI mixing vs Exclusive ASIO)
            ui.add_space(6.0);
            let is_asio_out = self.asio_config.output_mode == OutputMode::Asio;
            let guide_text = if is_asio_out {
                "Audio Tip: YouTube audio outputs via Windows standard audio (WASAPI) and is never captured by Amp-rs. If your ASIO driver is exclusive and mutes YouTube, switch Audio I/O → Output Mode to WASAPI (or use a multi-client ASIO driver such as Yamaha Steinberg USB ASIO)."
            } else {
                "Audio Mode: WASAPI output active — Amp-rs guitar audio and YouTube audio mix naturally via Windows audio with zero impact on DSP latency."
            };
            ui.label(RichText::new(guide_text).size(10.5).color(if is_asio_out {
                Palette::ACCENT_AMBER
            } else {
                Palette::TEXT_MUTED
            }));
        });
    }

    fn render_recorder_panel(&mut self, ui: &mut egui::Ui) {
        let rec_state = self.state.recording_state();
        let is_playing = self.state.playback_playing();
        let border_accent = match rec_state {
            RecordingState::Recording => Some(Palette::LED_RED),
            RecordingState::CountIn => Some(Palette::LED_WARN),
            RecordingState::Idle if is_playing => Some(Palette::ACCENT_CYAN),
            RecordingState::Idle => Some(Palette::BORDER_STRONG),
        };

        rack_card(ui, border_accent, |ui| {
            // Header Row
            ui.horizontal(|ui| {
                ui.label(section_title("RECORDER & METRONOME"));
                ui.add_space(6.0);

                match rec_state {
                    RecordingState::Recording => {
                        status_pill_led(
                            ui,
                            "RECORDING",
                            Palette::LED_RED,
                            Palette::LED_RED_BG,
                            true,
                        );
                    }
                    RecordingState::CountIn => {
                        let rem = self.state.count_in_beats_remaining();
                        status_pill_led(
                            ui,
                            &format!("COUNT-IN ({rem})"),
                            Palette::LED_WARN,
                            Palette::LED_WARN_BG,
                            true,
                        );
                    }
                    RecordingState::Idle if is_playing => {
                        status_pill_led(
                            ui,
                            "PLAYING",
                            Palette::ACCENT_CYAN,
                            Palette::ACCENT_CYAN_DIM,
                            true,
                        );
                    }
                    RecordingState::Idle => {
                        status_pill_led(
                            ui,
                            "IDLE",
                            Palette::TEXT_MUTED,
                            Palette::BG_SUBCARD,
                            false,
                        );
                    }
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("Hide").clicked() {
                        self.show_recorder_panel = false;
                    }
                    if ui
                        .small_button("Recordings Folder")
                        .on_hover_text("Open default folder where guitar .wav takes are saved")
                        .clicked()
                    {
                        self.recorder_open_recordings_folder();
                    }
                });
            });

            ui.add_space(8.0);

            // --- Sub-card 1: Sample-Accurate Metronome ---
            sub_card(
                ui,
                if self.metronome_enabled || rec_state == RecordingState::CountIn {
                    Palette::ACCENT_AMBER_DIM
                } else {
                    Palette::BORDER
                },
                1.0,
                |ui| {
                    ui.horizontal_wrapped(|ui| {
                        let mut metro_on = self.metronome_enabled;
                        if power_toggle(
                            ui,
                            &mut metro_on,
                            "METRO ON",
                            "METRO OFF",
                            Palette::ACCENT_AMBER,
                        ) {
                            self.metronome_enabled = metro_on;
                            self.state.set_metronome_enabled(metro_on);
                        }

                        // Visual Beat LEDs (1..=beats_per_bar)
                        let flash_active = self
                            .metronome_beat_flash_at
                            .is_some_and(|t| Instant::now().duration_since(t) < Duration::from_millis(140))
                            && (self.metronome_enabled || rec_state != RecordingState::Idle);
                        let beats = self.metronome_time_sig.sanitized().beats_per_bar as u32;
                        ui.add_space(4.0);
                        for b in 1..=beats {
                            let lit = flash_active && self.metronome_current_beat == b;
                            let color = if b == 1 {
                                Palette::ACCENT_AMBER
                            } else {
                                Palette::ACCENT_CYAN
                            };
                            led_indicator(ui, color, lit, 4.0);
                        }

                        ui.separator();

                        // BPM controls
                        ui.label(RichText::new("BPM").size(11.0).color(Palette::TEXT_MUTED));
                        if ui.small_button("-").clicked() {
                            self.metronome_bpm = (self.metronome_bpm - 1.0).clamp(MIN_BPM, MAX_BPM);
                            self.state.set_metronome_bpm(self.metronome_bpm);
                        }
                        let mut bpm = self.metronome_bpm;
                        if ui
                            .add(
                                egui::DragValue::new(&mut bpm)
                                    .range(MIN_BPM..=MAX_BPM)
                                    .speed(0.5)
                                    .fixed_decimals(1),
                            )
                            .changed()
                        {
                            self.metronome_bpm = bpm;
                            self.state.set_metronome_bpm(bpm);
                        }
                        if ui.small_button("+").clicked() {
                            self.metronome_bpm = (self.metronome_bpm + 1.0).clamp(MIN_BPM, MAX_BPM);
                            self.state.set_metronome_bpm(self.metronome_bpm);
                        }
                        if ui
                            .small_button("Tap")
                            .on_hover_text("Tap repeatedly to set BPM")
                            .clicked()
                        {
                            self.recorder_tap_tempo();
                        }

                        // Time Signature selector
                        egui::ComboBox::from_id_salt("metronome_time_sig")
                            .selected_text(self.metronome_time_sig.label())
                            .width(54.0)
                            .show_ui(ui, |ui| {
                                for &ts in TimeSignature::PRESETS {
                                    if ui
                                        .selectable_value(
                                            &mut self.metronome_time_sig,
                                            ts,
                                            ts.label(),
                                        )
                                        .changed()
                                    {
                                        self.state.set_metronome_time_signature(ts);
                                    }
                                }
                            });

                        // Count-in selector
                        ui.label(
                            RichText::new("Count-In")
                                .size(11.0)
                                .color(Palette::TEXT_MUTED),
                        );
                        let count_in_label = match self.metronome_count_in_bars {
                            0 => "Off",
                            1 => "1 Bar",
                            _ => "2 Bars",
                        };
                        egui::ComboBox::from_id_salt("metronome_count_in")
                            .selected_text(count_in_label)
                            .width(64.0)
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut self.metronome_count_in_bars, 0, "Off");
                                ui.selectable_value(&mut self.metronome_count_in_bars, 1, "1 Bar");
                                ui.selectable_value(&mut self.metronome_count_in_bars, 2, "2 Bars");
                            });

                        // Metronome Volume
                        ui.label(RichText::new("Vol").size(11.0).color(Palette::TEXT_MUTED));
                        let mut mvol = (self.metronome_volume * 100.0).round() as u32;
                        if ui
                            .add(
                                egui::Slider::new(&mut mvol, 0..=150)
                                    .suffix("%")
                                    .show_value(true),
                            )
                            .changed()
                        {
                            self.metronome_volume = mvol as f32 / 100.0;
                            self.state.set_metronome_volume(self.metronome_volume);
                        }

                        // Auto-sync BPM to loaded track metadata
                        let mut sync_track = self.metronome_sync_to_track;
                        if ui
                            .checkbox(&mut sync_track, "Sync to Track BPM")
                            .on_hover_text(
                                "Automatically lock playback metronome BPM & time signature to the recorded track's metadata",
                            )
                            .changed()
                        {
                            self.metronome_sync_to_track = sync_track;
                            self.state.set_metronome_sync_to_track(sync_track);
                            if sync_track
                                && let Some(ref track) = self.playback_track
                            {
                                if let Some(tbpm) = track.bpm() {
                                    self.metronome_bpm = tbpm;
                                    self.state.set_metronome_bpm(tbpm);
                                }
                                if let Some(tts) = track.time_signature() {
                                    self.metronome_time_sig = tts;
                                    self.state.set_metronome_time_signature(tts);
                                }
                            }
                        }
                    });
                },
            );

            ui.add_space(6.0);

            // --- Sub-card 2: Recording & Playback Track Controls ---
            sub_card(ui, Palette::BORDER, 1.0, |ui| {
                let sr = self.active_sample_rate().max(1);

                // Row A: Guitar Recording Transport + Level
                ui.horizontal(|ui| {
                    let is_rec_active = rec_state != RecordingState::Idle;
                    if is_rec_active {
                        if ui
                            .add(accent_button("■ Stop Rec", Palette::LED_RED_BG, Palette::LED_RED))
                            .clicked()
                        {
                            self.recorder_stop_recording();
                        }
                    } else {
                        let rec_enabled = self.host.is_some();
                        if ui
                            .add_enabled(
                                rec_enabled,
                                accent_button("● Record Guitar", Palette::LED_RED_BG, Color32::WHITE),
                            )
                            .on_hover_text(
                                "Record post-DSP guitar output only (metronome, playback track, and YouTube audio are excluded)",
                            )
                            .clicked()
                        {
                            self.recorder_start_recording();
                        }
                    }

                    let rec_secs = self.state.recorded_samples() as f64 / sr as f64;
                    let rec_time_label = match rec_state {
                        RecordingState::CountIn => {
                            format!("Count-in: {} beat(s)...", self.state.count_in_beats_remaining())
                        }
                        RecordingState::Recording => format!("REC {}", format_time_mmss_tenths(rec_secs)),
                        RecordingState::Idle => "Ready".to_string(),
                    };
                    ui.label(
                        RichText::new(rec_time_label)
                            .monospace()
                            .strong()
                            .size(12.0)
                            .color(match rec_state {
                                RecordingState::Recording => Palette::LED_RED,
                                RecordingState::CountIn => Palette::LED_WARN,
                                RecordingState::Idle => Palette::TEXT_MUTED,
                            }),
                    );

                    ui.add_space(6.0);
                    let meter_w = (ui.available_width() - 200.0).clamp(64.0, 180.0);
                    let rec_level = self.recording_meter.display_linear.clamp(0.0, 1.0);
                    let rec_bar_color = if self.recording_meter.clipped {
                        Palette::LED_RED
                    } else {
                        Palette::LED_GREEN
                    };
                    ui.add(
                        egui::ProgressBar::new(rec_level)
                            .desired_width(meter_w)
                            .desired_height(10.0)
                            .fill(rec_bar_color),
                    );

                    let dropped = self.state.recording_dropped_samples();
                    if dropped > 0 {
                        ui.label(
                            RichText::new(format!("Dropped: {dropped} smp"))
                                .size(10.5)
                                .color(Palette::LED_WARN),
                        );
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add_enabled(self.playback_track.is_some(), egui::Button::new("Clear"))
                            .clicked()
                        {
                            self.recorder_clear_track();
                        }
                        if ui
                            .add_enabled(
                                self.playback_track.is_some(),
                                egui::Button::new("Save As..."),
                            )
                            .clicked()
                        {
                            self.recorder_save_track_as();
                        }
                        if ui
                            .add_enabled(!self.loading_track, egui::Button::new("Load WAV..."))
                            .clicked()
                        {
                            self.recorder_pick_and_load_wav();
                        }
                    });
                });

                ui.add_space(6.0);
                ui.separator();
                ui.add_space(6.0);

                // Row B: Playback Track Info & Transport (Guitar 1 overdub monitoring)
                let track_info = self.playback_track.as_ref().map(|t| {
                    (
                        t.display_name.clone(),
                        t.source_path.as_ref().map(|p| p.display().to_string()),
                        t.duration_secs(),
                        t.sample_rate,
                        t.bpm(),
                        t.time_signature(),
                    )
                });

                if let Some((name, source_path, dur_secs, track_sr, track_bpm, track_ts)) =
                    track_info
                {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new("TRACK (Guitar 1)")
                                .strong()
                                .size(10.5)
                                .color(Palette::ACCENT_CYAN),
                        );
                        let name_resp = ui.label(
                            RichText::new(&name)
                                .strong()
                                .size(11.5)
                                .color(Palette::TEXT_PRIMARY),
                        );
                        if let Some(ref path_str) = source_path {
                            name_resp.on_hover_text(path_str);
                        }
                        let meta_str = match (track_bpm, track_ts) {
                            (Some(b), Some(ts)) => {
                                format!("· {:.1} BPM ({}) · {} Hz", b, ts.label(), track_sr)
                            }
                            (Some(b), None) => format!("· {:.1} BPM · {} Hz", b, track_sr),
                            _ => format!("· {} Hz (no BPM metadata)", track_sr),
                        };
                        ui.label(
                            RichText::new(meta_str)
                                .size(11.0)
                                .color(Palette::TEXT_SECONDARY),
                        );
                    });

                    ui.add_space(4.0);

                    let pos_samples = self.state.playback_position_samples();
                    let pos_secs = if track_sr > 0 {
                        (pos_samples as f64 / track_sr as f64).min(dur_secs)
                    } else {
                        0.0
                    };

                    ui.horizontal(|ui| {
                        if is_playing {
                            if ui
                                .add(accent_button(
                                    "⏸ Pause",
                                    Palette::ACCENT_CYAN_DIM,
                                    Color32::WHITE,
                                ))
                                .clicked()
                            {
                                self.recorder_pause_track();
                            }
                        } else if ui
                            .add_enabled(
                                self.host.is_some(),
                                accent_button("▶ Play", Palette::LED_GREEN_BG, Color32::WHITE),
                            )
                            .clicked()
                        {
                            self.recorder_play_track();
                        }

                        if ui.button("■ Stop").clicked() {
                            self.recorder_stop_track();
                        }

                        // Loop toggle
                        let loop_btn = if self.playback_loop {
                            accent_button("Loop ON", Palette::ACCENT_CYAN_DIM, Color32::WHITE)
                        } else {
                            egui::Button::new("Loop")
                        };
                        if ui.add(loop_btn).clicked() {
                            self.playback_loop = !self.playback_loop;
                            self.state.set_playback_loop(self.playback_loop);
                        }

                        // Mute toggle
                        let mute_btn = if self.playback_muted {
                            accent_button("Muted", Palette::LED_WARN_BG, Palette::LED_WARN)
                        } else {
                            egui::Button::new("Mute")
                        };
                        if ui.add(mute_btn).clicked() {
                            self.playback_muted = !self.playback_muted;
                            self.state.set_playback_muted(self.playback_muted);
                        }

                        // Playback Volume slider
                        ui.label(RichText::new("Vol").size(11.0).color(Palette::TEXT_MUTED));
                        let mut pvol = (self.playback_volume * 100.0).round() as u32;
                        if ui
                            .add(
                                egui::Slider::new(&mut pvol, 0..=150)
                                    .suffix("%")
                                    .show_value(true),
                            )
                            .changed()
                        {
                            self.playback_volume = pvol as f32 / 100.0;
                            self.state.set_playback_volume(self.playback_volume);
                        }
                    });

                    // Seek bar
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        let shown_pos = if self.playback_seek_dragging {
                            self.playback_seek_preview
                        } else {
                            pos_secs
                        };
                        ui.label(
                            RichText::new(format!(
                                "{} / {}",
                                format_time_mmss_tenths(shown_pos),
                                format_time_mmss_tenths(dur_secs)
                            ))
                            .monospace()
                            .size(11.0)
                            .color(Palette::TEXT_SECONDARY),
                        );

                        let mut slider_val = shown_pos;
                        let max_t = dur_secs.max(0.1);
                        let resp = ui.add_sized(
                            Vec2::new((ui.available_width() - 90.0).max(120.0), 18.0),
                            egui::Slider::new(&mut slider_val, 0.0..=max_t).show_value(false),
                        );
                        if resp.drag_started() {
                            self.playback_seek_dragging = true;
                            self.playback_seek_preview = slider_val;
                        }
                        if resp.dragged() {
                            self.playback_seek_preview = slider_val;
                        }
                        if resp.drag_stopped() || (resp.changed() && !self.playback_seek_dragging) {
                            self.playback_seek_dragging = false;
                            self.recorder_seek_secs(slider_val);
                        }

                        let play_level = self.playback_meter.display_linear.clamp(0.0, 1.0);
                        ui.add(
                            egui::ProgressBar::new(play_level)
                                .desired_width(76.0)
                                .desired_height(10.0)
                                .fill(Palette::ACCENT_CYAN),
                        );
                    });
                } else {
                    ui.label(
                        RichText::new(
                            "No track loaded — Click '● Record Guitar' or 'Load WAV...' to layer Guitar 1 with your live playing (Guitar 2).",
                        )
                        .size(11.5)
                        .color(Palette::TEXT_MUTED),
                    );
                }

                // Row C: YouTube Multi-Part Session Sync Controls
                ui.add_space(6.0);
                ui.separator();
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new("YOUTUBE SYNC")
                            .strong()
                            .size(10.5)
                            .color(Palette::TEXT_MUTED),
                    );
                    ui.checkbox(&mut self.youtube_sync_enabled, "Auto-sync Track with YouTube")
                        .on_hover_text(
                            "Automatically start/pause the recorded guitar track when YouTube starts/pauses",
                        );

                    ui.label(
                        RichText::new("Offset")
                            .size(11.0)
                            .color(Palette::TEXT_MUTED),
                    );
                    ui.add(
                        egui::DragValue::new(&mut self.youtube_sync_offset_ms)
                            .range(-500..=500)
                            .speed(2.0)
                            .suffix(" ms"),
                    )
                    .on_hover_text(
                        "Fine-tune playback start alignment relative to YouTube (+ skips track start, - delays track start)",
                    );

                    let has_yt = self.youtube_state.video_id.is_some();
                    if ui
                        .add_enabled(
                            has_yt && self.playback_track.is_some() && self.host.is_some(),
                            egui::Button::new("Sync Play (YT + Track)"),
                        )
                        .on_hover_text("Start YouTube video and recorded Guitar 1 track together")
                        .clicked()
                    {
                        self.recorder_sync_play_with_youtube();
                    }
                    if ui
                        .add_enabled(
                            has_yt && rec_state == RecordingState::Idle && self.host.is_some(),
                            egui::Button::new("Sync Rec (YT + Rec)"),
                        )
                        .on_hover_text(
                            "Start YouTube video and guitar-only recording together (YouTube audio is NOT recorded)",
                        )
                        .clicked()
                    {
                        self.recorder_sync_record_with_youtube();
                    }
                });
            });

            if let Some(ref status) = self.recorder_status {
                ui.add_space(4.0);
                ui.label(RichText::new(status).size(11.0).color(Palette::LED_GREEN));
            }
            if let Some(ref err) = self.recorder_error {
                ui.add_space(4.0);
                ui.label(RichText::new(err).size(11.0).color(Palette::LED_RED));
            }

            // Compliance & Hardware Loopback Guidance (Required)
            ui.add_space(6.0);
            ui.label(
                RichText::new(
                    "Guitar-Only Capture: Only Amp-rs post-DSP guitar output is recorded — YouTube audio, Windows system audio, metronome clicks, and playback tracks are never recorded. On AG03/AG06 interfaces, set INPUT MIX to DRY CH 1-2G (LOOPBACK OFF) to prevent PC audio from entering your guitar input.",
                )
                .size(10.5)
                .color(Palette::TEXT_MUTED),
            );
        });
    }
}

fn chain_arrow(ui: &mut egui::Ui) {
    ui.label(RichText::new("›").size(12.0).color(Palette::TEXT_MUTED));
}
