//! Practice session state, A-B loop controller, bookmarks/history metadata, and
//! internal transport bus for future Recording/Playback synchronization.

use std::sync::{Arc, Mutex, mpsc};

use serde::{Deserialize, Serialize};

use crate::youtube::url::canonical_watch_url;

/// Minimum inner size of the YouTube player window (comfortably above YouTube's 200x200px rule).
pub const MIN_PLAYER_WIDTH: u32 = 480;
pub const MIN_PLAYER_HEIGHT: u32 = 270;

/// Default inner size of the YouTube player window (16:9 aspect ratio).
pub const DEFAULT_PLAYER_WIDTH: u32 = 800;
pub const DEFAULT_PLAYER_HEIGHT: u32 = 450;

/// Standard playback rate presets supported by the official YouTube IFrame Player API.
pub const PLAYBACK_RATE_PRESETS: &[f32] = &[0.5, 0.75, 0.85, 1.0, 1.25, 1.5];

/// Maximum number of recent YouTube videos kept in local history.
pub const MAX_HISTORY_ENTRIES: usize = 15;

/// Minimum valid separation (in seconds) between A and B loop points.
const MIN_AB_LOOP_SPAN_SECS: f64 = 0.25;

/// Lifecycle states reported by the official YouTube IFrame Player API (`YT.PlayerState`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PlayerLifecycleState {
    #[default]
    Closed,
    Unstarted,
    Ended,
    Playing,
    Paused,
    Buffering,
    Cued,
    Error,
}

impl PlayerLifecycleState {
    /// Converts a YouTube IFrame API numeric state code into a typed enum.
    pub fn from_yt_code(code: i32) -> Self {
        match code {
            -1 => Self::Unstarted,
            0 => Self::Ended,
            1 => Self::Playing,
            2 => Self::Paused,
            3 => Self::Buffering,
            5 => Self::Cued,
            _ => Self::Unstarted,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Closed => "CLOSED",
            Self::Unstarted => "READY",
            Self::Ended => "ENDED",
            Self::Playing => "PLAYING",
            Self::Paused => "PAUSED",
            Self::Buffering => "BUFFERING",
            Self::Cued => "CUED",
            Self::Error => "ERROR",
        }
    }

    pub fn is_playing(self) -> bool {
        matches!(self, Self::Playing | Self::Buffering)
    }
}

/// A-B repeat section state. Loops via the official IFrame API `seekTo(point_a, true)`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct AbLoopState {
    pub point_a: Option<f64>,
    pub point_b: Option<f64>,
    pub enabled: bool,
}

impl AbLoopState {
    pub fn set_a(&mut self, time_secs: f64) {
        let a = sanitize_time(time_secs);
        self.point_a = Some(a);
        if let Some(b) = self.point_b
            && b <= a + MIN_AB_LOOP_SPAN_SECS
        {
            self.point_b = None;
            self.enabled = false;
        }
    }

    pub fn set_b(&mut self, time_secs: f64) {
        let b = sanitize_time(time_secs);
        let a = self.point_a.unwrap_or(0.0);
        if b <= a + MIN_AB_LOOP_SPAN_SECS {
            return;
        }
        self.point_a = Some(a);
        self.point_b = Some(b);
        self.enabled = true;
    }

    pub fn clear(&mut self) {
        self.point_a = None;
        self.point_b = None;
        self.enabled = false;
    }

    pub fn is_valid(&self) -> bool {
        matches!((self.point_a, self.point_b), (Some(a), Some(b)) if b > a + MIN_AB_LOOP_SPAN_SECS)
    }

    /// Returns `Some(point_a)` when the loop is enabled, valid, and `current_time` reached `point_b`.
    pub fn loop_target(&self, current_time_secs: f64) -> Option<f64> {
        if !self.enabled {
            return None;
        }
        let (a, b) = (self.point_a?, self.point_b?);
        if b > a + MIN_AB_LOOP_SPAN_SECS && current_time_secs >= b {
            Some(a)
        } else {
            None
        }
    }

    /// Returns the preferred restart point (`point_a` when loop is active, otherwise `0.0`).
    pub fn restart_position(&self) -> f64 {
        if self.enabled
            && let Some(a) = self.point_a
        {
            return a;
        }
        0.0
    }
}

/// Lightweight local metadata for YouTube history / bookmarks.
/// Stores ONLY video ID, canonical URL, and display title — never media streams or audio.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct YoutubeEntry {
    pub video_id: String,
    pub url: String,
    pub title: Option<String>,
}

impl YoutubeEntry {
    pub fn new(video_id: impl Into<String>, title: Option<String>) -> Self {
        let video_id = video_id.into();
        let url = canonical_watch_url(&video_id);
        Self {
            video_id,
            url,
            title,
        }
    }

    pub fn display_label(&self) -> String {
        match self.title.as_deref() {
            Some(t) if !t.trim().is_empty() => t.trim().to_string(),
            _ => self.video_id.clone(),
        }
    }
}

/// Pushes or promotes `entry` to the front of `history`, deduplicating by `video_id`
/// and capping length at `max_len`.
pub fn record_history_entry(history: &mut Vec<YoutubeEntry>, entry: YoutubeEntry, max_len: usize) {
    if let Some(pos) = history.iter().position(|e| e.video_id == entry.video_id) {
        let existing = history.remove(pos);
        let merged = YoutubeEntry {
            video_id: entry.video_id,
            url: entry.url,
            title: entry.title.or(existing.title),
        };
        history.insert(0, merged);
    } else {
        history.insert(0, entry);
    }
    history.truncate(max_len);
}

/// Toggles a video entry in `bookmarks`. Returns `true` if added, `false` if removed.
pub fn toggle_bookmark(bookmarks: &mut Vec<YoutubeEntry>, entry: YoutubeEntry) -> bool {
    if let Some(pos) = bookmarks.iter().position(|e| e.video_id == entry.video_id) {
        bookmarks.remove(pos);
        false
    } else {
        bookmarks.insert(0, entry);
        true
    }
}

/// Updates the title of any matching `video_id` entry in a list.
pub fn update_entry_title(entries: &mut [YoutubeEntry], video_id: &str, title: &str) -> bool {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        return false;
    }
    let mut changed = false;
    for entry in entries.iter_mut() {
        if entry.video_id == video_id && entry.title.as_deref() != Some(trimmed) {
            entry.title = Some(trimmed.to_string());
            changed = true;
        }
    }
    changed
}

/// Transport commands accepted by the YouTube practice session controller.
/// Designed so both the GUI and a future Recording/Playback feature can drive playback.
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq)]
pub enum PracticeTransportCommand {
    LoadVideo { video_id: String, autoplay: bool },
    Play,
    Pause,
    TogglePlayPause,
    SeekTo(f64),
    Restart,
    SetPlaybackRate(f32),
    SetVolume(u8),
    SetMuted(bool),
    OpenWindow,
    CloseWindow,
}

/// Thread-safe snapshot of the current YouTube practice player state.
#[derive(Debug, Clone, PartialEq)]
pub struct PracticePlaybackSnapshot {
    pub window_open: bool,
    pub video_id: Option<String>,
    pub video_title: Option<String>,
    pub lifecycle: PlayerLifecycleState,
    pub current_time_secs: f64,
    pub duration_secs: f64,
    pub playback_rate: f32,
    pub available_rates: Vec<f32>,
    pub volume: u8,
    pub muted: bool,
    pub ab_loop: AbLoopState,
    pub last_error: Option<String>,
}

impl Default for PracticePlaybackSnapshot {
    fn default() -> Self {
        Self {
            window_open: false,
            video_id: None,
            video_title: None,
            lifecycle: PlayerLifecycleState::Closed,
            current_time_secs: 0.0,
            duration_secs: 0.0,
            playback_rate: 1.0,
            available_rates: PLAYBACK_RATE_PRESETS.to_vec(),
            volume: 80,
            muted: false,
            ab_loop: AbLoopState::default(),
            last_error: None,
        }
    }
}

/// Integration handle for external subsystems (e.g. a future Recording/Playback feature)
/// to observe YouTube playback state and trigger synchronized transport actions.
#[allow(dead_code)]
#[derive(Clone)]
pub struct PracticeSessionHandle {
    snapshot: Arc<Mutex<PracticePlaybackSnapshot>>,
    cmd_tx: mpsc::Sender<PracticeTransportCommand>,
}

#[allow(dead_code)]
impl PracticeSessionHandle {
    /// Returns a cloned snapshot of the latest playback state.
    pub fn snapshot(&self) -> PracticePlaybackSnapshot {
        self.snapshot
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    /// Sends a transport command to the YouTube practice player.
    pub fn send(&self, cmd: PracticeTransportCommand) -> bool {
        self.cmd_tx.send(cmd).is_ok()
    }

    pub fn play(&self) -> bool {
        self.send(PracticeTransportCommand::Play)
    }

    pub fn pause(&self) -> bool {
        self.send(PracticeTransportCommand::Pause)
    }

    pub fn restart(&self) -> bool {
        self.send(PracticeTransportCommand::Restart)
    }

    pub fn seek_to(&self, seconds: f64) -> bool {
        self.send(PracticeTransportCommand::SeekTo(sanitize_time(seconds)))
    }
}

/// Owner side of the practice session bus held by the GUI application.
pub struct PracticeSessionBus {
    snapshot: Arc<Mutex<PracticePlaybackSnapshot>>,
    cmd_tx: mpsc::Sender<PracticeTransportCommand>,
    cmd_rx: mpsc::Receiver<PracticeTransportCommand>,
}

impl PracticeSessionBus {
    pub fn new(initial: PracticePlaybackSnapshot) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel();
        Self {
            snapshot: Arc::new(Mutex::new(initial)),
            cmd_tx,
            cmd_rx,
        }
    }

    /// Creates a cloneable handle for another subsystem (e.g. recorder) to observe & control playback.
    pub fn handle(&self) -> PracticeSessionHandle {
        PracticeSessionHandle {
            snapshot: Arc::clone(&self.snapshot),
            cmd_tx: self.cmd_tx.clone(),
        }
    }

    /// Publishes the latest state snapshot to observers.
    pub fn publish_snapshot(&self, state: &PracticePlaybackSnapshot) {
        if let Ok(mut guard) = self.snapshot.lock() {
            *guard = state.clone();
        }
    }

    /// Drains pending transport commands queued by external subsystems.
    pub fn drain_commands(&self) -> Vec<PracticeTransportCommand> {
        let mut cmds = Vec::new();
        while let Ok(cmd) = self.cmd_rx.try_recv() {
            cmds.push(cmd);
        }
        cmds
    }
}

/// Maps YouTube IFrame Player API `onError` numeric codes to human-readable messages.
pub fn describe_youtube_error(code: i32) -> String {
    match code {
        2 => "Invalid video ID or request parameter (YouTube Error 2).".to_string(),
        5 => "HTML5 player error in WebView2 (YouTube Error 5).".to_string(),
        100 => "Video not found or marked private (YouTube Error 100).".to_string(),
        101 | 150 => {
            "The video owner does not allow embedded playback (YouTube Error 101/150).".to_string()
        }
        153 => {
            "YouTube rejected the embedded player client identity (Error 153). Try reopening the player."
                .to_string()
        }
        other => format!("YouTube player reported error code {other}."),
    }
}

fn sanitize_time(t: f64) -> f64 {
    if t.is_finite() && t > 0.0 { t } else { 0.0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ab_loop_validates_and_triggers_seek_back() {
        let mut ab = AbLoopState::default();
        assert!(!ab.is_valid());
        assert_eq!(ab.loop_target(10.0), None);

        ab.set_a(12.0);
        assert!(!ab.is_valid());
        assert_eq!(ab.restart_position(), 0.0);

        // Setting B <= A is ignored
        ab.set_b(12.1);
        assert!(!ab.is_valid());

        // Setting B > A enables loop automatically
        ab.set_b(25.0);
        assert!(ab.is_valid());
        assert!(ab.enabled);
        assert_eq!(ab.restart_position(), 12.0);
        assert_eq!(ab.loop_target(24.9), None);
        assert_eq!(ab.loop_target(25.0), Some(12.0));
        assert_eq!(ab.loop_target(26.2), Some(12.0));

        // Moving A past B clears B and disables loop
        ab.set_a(30.0);
        assert_eq!(ab.point_b, None);
        assert!(!ab.enabled);
    }

    #[test]
    fn history_deduplicates_promotes_and_caps() {
        let mut history = Vec::new();
        record_history_entry(&mut history, YoutubeEntry::new("aaaaaaaaaaa", None), 3);
        record_history_entry(
            &mut history,
            YoutubeEntry::new("bbbbbbbbbbb", Some("Backing Track B".into())),
            3,
        );
        record_history_entry(&mut history, YoutubeEntry::new("ccccccccccc", None), 3);
        record_history_entry(&mut history, YoutubeEntry::new("ddddddddddd", None), 3);

        assert_eq!(history.len(), 3);
        assert_eq!(history[0].video_id, "ddddddddddd");
        assert_eq!(history[2].video_id, "bbbbbbbbbbb");

        // Re-loading B promotes it to top and preserves its existing title if new title is None
        record_history_entry(&mut history, YoutubeEntry::new("bbbbbbbbbbb", None), 3);
        assert_eq!(history[0].video_id, "bbbbbbbbbbb");
        assert_eq!(history[0].title.as_deref(), Some("Backing Track B"));
    }

    #[test]
    fn session_bus_delivers_commands_and_publishes_snapshots() {
        let mut state = PracticePlaybackSnapshot {
            video_id: Some("dQw4w9WgXcQ".into()),
            lifecycle: PlayerLifecycleState::Playing,
            ..Default::default()
        };

        let bus = PracticeSessionBus::new(state.clone());
        let handle = bus.handle();

        assert_eq!(handle.snapshot().video_id.as_deref(), Some("dQw4w9WgXcQ"));
        assert!(handle.pause());
        assert!(handle.restart());
        assert!(handle.seek_to(42.5));

        let cmds = bus.drain_commands();
        assert_eq!(
            cmds,
            vec![
                PracticeTransportCommand::Pause,
                PracticeTransportCommand::Restart,
                PracticeTransportCommand::SeekTo(42.5),
            ]
        );

        state.lifecycle = PlayerLifecycleState::Paused;
        bus.publish_snapshot(&state);
        assert_eq!(handle.snapshot().lifecycle, PlayerLifecycleState::Paused);
    }
}
