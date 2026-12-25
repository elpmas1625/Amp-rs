//! "Tab Player" module of the Optional FX & Tools rack: loads an alphaTex tab and controls the
//! separate player window.

use std::path::{Path, PathBuf};

use eframe::egui::{self, Color32, RichText};
use tracing::error;

use crate::config::TunerView;
use crate::dsp::note_detector::{MAX_CAPO, TuningPreset};
use crate::dsp::tuner::NOTE_NAMES;
use crate::tab::{DEMO_TAB, TabCommand, TabEvent, TabInfo, TabNote, TabWebViewHost};
use crate::ui::app::{AmpApp, OptionalTab};
use crate::ui::theme::{Palette, accent_button, section_title, sub_card};
use crate::ui::widgets::status_pill_led;

/// Far above any real tab; keeps a wrongly picked file from being pushed into the page.
const MAX_TAB_FILE_BYTES: u64 = 4 * 1024 * 1024;

/// State of the Tab Player module and its window.
#[derive(Default)]
pub struct TabPanel {
    /// Last tab file, reopened together with the window.
    pub(super) path: Option<PathBuf>,
    pub(super) window_open: bool,
    pub(super) playing: bool,
    host: Option<TabWebViewHost>,
    page_ready: bool,
    /// Tab to load as soon as the page is ready.
    pending: Option<TabCommand>,
    /// Name of the tab being loaded or shown.
    name: Option<String>,
    info: Option<TabInfo>,
    notes: Vec<TabNote>,
    error: Option<String>,
}

impl TabPanel {
    pub(super) fn new(path: Option<PathBuf>) -> Self {
        Self {
            path,
            ..Self::default()
        }
    }

    /// Notes to mark on the tuner's six-string fretboard.
    pub(super) fn fretboard_notes(&self) -> &[TabNote] {
        match &self.info {
            Some(info) if info.tuning.len() == 6 => &self.notes,
            _ => &[],
        }
    }

    pub(super) fn shutdown(&mut self) {
        self.host = None;
    }

    /// Shows the window, creating it if needed.
    fn ensure_window(&mut self) -> bool {
        if let Some(host) = &self.host {
            if host.send(TabCommand::Show) {
                return true;
            }
            // The window thread is gone: start over with a new one.
            self.host = None;
        }
        self.page_ready = false;
        self.playing = false;
        self.notes.clear();
        match TabWebViewHost::spawn() {
            Ok(host) => {
                self.host = Some(host);
                self.error = None;
                true
            }
            Err(err) => {
                error!(error = %err, "Failed to open the Tab Player window");
                self.window_open = false;
                self.error = Some(format!("{err:#}"));
                false
            }
        }
    }

    fn open_window(&mut self) {
        let is_new = self.host.is_none();
        if self.ensure_window()
            && is_new
            && let Some(path) = self.path.clone()
        {
            self.load_file(&path);
        }
    }

    fn load_file(&mut self, path: &Path) {
        match read_tab_file(path) {
            Ok(tex) => {
                self.path = Some(path.to_path_buf());
                self.load(file_name(path), tex);
            }
            Err(err) => self.error = Some(format!("Could not read '{}': {err}", file_name(path))),
        }
    }

    fn load(&mut self, name: String, tex: String) {
        if !self.ensure_window() {
            return;
        }
        self.name = Some(name.clone());
        self.info = None;
        self.error = None;
        let cmd = TabCommand::Load { tex, name };
        match &self.host {
            Some(host) if self.page_ready => {
                host.send(cmd);
            }
            _ => self.pending = Some(cmd),
        }
    }

    fn clear(&mut self) {
        if let Some(host) = &self.host {
            host.send(TabCommand::Clear);
        }
        self.path = None;
        self.pending = None;
        self.name = None;
        self.info = None;
        self.error = None;
    }

    fn handle_event(&mut self, event: TabEvent) {
        match event {
            TabEvent::PageReady => {
                self.page_ready = true;
                if let (Some(host), Some(cmd)) = (&self.host, self.pending.take()) {
                    host.send(cmd);
                }
            }
            TabEvent::WindowOpened => self.window_open = true,
            TabEvent::WindowClosed => self.window_open = false,
            TabEvent::Loaded(info) => self.info = Some(info),
            TabEvent::Notes(notes) => self.notes = notes,
            TabEvent::PlayState { playing } => self.playing = playing,
            TabEvent::Error(message) => self.error = Some(message),
        }
    }
}

fn read_tab_file(path: &Path) -> std::io::Result<String> {
    if std::fs::metadata(path)?.len() > MAX_TAB_FILE_BYTES {
        return Err(std::io::Error::other("the file is too large for a tab"));
    }
    let text = std::fs::read_to_string(path)?;
    Ok(text.trim_start_matches('\u{feff}').to_string())
}

fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// The tuner preset with the same open strings, if there is one.
fn preset_for_tuning(tuning: &[i32]) -> Option<TuningPreset> {
    TuningPreset::ALL
        .into_iter()
        .find(|preset| preset.open_strings() == tuning)
}

/// Open strings from low to high, e.g. `E A D G B E`.
fn tuning_label(tuning: &[i32]) -> String {
    let names: Vec<&str> = tuning
        .iter()
        .rev()
        .map(|midi| NOTE_NAMES[midi.rem_euclid(12) as usize])
        .collect();
    names.join(" ")
}

impl AmpApp {
    pub(super) fn poll_tab_events(&mut self) {
        let Some(host) = &self.tab.host else {
            return;
        };
        for event in host.drain_events() {
            // Keep the tuner's fretboard in the tab's tuning and capo, so both show the same
            // positions.
            if let TabEvent::Loaded(info) = &event
                && let Some(preset) = preset_for_tuning(&info.tuning)
            {
                self.tuner_tuning = preset;
                self.tuner_capo = info.capo.min(MAX_CAPO);
            }
            self.tab.handle_event(event);
        }
    }

    fn load_tab_dialog(&mut self) {
        let mut dialog = rfd::FileDialog::new()
            .set_title("Load Tab")
            .add_filter("alphaTex tab", &["atex", "alphatex"])
            .add_filter("All files", &["*"]);
        if let Some(dir) = self.tab.path.as_deref().and_then(Path::parent) {
            dialog = dialog.set_directory(dir);
        }
        if let Some(path) = dialog.pick_file() {
            self.tab.load_file(&path);
        }
    }

    pub(super) fn render_tab_player_module(&mut self, ui: &mut egui::Ui) {
        let playing = self.tab.playing;
        let border = if playing {
            Palette::LED_GREEN
        } else {
            Palette::BORDER
        };
        sub_card(ui, border, 1.0, |ui| {
            ui.horizontal(|ui| {
                ui.label(section_title("TAB PLAYER"));
                ui.add_space(6.0);
                let (label, fg, bg) = if playing {
                    ("PLAYING", Palette::LED_GREEN, Palette::LED_GREEN_BG)
                } else if self.tab.window_open {
                    ("OPEN", Palette::ACCENT_CYAN, Palette::BG_SUBCARD)
                } else {
                    ("CLOSED", Palette::TEXT_MUTED, Palette::BG_SUBCARD)
                };
                status_pill_led(ui, label, fg, bg, playing);

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .button("Show on Fretboard")
                        .on_hover_text("Follow the tab on the tuner's fretboard as you play")
                        .clicked()
                    {
                        self.set_tuner_view(TunerView::Fretboard);
                        self.open_optional_tab(OptionalTab::Tuner);
                    }
                });
            });

            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui
                    .add(accent_button(
                        "Load Tab...",
                        Palette::BG_CONTROL_ACTIVE,
                        Color32::WHITE,
                    ))
                    .on_hover_text("Open an alphaTex file (.atex) and play it in its own window")
                    .clicked()
                {
                    self.load_tab_dialog();
                }
                if ui
                    .button("Demo")
                    .on_hover_text("Load the built-in example")
                    .clicked()
                {
                    self.tab.load("Demo".to_string(), DEMO_TAB.to_string());
                }
                let window_label = if self.tab.window_open {
                    "Focus Player"
                } else {
                    "Open Player"
                };
                if ui.button(window_label).clicked() {
                    self.tab.open_window();
                }
                let has_tab = self.tab.name.is_some() || self.tab.path.is_some();
                if ui
                    .add_enabled(has_tab, egui::Button::new("Clear"))
                    .clicked()
                {
                    self.tab.clear();
                }
            });

            ui.add_space(6.0);
            let name = self
                .tab
                .name
                .clone()
                .or_else(|| self.tab.path.as_deref().map(file_name));
            let (title, details) = match (&name, &self.tab.info) {
                (Some(name), Some(info)) => (
                    if info.title.trim().is_empty() {
                        name.clone()
                    } else {
                        format!("{}  ({name})", info.title.trim())
                    },
                    {
                        let mut details = format!(
                            "{} bars  ·  Tuning {}",
                            info.bars,
                            tuning_label(&info.tuning)
                        );
                        if info.capo > 0 {
                            details.push_str(&format!("  ·  Capo {}", info.capo));
                        }
                        details
                    },
                ),
                (Some(name), None) => (name.clone(), String::new()),
                (None, _) => (String::new(), "No tab loaded".to_string()),
            };
            if !title.is_empty() {
                ui.label(RichText::new(title).size(13.0).color(Palette::TEXT_PRIMARY));
            }
            if !details.is_empty() {
                ui.label(RichText::new(details).size(11.5).color(Palette::TEXT_MUTED));
            }
            if let Some(err) = &self.tab.error {
                ui.label(RichText::new(err).size(11.5).color(Palette::LED_RED));
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_tuning_maps_to_a_tuner_preset() {
        for preset in TuningPreset::ALL {
            assert_eq!(preset_for_tuning(&preset.open_strings()), Some(preset));
        }
        assert_eq!(preset_for_tuning(&[62, 57, 55, 50, 45, 38]), None); // DADGAD
        assert_eq!(preset_for_tuning(&[43, 38, 33, 28]), None); // bass
        assert_eq!(tuning_label(&[63, 58, 54, 49, 44, 39]), "D# G# C# F# A# D#");
    }

    #[test]
    fn fretboard_only_gets_notes_of_six_string_tabs() {
        let mut panel = TabPanel::default();
        let note = TabNote {
            string: 1,
            fret: 3,
            midi: 67,
        };
        panel.handle_event(TabEvent::Notes(vec![note]));
        assert!(panel.fretboard_notes().is_empty());
        for (tuning, expected) in [
            (vec![64, 59, 55, 50, 45, 40], &[note][..]),
            (vec![43, 38, 33, 28], &[]),
        ] {
            panel.handle_event(TabEvent::Loaded(TabInfo {
                title: String::new(),
                bars: 1,
                tuning,
                capo: 0,
            }));
            assert_eq!(panel.fretboard_notes(), expected);
        }
    }

    #[test]
    fn tab_file_reading_strips_bom_and_rejects_huge_files() {
        let dir = std::env::temp_dir().join(format!("amp-rs-tab-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let small = dir.join("small.atex");
        std::fs::write(&small, "\u{feff}\\title \"花\"").unwrap();
        assert_eq!(read_tab_file(&small).unwrap(), "\\title \"花\"");
        assert_eq!(file_name(&small), "small.atex");

        let huge = dir.join("huge.atex");
        let file = std::fs::File::create(&huge).unwrap();
        file.set_len(MAX_TAB_FILE_BYTES + 1).unwrap();
        assert!(read_tab_file(&huge).is_err());
        assert!(read_tab_file(&dir.join("missing.atex")).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
