//! Fretboard view of the tuner: the note or chord being played, and where it is on the neck.

use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontId, Margin, Pos2, Rect, RichText, Sense, Stroke, Vec2,
};

use crate::dsp::note_detector::{
    MAX_CAPO, MAX_FRET, PlayedSound, TuningPreset, fret_candidates, midi_name,
};
use crate::dsp::tuner::NOTE_NAMES;
use crate::tab::TabNote;
use crate::ui::app::AmpApp;
use crate::ui::theme::Palette;

const INLAY_FRETS: [u8; 9] = [3, 5, 7, 9, 12, 15, 17, 19, 21];

const READOUT_SIZE: Vec2 = Vec2::new(104.0, 38.0);

impl AmpApp {
    /// Body of the tuner card in fretboard view.
    pub(super) fn render_tuner_fretboard(&mut self, ui: &mut egui::Ui) {
        let sound = self.note_detector.current();
        let open_strings = self.tuner_tuning.open_strings();

        ui.horizontal(|ui| {
            let label_color = match sound {
                PlayedSound::Silence => Palette::TEXT_MUTED,
                PlayedSound::Note { .. } => Palette::ACCENT_CYAN,
                PlayedSound::Chord { .. } => Palette::ACCENT_VIOLET,
                PlayedSound::Notes { .. } => Palette::TEXT_SECONDARY,
            };
            egui::Frame::new()
                .fill(Palette::BG_WELL)
                .stroke(Stroke::new(1.0_f32, Palette::BORDER))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::symmetric(12, 6))
                .show(ui, |ui| {
                    let (rect, _) = ui.allocate_exact_size(READOUT_SIZE, Sense::hover());
                    let layout = |size: f32| {
                        ui.painter().layout_no_wrap(
                            sound.label(),
                            FontId::proportional(size),
                            label_color,
                        )
                    };
                    // Long names (`D#m7b5/A`) shrink to fit.
                    let mut galley = layout(30.0);
                    if galley.size().x > rect.width() {
                        galley = layout((30.0 * rect.width() / galley.size().x).floor());
                    }
                    let pos = rect.center() - galley.size() * 0.5;
                    ui.painter().galley(pos, galley, label_color);
                });

            ui.add_space(8.0);

            ui.vertical(|ui| {
                let (detail, hint) = match sound {
                    PlayedSound::Silence => {
                        ("Play a note or a chord...".to_string(), String::new())
                    }
                    PlayedSound::Note {
                        cents,
                        frequency_hz,
                        ..
                    } => (
                        format!("{frequency_hz:.1} Hz  ({cents:+.0} c)"),
                        String::new(),
                    ),
                    PlayedSound::Chord { chord, notes } => (
                        note_list(notes),
                        if self.tuner_capo > 0 {
                            format!("{} shape", chord.shape(self.tuner_capo).name())
                        } else {
                            "Estimated from the notes heard".to_string()
                        },
                    ),
                    PlayedSound::Notes { notes } => {
                        (note_list(notes), "No matching chord name".to_string())
                    }
                };
                ui.label(
                    RichText::new(detail)
                        .monospace()
                        .size(12.0)
                        .color(Palette::TEXT_PRIMARY),
                );
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("Tuning")
                            .size(11.5)
                            .color(Palette::TEXT_MUTED),
                    );
                    egui::ComboBox::from_id_salt("tuner_tuning")
                        .selected_text(self.tuner_tuning.label())
                        .width(180.0)
                        .show_ui(ui, |ui| {
                            for preset in TuningPreset::ALL {
                                ui.selectable_value(&mut self.tuner_tuning, preset, preset.label());
                            }
                        });
                    ui.label(RichText::new("Capo").size(11.5).color(Palette::TEXT_MUTED));
                    egui::ComboBox::from_id_salt("tuner_capo")
                        .selected_text(capo_label(self.tuner_capo))
                        .width(56.0)
                        .show_ui(ui, |ui| {
                            for capo in 0..=MAX_CAPO {
                                ui.selectable_value(&mut self.tuner_capo, capo, capo_label(capo));
                            }
                        });
                    ui.label(RichText::new(hint).size(11.0).color(Palette::TEXT_MUTED));
                });
            });
        });

        ui.add_space(8.0);
        draw_fretboard(
            ui,
            &open_strings,
            self.tuner_capo,
            sound,
            self.tab.fretboard_notes(),
        );
    }
}

fn capo_label(capo: u8) -> String {
    match capo {
        0 => "None".to_string(),
        fret => fret.to_string(),
    }
}

fn note_list(notes: &[i32]) -> String {
    let names: Vec<String> = notes.iter().map(|&m| midi_name(m)).collect();
    names.join("  ")
}

/// Whether a tab note is among the detected pitches. Within a chord, a note an octave or more
/// above a detected one counts too: its partials coincide with those of the lower note, so
/// the detector often reports only that one.
fn tab_note_heard(midi: i32, tab_note_count: usize, pitches: &[i32]) -> bool {
    pitches
        .iter()
        .any(|&p| p == midi || (tab_note_count > 1 && midi > p && (midi - p) % 12 == 0))
}

/// Draws a horizontal fretboard (string 1 on top, like tab) with the sounding pitches and
/// the notes the Tab Player is playing.
/// Fret numbers count from the capo, like tab; the inlays stay where they are on the neck.
fn draw_fretboard(
    ui: &mut egui::Ui,
    open_strings: &[i32; 6],
    capo: u8,
    sound: &PlayedSound,
    tab_notes: &[TabNote],
) {
    let width = ui.available_width().max(320.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 168.0), Sense::hover());
    let p = ui.painter_at(rect);

    p.rect_filled(rect, CornerRadius::same(8), Palette::BG_WELL);

    let label_w = 30.0;
    let open_w = 26.0;
    let board = Rect::from_min_max(
        Pos2::new(rect.min.x + label_w + open_w, rect.min.y + 14.0),
        Pos2::new(rect.max.x - 10.0, rect.max.y - 26.0),
    );
    let fret_w = board.width() / MAX_FRET as f32;
    let string_gap = board.height() / 5.0;
    let string_y = |s: u8| board.min.y + (s as f32 - 1.0) * string_gap;
    // Centre of a fret cell (fret 0 = left of the nut).
    let fret_x = |f: u8| {
        if f == 0 {
            board.min.x - open_w * 0.5
        } else {
            board.min.x + (f as f32 - 0.5) * fret_w
        }
    };

    // Wood + inlays
    p.rect_filled(board, CornerRadius::same(2), Color32::from_rgb(38, 30, 24));
    let mid_y = (string_y(3) + string_y(4)) * 0.5;
    for f in INLAY_FRETS {
        let c = Color32::from_rgb(92, 84, 70);
        if f == 12 {
            p.circle_filled(Pos2::new(fret_x(f), string_y(2) + string_gap * 0.5), 3.5, c);
            p.circle_filled(Pos2::new(fret_x(f), string_y(4) + string_gap * 0.5), 3.5, c);
        } else {
            p.circle_filled(Pos2::new(fret_x(f), mid_y), 3.5, c);
        }
    }

    // Frets + nut
    for f in 0..=MAX_FRET {
        let x = board.min.x + f as f32 * fret_w;
        let stroke = if f == 0 {
            Stroke::new(4.0_f32, Color32::from_rgb(220, 214, 196))
        } else {
            Stroke::new(1.2_f32, Color32::from_rgb(150, 150, 158))
        };
        p.line_segment(
            [Pos2::new(x, board.min.y), Pos2::new(x, board.max.y)],
            stroke,
        );
    }
    // Fret numbers
    for f in std::iter::once(1)
        .chain(INLAY_FRETS)
        .map(|f| f + capo)
        .filter(|&f| f <= MAX_FRET)
    {
        p.text(
            Pos2::new(fret_x(f), board.max.y + 13.0),
            Align2::CENTER_CENTER,
            (f - capo).to_string(),
            FontId::proportional(10.0),
            Palette::TEXT_MUTED,
        );
    }

    // Strings + open-string names
    for s in 1..=6u8 {
        let y = string_y(s);
        let thickness = 0.8 + (s as f32 - 1.0) * 0.35;
        p.line_segment(
            [
                Pos2::new(board.min.x - open_w, y),
                Pos2::new(board.max.x, y),
            ],
            Stroke::new(thickness, Color32::from_rgb(200, 196, 186)),
        );
        let open = open_strings[(s - 1) as usize];
        p.text(
            Pos2::new(rect.min.x + label_w * 0.5 + 2.0, y),
            Align2::CENTER_CENTER,
            NOTE_NAMES[open.rem_euclid(12) as usize],
            FontId::monospace(11.0),
            Palette::TEXT_SECONDARY,
        );
    }

    if capo > 0 {
        // Nothing can be played behind the capo.
        let behind = Rect::from_min_max(
            Pos2::new(board.min.x - open_w, board.min.y - 4.0),
            Pos2::new(fret_x(capo), board.max.y + 4.0),
        );
        p.rect_filled(
            behind,
            CornerRadius::ZERO,
            Palette::BG_WELL.gamma_multiply(0.7),
        );
        let bar = Rect::from_center_size(
            Pos2::new(fret_x(capo), board.center().y),
            Vec2::new((fret_w * 0.45).min(14.0), board.height() + 14.0),
        );
        p.rect_filled(bar, CornerRadius::same(4), Color32::from_rgb(120, 126, 140));
        p.text(
            Pos2::new(fret_x(capo), board.max.y + 13.0),
            Align2::CENTER_CENTER,
            "Capo",
            FontId::proportional(10.0),
            Palette::TEXT_SECONDARY,
        );
    }

    // Sounding pitches: every place on the neck that produces them.
    let (fill, radius) = match sound {
        PlayedSound::Note { .. } => (Palette::ACCENT_CYAN, 8.0),
        _ => (
            Color32::from_rgba_unmultiplied(
                Palette::ACCENT_VIOLET.r(),
                Palette::ACCENT_VIOLET.g(),
                Palette::ACCENT_VIOLET.b(),
                150,
            ),
            6.0,
        ),
    };
    for &midi in sound.pitches() {
        for pos in fret_candidates(midi, open_strings, capo, MAX_FRET) {
            if tab_notes
                .iter()
                .any(|n| (n.string, n.fret) == (pos.string, pos.fret))
            {
                continue; // drawn below as a matched tab note
            }
            let center = Pos2::new(fret_x(pos.fret), string_y(pos.string));
            p.circle_filled(center, radius, fill);
            if matches!(sound, PlayedSound::Note { .. }) {
                p.text(
                    center,
                    Align2::CENTER_CENTER,
                    NOTE_NAMES[midi.rem_euclid(12) as usize],
                    FontId::proportional(8.5),
                    Palette::BG_WELL,
                );
            }
        }
    }

    // Tab notes: amber rings, filled green while their pitch is heard.
    for note in tab_notes.iter().filter(|n| n.fret <= MAX_FRET) {
        let center = Pos2::new(fret_x(note.fret), string_y(note.string));
        if tab_note_heard(note.midi, tab_notes.len(), sound.pitches()) {
            p.circle_filled(center, 10.0, Palette::LED_GREEN);
        } else {
            p.circle_stroke(center, 9.5, Stroke::new(2.0_f32, Palette::ACCENT_AMBER));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_notes_match_exactly_except_octaves_inside_a_chord() {
        // E5 power chord E2 B2 E3, detected as E2 B2.
        assert!(tab_note_heard(40, 3, &[40, 47]));
        assert!(tab_note_heard(52, 3, &[40, 47]));
        assert!(!tab_note_heard(55, 3, &[40, 47]));
        // A lower octave is never implied, nor is any octave for a single note.
        assert!(!tab_note_heard(40, 3, &[52]));
        assert!(!tab_note_heard(52, 1, &[40]));
        assert!(!tab_note_heard(40, 1, &[]));
    }
}
