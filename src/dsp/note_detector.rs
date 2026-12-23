//! Note & chord detection for the tuner's fretboard view.
//!
//! * Single notes: YIN pitch (same algorithm as the tuner) -> note name, plus every
//!   fretboard position that produces that exact pitch in the selected tuning.
//! * Chords: a small multi-pitch estimator (FFT peak picking + harmonic salience with
//!   iterative cancellation) -> pitch classes -> chord name (triads, sixths to
//!   ninths, suspended and power chords, with slash bass), e.g. `C`, `Am7`, `Bdim`, `C/E`.
//!
//! Everything here runs on the UI thread. The audio thread only pushes dry input
//! samples into the existing lock-free tuner ring buffer.

use std::sync::Arc;

use rustfft::num_complex::Complex32;
use rustfft::{Fft, FftPlanner};
use serde::{Deserialize, Serialize};

use crate::dsp::tuner::{NOTE_NAMES, detect_pitch_yin, freq_to_reading};

/// Highest fret drawn and searched on the fretboard.
pub const MAX_FRET: u8 = 22;
/// Highest fret a capo can be set to.
pub const MAX_CAPO: u8 = 11;

/// Pitches searched for: C2 (low string in drop C) to D6 (22nd fret of a high E string).
/// Independent of the selected tuning, so a wrong setting never changes what is heard.
const PITCH_RANGE: std::ops::RangeInclusive<i32> = 36..=86;

/// Analysis length for chords is the next power of two above this duration.
/// ~170 ms gives 5.9 Hz bins at 48 kHz (enough to separate low-register chord tones).
const CHORD_WINDOW_SECS: f32 = 0.17;
/// Single-note YIN uses the next power of two above this duration
/// (2048 samples at 44.1 / 48 kHz, the same window as the tuner).
const YIN_WINDOW_SECS: f32 = 0.0426;
/// Largest window we ever keep (16384 samples covers 96 kHz input).
const MAX_WINDOW: usize = 16_384;

/// RMS below this (about -50 dBFS) is treated as silence.
const SILENCE_RMS: f32 = 0.003;
/// Number of identical consecutive analyses required before the display changes.
const STABLE_FRAMES: u32 = 3;
/// Analyses after which a result that is no longer confirmed is replaced by whatever is
/// detected now, including silence (~0.6 s at the 45 ms cadence).
const HOLD_FRAMES: u32 = 14;

// ---------------------------------------------------------------------------
// Tuning & fretboard
// ---------------------------------------------------------------------------

/// Common guitar tunings for the fretboard view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TuningPreset {
    #[default]
    Standard,
    HalfStepDown,
    DropD,
    WholeStepDown,
    DropC,
}

impl TuningPreset {
    pub const ALL: [Self; 5] = [
        Self::Standard,
        Self::HalfStepDown,
        Self::DropD,
        Self::WholeStepDown,
        Self::DropC,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Standard => "Standard (E A D G B E)",
            Self::HalfStepDown => "Half-step down (Eb)",
            Self::DropD => "Drop D",
            Self::WholeStepDown => "Whole-step down (D)",
            Self::DropC => "Drop C",
        }
    }

    /// MIDI note of each open string, index 0 = string 1 (highest, thinnest)
    /// through index 5 = string 6 (lowest).
    pub fn open_strings(self) -> [i32; 6] {
        match self {
            Self::Standard => [64, 59, 55, 50, 45, 40],
            Self::HalfStepDown => [63, 58, 54, 49, 44, 39],
            Self::DropD => [64, 59, 55, 50, 45, 38],
            Self::WholeStepDown => [62, 57, 53, 48, 43, 38],
            Self::DropC => [62, 57, 53, 48, 43, 36],
        }
    }
}

/// A position on the fretboard. `string` uses guitarist numbering: 1 = highest string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FretPos {
    pub string: u8,
    pub fret: u8,
}

/// Every position (fret `capo`..=`max_fret`) that sounds exactly `midi` in the given tuning.
/// Frets are counted from the nut; with a capo, the string "open" at the capo is fret `capo`.
pub fn fret_candidates(midi: i32, open_strings: &[i32; 6], capo: u8, max_fret: u8) -> Vec<FretPos> {
    open_strings
        .iter()
        .enumerate()
        .filter_map(|(idx, &open)| {
            let fret = midi - open;
            (i32::from(capo)..=i32::from(max_fret))
                .contains(&fret)
                .then_some(FretPos {
                    string: idx as u8 + 1,
                    fret: fret as u8,
                })
        })
        .collect()
}

/// Scientific pitch name, e.g. `E2`, `C#4`.
pub fn midi_name(midi: i32) -> String {
    format!(
        "{}{}",
        NOTE_NAMES[midi.rem_euclid(12) as usize],
        midi.div_euclid(12) - 1
    )
}

fn midi_to_hz(midi: f32) -> f32 {
    440.0 * 2.0_f32.powf((midi - 69.0) / 12.0)
}

// ---------------------------------------------------------------------------
// Chords
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChordQuality {
    Major,
    Minor,
    Power,
    Dominant7,
    Major7,
    Minor7,
    Diminished,
    Diminished7,
    HalfDiminished,
    Augmented,
    Sus4,
    Sus2,
    MinorMajor7,
    Dominant7Sus4,
    Add9,
    Sixth,
    Minor6,
    Dominant7Flat5,
    Dominant7Sharp5,
    Dominant7Flat9,
    Ninth,
    Minor9,
    Major9,
}

impl ChordQuality {
    /// Templates tried in order: (quality, chord tones, fifth omitted?).
    const TEMPLATES: [(Self, &'static [u8], bool); 32] = [
        (Self::Major, &[0, 4, 7], false),
        (Self::Minor, &[0, 3, 7], false),
        (Self::Power, &[0, 7], false),
        (Self::Major, &[0, 4], true),
        (Self::Minor, &[0, 3], true),
        (Self::Dominant7, &[0, 4, 7, 10], false),
        (Self::Major7, &[0, 4, 7, 11], false),
        (Self::Minor7, &[0, 3, 7, 10], false),
        (Self::Dominant7, &[0, 4, 10], true),
        (Self::Major7, &[0, 4, 11], true),
        (Self::Minor7, &[0, 3, 10], true),
        (Self::Diminished, &[0, 3, 6], false),
        (Self::Diminished7, &[0, 3, 6, 9], false),
        (Self::HalfDiminished, &[0, 3, 6, 10], false),
        (Self::Augmented, &[0, 4, 8], false),
        (Self::Sus4, &[0, 5, 7], false),
        (Self::Sus2, &[0, 2, 7], false),
        (Self::MinorMajor7, &[0, 3, 7, 11], false),
        (Self::Dominant7Sus4, &[0, 5, 7, 10], false),
        (Self::Add9, &[0, 2, 4, 7], false),
        (Self::Sixth, &[0, 4, 7, 9], false),
        (Self::Minor6, &[0, 3, 7, 9], false),
        (Self::Dominant7Flat5, &[0, 4, 6, 10], false),
        (Self::Dominant7Sharp5, &[0, 4, 8, 10], false),
        (Self::Dominant7Flat9, &[0, 1, 4, 7, 10], false),
        (Self::Ninth, &[0, 2, 4, 7, 10], false),
        (Self::Minor9, &[0, 2, 3, 7, 10], false),
        (Self::Major9, &[0, 2, 4, 7, 11], false),
        (Self::Dominant7Flat9, &[0, 1, 4, 10], true),
        (Self::Ninth, &[0, 2, 4, 10], true),
        (Self::Minor9, &[0, 2, 3, 10], true),
        (Self::Major9, &[0, 2, 4, 11], true),
    ];

    /// Weight every tone but the root must reach. Major, minor and power chords are what
    /// a guitar plays most, so anything else needs clear evidence: a faint extra tone is
    /// more likely a stray partial than a seventh.
    fn min_tone_weight(self) -> f32 {
        match self {
            Self::Major | Self::Minor | Self::Power => 0.0,
            _ => 0.12,
        }
    }

    fn suffix(self) -> &'static str {
        match self {
            Self::Major => "",
            Self::Minor => "m",
            Self::Power => "5",
            Self::Dominant7 => "7",
            Self::Major7 => "maj7",
            Self::Minor7 => "m7",
            Self::Diminished => "dim",
            Self::Diminished7 => "dim7",
            Self::HalfDiminished => "m7b5",
            Self::Augmented => "aug",
            Self::Sus4 => "sus4",
            Self::Sus2 => "sus2",
            Self::MinorMajor7 => "mM7",
            Self::Dominant7Sus4 => "7sus4",
            Self::Add9 => "add9",
            Self::Sixth => "6",
            Self::Minor6 => "m6",
            Self::Dominant7Flat5 => "7b5",
            Self::Dominant7Sharp5 => "7#5",
            Self::Dominant7Flat9 => "7b9",
            Self::Ninth => "9",
            Self::Minor9 => "m9",
            Self::Major9 => "maj9",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChordGuess {
    pub root_pc: u8,
    pub quality: ChordQuality,
    pub bass_pc: u8,
}

impl ChordGuess {
    /// Display name, with slash bass when the lowest note is not the root (`C/E`).
    pub fn name(&self) -> String {
        let root = NOTE_NAMES[self.root_pc as usize % 12];
        let base = format!("{root}{}", self.quality.suffix());
        if self.bass_pc != self.root_pc {
            format!("{base}/{}", NOTE_NAMES[self.bass_pc as usize % 12])
        } else {
            base
        }
    }

    /// The chord whose open-position shape gives this one with a capo on fret `capo`.
    pub fn shape(self, capo: u8) -> Self {
        let down = |pc: u8| (i32::from(pc) - i32::from(capo)).rem_euclid(12) as u8;
        Self {
            root_pc: down(self.root_pc),
            bass_pc: down(self.bass_pc),
            ..self
        }
    }
}

/// Picks the best chord template for the weighted pitch classes.
/// `weights[pc]` must be normalized to a max of 1.0. Returns `None` when no template
/// fully explains the sounding pitch classes.
///
/// `lowest_pc` is the pitch class of the lowest note; `bass_pc` is the same if that note is
/// clearly sounding. Chords made of the same notes (Asus4 = Dsus2, Am7 = C6, every inversion
/// of a dim7 or aug) are named after it.
/// `allow_no_fifth` enables root + third templates (used when the root is doubled,
/// e.g. `E2 E3 G3`), so a strummed chord whose fifth is faint still gets a name.
fn match_chord(
    weights: &[f32; 12],
    lowest_pc: u8,
    bass_pc: Option<u8>,
    allow_no_fifth: bool,
) -> Option<ChordGuess> {
    let present: Vec<u8> = (0..12u8).filter(|&pc| weights[pc as usize] > 0.0).collect();
    if present.len() < 2 {
        return None;
    }

    let mut best: Option<(f32, ChordGuess)> = None;
    for root in 0..12u8 {
        for (quality, intervals, no_fifth) in ChordQuality::TEMPLATES {
            if no_fifth && !allow_no_fifth {
                continue;
            }
            let tones: Vec<u8> = intervals.iter().map(|i| (root + i) % 12).collect();
            // Every template tone must be sounding.
            if tones.iter().any(|&t| weights[t as usize] <= 0.0)
                || tones[1..]
                    .iter()
                    .any(|&t| weights[t as usize] < quality.min_tone_weight())
            {
                continue;
            }
            let inside: f32 = tones.iter().map(|&t| weights[t as usize]).sum();
            let outside: f32 = present
                .iter()
                .filter(|pc| !tones.contains(pc))
                .map(|&pc| weights[pc as usize])
                .sum();
            // Unexplained tones are only tolerated when faint.
            if outside > 0.35 {
                continue;
            }
            let mut score = inside - 1.5 * outside;
            if bass_pc == Some(root) {
                score += 0.15;
            } else if lowest_pc == root {
                score += 0.08;
            }
            // Prefer the fuller chord when both it and a part of it fit.
            score += 0.05 * tones.len() as f32;
            if no_fifth {
                score -= 0.2;
            }
            // Slash bass only for real chords with a clearly sounding bass tone.
            let slash = bass_pc.filter(|b| quality != ChordQuality::Power && tones.contains(b));
            let guess = ChordGuess {
                root_pc: root,
                quality,
                bass_pc: slash.unwrap_or(root),
            };
            if best.is_none_or(|(s, _)| score > s) {
                best = Some((score, guess));
            }
        }
    }
    best.map(|(_, g)| g)
}

// ---------------------------------------------------------------------------
// Multi-pitch estimation
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
struct Peak {
    freq: f32,
    amp: f32,
}

/// Detected pitch with its relative strength.
#[derive(Debug, Clone, Copy, PartialEq)]
struct PitchEstimate {
    midi: i32,
    /// Measured fundamental frequency.
    freq: f32,
    salience: f32,
}

const MAX_PEAKS: usize = 48;
const HARMONICS: usize = 10;
const MAX_POLYPHONY: usize = 6;

fn pick_peaks(mags: &[f32], sample_rate: u32, fft_len: usize, out: &mut Vec<Peak>) {
    out.clear();
    let bin_hz = sample_rate as f32 / fft_len as f32;
    let lo = ((60.0 / bin_hz) as usize).max(2);
    let hi = ((4_000.0 / bin_hz) as usize).min(mags.len() - 2);
    if lo >= hi {
        return;
    }
    let max_mag = mags[lo..=hi].iter().copied().fold(0.0_f32, f32::max);
    if max_mag <= 0.0 {
        return;
    }
    let floor = max_mag * 0.02; // ~ -34 dB below the strongest partial
    for k in lo..=hi {
        let b = mags[k];
        if b < floor || b < mags[k - 1] || b < mags[k + 1] {
            continue;
        }
        // Parabolic interpolation on log magnitude for sub-bin frequency.
        let (la, lb, lc) = (
            (mags[k - 1] + 1e-12).ln(),
            (b + 1e-12).ln(),
            (mags[k + 1] + 1e-12).ln(),
        );
        let denom = la - 2.0 * lb + lc;
        let p = if denom.abs() > 1e-9 {
            (0.5 * (la - lc) / denom).clamp(-0.5, 0.5)
        } else {
            0.0
        };
        out.push(Peak {
            freq: (k as f32 + p) * bin_hz,
            amp: b,
        });
    }
    if out.len() > MAX_PEAKS {
        out.sort_by(|a, b| b.amp.total_cmp(&a.amp));
        out.truncate(MAX_PEAKS);
    }
}

/// Index of the strongest remaining peak within ~45 cents of `freq`.
fn peak_near(peaks: &[Peak], remaining: &[f32], freq: f32) -> Option<usize> {
    const TOL_OCT: f32 = 0.0375; // 45 cents
    let mut best: Option<usize> = None;
    for (i, p) in peaks.iter().enumerate() {
        if (p.freq / freq).log2().abs() <= TOL_OCT
            && remaining[i] > 0.0
            && best.is_none_or(|b| remaining[i] > remaining[b])
        {
            best = Some(i);
        }
    }
    best
}

/// Estimates the sounding pitches in a magnitude spectrum.
fn estimate_pitches(peaks: &[Peak]) -> Vec<PitchEstimate> {
    let mut remaining: Vec<f32> = peaks.iter().map(|p| p.amp).collect();
    let global_max = remaining.iter().copied().fold(0.0_f32, f32::max);
    let mut found: Vec<PitchEstimate> = Vec::new();
    let mut first_salience = 0.0_f32;

    for _ in 0..MAX_POLYPHONY {
        let current_max = remaining.iter().copied().fold(0.0_f32, f32::max);
        let mut best: Option<(f32, i32, [Option<usize>; HARMONICS])> = None;

        for midi in PITCH_RANGE {
            if found.iter().any(|f| f.midi == midi) {
                continue;
            }
            let f0 = midi_to_hz(midi as f32);
            let mut idx = [None; HARMONICS];
            for (h, slot) in idx.iter_mut().enumerate() {
                *slot = peak_near(peaks, &remaining, f0 * (h + 1) as f32);
            }
            // The fundamental (or, for low strings, the octave) must be clearly present.
            let a1 = idx[0].map_or(0.0, |i| remaining[i]);
            let a2 = idx[1].map_or(0.0, |i| remaining[i]);
            if a1 < 0.08 * current_max && !(midi < 52 && a1 > 0.0 && a2 > 0.25 * current_max) {
                continue;
            }
            let salience: f32 = idx
                .iter()
                .enumerate()
                .filter_map(|(h, i)| i.map(|i| remaining[i] / ((h + 1) as f32).sqrt()))
                .sum();
            if best.is_none_or(|(s, _, _)| salience > s) {
                best = Some((salience, midi, idx));
            }
        }

        let Some((salience, midi, idx)) = best else {
            break;
        };
        if found.is_empty() {
            first_salience = salience;
        } else if salience < 0.15 * first_salience {
            break;
        }
        // Candidates without a peak at their fundamental were skipped above.
        let freq = idx[0].map_or(midi_to_hz(midi as f32), |i| peaks[i].freq);
        found.push(PitchEstimate {
            midi,
            freq,
            salience,
        });

        // Cancel this note's partials using a spectral-smoothness estimate, so that
        // strong partials shared with other chord tones are only partly removed.
        let amps: Vec<f32> = idx
            .iter()
            .map(|i| i.map_or(0.0, |i| remaining[i]))
            .collect();
        for h in 0..HARMONICS {
            let Some(i) = idx[h] else { continue };
            let prev = if h > 0 { amps[h - 1] } else { amps[h] };
            let next = if h + 1 < HARMONICS {
                amps[h + 1]
            } else {
                amps[h]
            };
            let smooth = (prev + amps[h] + next) / 3.0;
            let cancel = if h == 0 {
                amps[h]
            } else {
                amps[h].min(smooth * 1.1)
            };
            remaining[i] = (remaining[i] - cancel).max(0.0);
        }

        if remaining.iter().copied().fold(0.0_f32, f32::max) < 0.04 * global_max {
            break;
        }
    }

    // The lowest strong peak can only be a fundamental: nothing below it could have it as
    // a harmonic. Restore it when a doubled octave took its partials (C3 under C4), or the
    // chord would be named after the wrong bass note.
    let bass = peaks
        .iter()
        .filter(|p| p.amp >= 0.15 * global_max)
        .min_by(|a, b| a.freq.total_cmp(&b.freq));
    if let Some(peak) = bass {
        let midi = freq_to_reading(peak.freq, 1.0).midi_note;
        if PITCH_RANGE.contains(&midi) && found.iter().all(|f| f.midi > midi) {
            found.push(PitchEstimate {
                midi,
                freq: peak.freq,
                salience: peak.amp,
            });
        }
    }

    found.sort_by_key(|f| f.midi);
    found
}

// ---------------------------------------------------------------------------
// Result types
// ---------------------------------------------------------------------------

/// What the guitar is sounding.
#[derive(Debug, Clone, PartialEq)]
pub enum PlayedSound {
    Silence,
    /// One pitch (octave doublings collapse into this too).
    Note {
        midi: i32,
        cents: f32,
        frequency_hz: f32,
    },
    /// Several pitches that form a recognised chord.
    Chord {
        chord: ChordGuess,
        notes: Vec<i32>,
    },
    /// Several pitches that don't form a chord with a known name.
    Notes {
        notes: Vec<i32>,
    },
}

impl PlayedSound {
    /// Short readout: `E2`, `Am`, `C/E`, `N.C.` (no chord match) or `--` (silence).
    pub fn label(&self) -> String {
        match self {
            Self::Silence => "--".to_string(),
            Self::Note { midi, .. } => midi_name(*midi),
            Self::Chord { chord, .. } => chord.name(),
            Self::Notes { .. } => "N.C.".to_string(),
        }
    }

    /// The individual pitches that are sounding (MIDI, low to high).
    pub fn pitches(&self) -> &[i32] {
        match self {
            Self::Silence => &[],
            Self::Note { midi, .. } => std::slice::from_ref(midi),
            Self::Chord { notes, .. } | Self::Notes { notes } => notes,
        }
    }

    /// Whether both would read the same on screen (ignores cents and voicing jitter).
    fn same_reading(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Silence, Self::Silence) => true,
            (Self::Note { midi: a, .. }, Self::Note { midi: b, .. }) => a == b,
            (Self::Chord { chord: a, .. }, Self::Chord { chord: b, .. }) => a == b,
            (Self::Notes { notes: a }, Self::Notes { notes: b }) => a == b,
            _ => false,
        }
    }
}

/// Classifies estimated pitches into a note, a chord, or a loose set of notes.
fn classify_pitches(pitches: &[PitchEstimate]) -> PlayedSound {
    let mut weights = [0.0_f32; 12];
    for p in pitches {
        weights[p.midi.rem_euclid(12) as usize] += p.salience;
    }
    let max_w = weights.iter().copied().fold(0.0_f32, f32::max);
    if max_w <= 0.0 {
        return PlayedSound::Silence;
    }
    for w in weights.iter_mut() {
        *w /= max_w;
        if *w < 0.08 {
            *w = 0.0;
        }
    }
    let kept: Vec<PitchEstimate> = pitches
        .iter()
        .copied()
        .filter(|p| weights[p.midi.rem_euclid(12) as usize] > 0.0)
        .collect();
    let Some(lowest) = kept.iter().min_by_key(|p| p.midi) else {
        return PlayedSound::Silence;
    };
    if weights.iter().filter(|&&w| w > 0.0).count() == 1 {
        let reading = freq_to_reading(lowest.freq, 1.0);
        return PlayedSound::Note {
            midi: reading.midi_note,
            cents: reading.cents,
            frequency_hz: reading.frequency_hz,
        };
    }
    // Only name a bass note that is clearly sounding: weak low partials are often
    // mis-estimates, and a wrong slash bass is worse than none.
    let max_sal = kept.iter().map(|p| p.salience).fold(0.0_f32, f32::max);
    let bass_pc = (lowest.salience >= 0.35 * max_sal).then_some(lowest.midi.rem_euclid(12) as u8);
    let allow_no_fifth = kept.len() >= 3;
    let notes = kept.iter().map(|p| p.midi).collect();
    let lowest_pc = lowest.midi.rem_euclid(12) as u8;
    match match_chord(&weights, lowest_pc, bass_pc, allow_no_fifth) {
        Some(chord) => PlayedSound::Chord { chord, notes },
        None => PlayedSound::Notes { notes },
    }
}

// ---------------------------------------------------------------------------
// Stateful analyzer (UI thread)
// ---------------------------------------------------------------------------

/// Collects dry input and produces a debounced [`PlayedSound`].
pub struct NoteDetector {
    ring: Vec<f32>,
    write_pos: usize,
    filled: usize,
    linear: Vec<f32>,
    yin_scratch: Vec<f32>,
    fft: Option<Arc<dyn Fft<f32>>>,
    fft_buf: Vec<Complex32>,
    fft_scratch: Vec<Complex32>,
    window: Vec<f32>,
    mags: Vec<f32>,
    peaks: Vec<Peak>,
    shown: PlayedSound,
    /// Reading waiting to replace `shown`, and how many analyses in a row produced it.
    candidate: PlayedSound,
    candidate_count: u32,
    /// Analyses since `shown` was last confirmed.
    unconfirmed: u32,
}

impl Default for NoteDetector {
    fn default() -> Self {
        Self::new()
    }
}

impl NoteDetector {
    pub fn new() -> Self {
        Self {
            ring: vec![0.0; MAX_WINDOW],
            write_pos: 0,
            filled: 0,
            linear: vec![0.0; MAX_WINDOW],
            yin_scratch: vec![0.0; MAX_WINDOW / 2],
            fft: None,
            fft_buf: Vec::new(),
            fft_scratch: Vec::new(),
            window: Vec::new(),
            mags: Vec::new(),
            peaks: Vec::with_capacity(MAX_PEAKS * 4),
            shown: PlayedSound::Silence,
            candidate: PlayedSound::Silence,
            candidate_count: 0,
            unconfirmed: 0,
        }
    }

    pub fn clear(&mut self) {
        self.ring.fill(0.0);
        self.write_pos = 0;
        self.filled = 0;
        self.show(PlayedSound::Silence);
    }

    pub fn push_samples(&mut self, samples: &[f32]) {
        for &s in samples {
            self.ring[self.write_pos] = if s.is_finite() { s } else { 0.0 };
            self.write_pos = (self.write_pos + 1) % MAX_WINDOW;
        }
        self.filled = (self.filled + samples.len()).min(MAX_WINDOW);
    }

    /// Latest debounced result.
    pub fn current(&self) -> &PlayedSound {
        &self.shown
    }

    /// Runs one analysis step (call every ~45 ms) and updates [`Self::current`].
    pub fn analyze(&mut self, sample_rate: u32) {
        let raw = self.analyze_raw(sample_rate);
        self.debounce(raw);
    }

    fn show(&mut self, sound: PlayedSound) {
        self.shown = sound;
        self.candidate = PlayedSound::Silence;
        self.candidate_count = 0;
        self.unconfirmed = 0;
    }

    fn debounce(&mut self, raw: PlayedSound) {
        if raw.same_reading(&self.shown) {
            // Same reading: refresh details such as cents without waiting.
            self.show(raw);
            return;
        }
        self.unconfirmed += 1;
        if raw.same_reading(&self.candidate) {
            self.candidate_count += 1;
        } else {
            self.candidate = raw.clone();
            self.candidate_count = 1;
        }
        // The first sound after silence shows at once; silence itself only replaces a
        // reading through the hold time, so short gaps between notes don't blink.
        let sounding = raw != PlayedSound::Silence;
        if self.unconfirmed >= HOLD_FRAMES
            || (sounding
                && (self.shown == PlayedSound::Silence || self.candidate_count >= STABLE_FRAMES))
        {
            self.show(raw);
        }
    }

    /// FFT plan for `sample_rate`; sizes the work buffers when the rate changes.
    fn ensure_fft(&mut self, sample_rate: u32) -> Arc<dyn Fft<f32>> {
        let want = ((sample_rate as f32 * CHORD_WINDOW_SECS) as usize)
            .next_power_of_two()
            .clamp(2048, MAX_WINDOW);
        if let Some(fft) = self.fft.as_ref().filter(|f| f.len() == want) {
            return Arc::clone(fft);
        }
        let fft = FftPlanner::<f32>::new().plan_fft_forward(want);
        self.fft_scratch = vec![Complex32::new(0.0, 0.0); fft.get_inplace_scratch_len()];
        self.fft = Some(Arc::clone(&fft));
        self.fft_buf = vec![Complex32::new(0.0, 0.0); want];
        self.mags = vec![0.0; want / 2];
        self.window = (0..want)
            .map(|i| 0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / (want - 1) as f32).cos())
            .collect();
        fft
    }

    /// Un-debounced analysis of the latest window.
    fn analyze_raw(&mut self, sample_rate: u32) -> PlayedSound {
        if sample_rate < 8_000 {
            return PlayedSound::Silence;
        }
        let fft = self.ensure_fft(sample_rate);
        let n = fft.len();
        if self.filled < n {
            return PlayedSound::Silence;
        }

        // Linearize the newest `n` samples.
        let start = (self.write_pos + MAX_WINDOW - n) % MAX_WINDOW;
        for i in 0..n {
            self.linear[i] = self.ring[(start + i) % MAX_WINDOW];
        }
        let block = &self.linear[..n];

        // Judge loudness on the newest quarter (~43 ms) so released notes clear quickly.
        let recent = &block[n - n / 4..];
        let rms = (recent.iter().map(|x| x * x).sum::<f32>() / recent.len() as f32).sqrt();
        if rms < SILENCE_RMS {
            return PlayedSound::Silence;
        }

        // Spectrum of the whole (Hann-windowed) block.
        for ((dst, &x), &w) in self.fft_buf.iter_mut().zip(block).zip(&self.window) {
            *dst = Complex32::new(x * w, 0.0);
        }
        fft.process_with_scratch(&mut self.fft_buf, &mut self.fft_scratch);
        for (m, c) in self.mags.iter_mut().zip(&self.fft_buf) {
            *m = c.norm();
        }
        pick_peaks(&self.mags, sample_rate, n, &mut self.peaks);
        let sound = classify_pitches(&estimate_pitches(&self.peaks));

        // For single notes, refine with YIN on the newest short window (sharper timing,
        // cent accuracy, reliable octave).
        if let PlayedSound::Note { midi, .. } = sound {
            let yin_len = yin_window_len(sample_rate).min(n);
            if let Some(r) =
                detect_pitch_yin(&block[n - yin_len..], sample_rate, &mut self.yin_scratch)
                && r.confidence > 0.8
                && (r.midi_note - midi).rem_euclid(12) == 0
            {
                return PlayedSound::Note {
                    midi: r.midi_note,
                    cents: r.cents,
                    frequency_hz: r.frequency_hz,
                };
            }
        }
        sound
    }
}

fn yin_window_len(sample_rate: u32) -> usize {
    ((sample_rate as f32 * YIN_WINDOW_SECS) as usize).next_power_of_two()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::tuner::TUNER_WINDOW_SIZE;

    const SR: u32 = 48_000;
    const STD: [i32; 6] = [64, 59, 55, 50, 45, 40];

    /// MIDI note of a fretboard position.
    fn fret_midi(pos: FretPos, open_strings: &[i32; 6]) -> i32 {
        open_strings[(pos.string - 1) as usize] + i32::from(pos.fret)
    }

    /// Plucked-string-like tone: decaying partials with a guitar-ish spectrum.
    fn pluck(midi: i32, len: usize, gain: f32) -> Vec<f32> {
        let f0 = midi_to_hz(midi as f32);
        let partials = [1.0, 0.8, 0.5, 0.45, 0.3, 0.2, 0.15, 0.1];
        (0..len)
            .map(|i| {
                let t = i as f32 / SR as f32;
                let env = (-t * 2.0).exp();
                partials
                    .iter()
                    .enumerate()
                    .map(|(h, a)| {
                        a * (2.0 * std::f32::consts::PI * f0 * (h + 1) as f32 * t + h as f32 * 0.7)
                            .sin()
                    })
                    .sum::<f32>()
                    * env
                    * gain
            })
            .collect()
    }

    fn strum(midis: &[i32]) -> Vec<f32> {
        let len = 16_384;
        let mut out = vec![0.0_f32; len];
        for &m in midis {
            for (o, s) in out.iter_mut().zip(pluck(m, len, 0.05)) {
                *o += s;
            }
        }
        out
    }

    fn analyze(samples: &[f32]) -> PlayedSound {
        let mut a = NoteDetector::new();
        a.push_samples(samples);
        a.analyze_raw(SR)
    }

    #[test]
    fn fret_candidates_for_e4_in_standard_tuning() {
        let c = fret_candidates(64, &STD, 0, MAX_FRET);
        let got: Vec<(u8, u8)> = c.iter().map(|p| (p.string, p.fret)).collect();
        assert_eq!(got, vec![(1, 0), (2, 5), (3, 9), (4, 14), (5, 19)]);
        for p in c {
            assert_eq!(fret_midi(p, &STD), 64);
        }
        assert!(fret_candidates(39, &STD, 0, MAX_FRET).is_empty());
        assert_eq!(
            fret_candidates(39, &TuningPreset::HalfStepDown.open_strings(), 0, MAX_FRET),
            vec![FretPos { string: 6, fret: 0 }]
        );
    }

    #[test]
    fn names() {
        assert_eq!(midi_name(40), "E2");
        assert_eq!(midi_name(61), "C#4");
        let c = ChordGuess {
            root_pc: 0,
            quality: ChordQuality::Major,
            bass_pc: 4,
        };
        assert_eq!(c.name(), "C/E");
        assert_eq!(c.shape(3).name(), "A/C#");
        assert_eq!(c.shape(0), c);
    }

    #[test]
    fn capo_removes_the_positions_behind_it() {
        // E4 with a capo on fret 2: string 1 open is F#4, so only strings 2 to 5 are left.
        let c = fret_candidates(64, &STD, 2, MAX_FRET);
        let got: Vec<(u8, u8)> = c.iter().map(|p| (p.string, p.fret)).collect();
        assert_eq!(got, vec![(2, 5), (3, 9), (4, 14), (5, 19)]);
        // A string left open sounds at the capo.
        assert!(fret_candidates(66, &STD, 2, MAX_FRET).contains(&FretPos { string: 1, fret: 2 }));
    }

    #[test]
    fn single_low_e_is_a_note_not_a_chord() {
        match analyze(&strum(&[40])) {
            PlayedSound::Note { midi, cents, .. } => {
                assert_eq!(midi, 40);
                assert!(cents.abs() < 5.0, "cents {cents}");
            }
            other => panic!("expected E2 note, got {other:?}"),
        }
    }

    #[test]
    fn single_high_notes() {
        for midi in [52, 57, 64, 69, 76, 81] {
            match analyze(&strum(&[midi])) {
                PlayedSound::Note { midi: m, .. } => assert_eq!(m, midi, "{}", midi_name(midi)),
                other => panic!("expected {} got {other:?}", midi_name(midi)),
            }
        }
    }

    #[test]
    fn note_below_the_selected_tuning_keeps_its_octave() {
        // D2 (drop D) while the view is still set to standard tuning.
        let got = analyze(&strum(&[38]));
        assert_eq!(got.label(), "D2");
        assert!(fret_candidates(38, &STD, 0, MAX_FRET).is_empty());
    }

    #[test]
    fn faint_foreign_pitch_does_not_become_the_note() {
        let est = |midi, salience| PitchEstimate {
            midi,
            freq: midi_to_hz(midi as f32),
            salience,
        };
        let got = classify_pitches(&[est(42, 0.05), est(57, 1.0), est(69, 0.4)]);
        assert_eq!(got.label(), "A3");
    }

    #[test]
    fn open_chords() {
        let cases: &[(&[i32], &str)] = &[
            (&[48, 52, 55, 60, 64], "C"),      // open C: C3 E3 G3 C4 E4
            (&[45, 52, 57, 60, 64], "Am"),     // open Am: A2 E3 A3 C4 E4
            (&[40, 47, 52, 55, 59, 64], "Em"), // open Em
            (&[43, 47, 50, 55, 59, 67], "G"),  // open G: G2 B2 D3 G3 B3 G4
            (&[50, 57, 62, 66], "D"),          // open D: D3 A3 D4 F#4
            (&[40, 47, 52], "E5"),             // power chord E5
            (&[45, 52, 57], "A5"),             // power chord A5
            (&[40, 48, 55, 60, 64], "C/E"),    // C with E in the bass
        ];
        for (notes, want) in cases {
            let got = analyze(&strum(notes));
            assert_eq!(got.label(), *want, "notes {notes:?} -> {got:?}");
        }
    }

    #[test]
    fn sevenths_ninths_and_other_chords() {
        let cases: &[(&[i32], &str)] = &[
            (&[40, 47, 50, 56, 59, 64], "E7"),
            (&[48, 52, 55, 59, 64], "Cmaj7"),
            (&[45, 52, 55, 60, 64], "Am7"), // same notes as C6
            (&[47, 53, 59, 62], "Bdim"),
            (&[50, 56, 59, 65], "Ddim7"), // same notes as Fdim7, G#dim7, Bdim7
            (&[47, 53, 57, 62], "Bm7b5"), // same notes as Dm6
            (&[48, 52, 56, 60], "Caug"),  // same notes as Eaug, G#aug
            (&[45, 52, 57, 62, 64], "Asus4"),
            (&[50, 57, 62, 64], "Dsus2"), // same notes as Asus4
            (&[45, 52, 56, 60, 64], "AmM7"),
            (&[45, 52, 55, 62, 64], "A7sus4"),
            (&[48, 52, 55, 62, 64], "Cadd9"),
            (&[45, 52, 57, 61, 66], "A6"),  // same notes as F#m7
            (&[45, 52, 57, 60, 66], "Am6"), // same notes as F#m7b5
            (&[45, 51, 55, 61], "A7b5"),
            (&[45, 53, 55, 61], "A7#5"),
            (&[48, 52, 58, 61], "C7b9"), // ninth chords are usually played without the fifth
            (&[48, 52, 58, 62], "C9"),
            (&[48, 51, 58, 62], "Cm9"),
            (&[48, 52, 59, 62], "Cmaj9"),
        ];
        for (notes, want) in cases {
            let got = analyze(&strum(notes));
            assert_eq!(got.label(), *want, "notes {notes:?} -> {got:?}");
        }
    }

    #[test]
    fn faint_seventh_does_not_rename_a_triad() {
        let est = |midi, salience| PitchEstimate {
            midi,
            freq: midi_to_hz(midi as f32),
            salience,
        };
        let c = [est(48, 1.0), est(52, 0.6), est(55, 0.6)];
        let with_seventh = |s| classify_pitches(&[c[0], c[1], c[2], est(58, s)]).label();
        assert_eq!(with_seventh(0.1), "C");
        assert_eq!(with_seventh(0.4), "C7");
    }

    #[test]
    fn bass_note_survives_a_louder_doubled_octave() {
        // Open C with C3 struck softly under a loud C4: still C, not C/E.
        let mut mix = strum(&[52, 55]);
        for (midi, gain) in [(48, 0.03), (60, 0.09)] {
            for (o, s) in mix.iter_mut().zip(pluck(midi, 16_384, gain)) {
                *o += s;
            }
        }
        assert_eq!(analyze(&mix).label(), "C");
    }

    #[test]
    fn unmatched_notes_are_listed_without_a_chord_name() {
        // C3 + C#3 + D3 cluster: several pitches, no triad or power chord.
        let got = analyze(&strum(&[48, 49, 50]));
        assert!(matches!(got, PlayedSound::Notes { .. }), "{got:?}");
        assert_eq!(got.label(), "N.C.");
        assert!(got.pitches().len() >= 2);
    }

    #[test]
    fn silence_and_debounce() {
        let step = |a: &mut NoteDetector| {
            a.analyze(SR);
            a.current().label()
        };
        let mut a = NoteDetector::new();
        a.push_samples(&vec![0.0; 16_384]);
        assert_eq!(step(&mut a), "--");

        // First non-silent result shows immediately.
        a.push_samples(&strum(&[45, 52, 57, 60, 64]));
        assert_eq!(step(&mut a), "Am");

        // A different chord needs STABLE_FRAMES consistent frames.
        a.push_samples(&strum(&[48, 52, 55, 60, 64]));
        for _ in 1..STABLE_FRAMES {
            assert_eq!(step(&mut a), "Am");
        }
        assert_eq!(step(&mut a), "C");

        // Silence is held briefly, then cleared.
        a.push_samples(&vec![0.0; 16_384]);
        for _ in 1..HOLD_FRAMES {
            assert_eq!(step(&mut a), "C");
        }
        assert_eq!(step(&mut a), "--");
    }

    #[test]
    fn unstable_input_does_not_freeze_an_old_reading() {
        let note = |midi| PlayedSound::Note {
            midi,
            cents: 0.0,
            frequency_hz: 0.0,
        };
        let mut a = NoteDetector::new();
        a.debounce(note(40));
        for i in 0..HOLD_FRAMES as i32 {
            a.debounce(note(50 + i % 2));
        }
        assert_ne!(a.current().pitches(), [40]);
    }

    #[test]
    fn yin_window_matches_the_tuner() {
        assert_eq!(yin_window_len(44_100), TUNER_WINDOW_SIZE);
        assert_eq!(yin_window_len(48_000), TUNER_WINDOW_SIZE);
        assert_eq!(yin_window_len(96_000), 2 * TUNER_WINDOW_SIZE);
    }

    #[test]
    fn works_at_44100_and_96000() {
        for sr in [44_100, 96_000] {
            let f0 = midi_to_hz(57.0);
            let tone: Vec<f32> = (0..16_384)
                .map(|i| 0.2 * (2.0 * std::f32::consts::PI * f0 * i as f32 / sr as f32).sin())
                .collect();
            let mut a = NoteDetector::new();
            a.push_samples(&tone);
            assert_eq!(a.analyze_raw(sr).label(), "A3", "sr {sr}");
        }
    }
}
