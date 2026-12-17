//! YouTube Practice Player integration compliant with YouTube Terms of Service
//! and the official YouTube IFrame Player API.
//!
//! Architecture & Compliance guarantees:
//! - Uses ONLY the official YouTube IFrame Player API inside a visible Windows WebView2 window.
//! - Never extracts, downloads, caches, or re-encodes media streams.
//! - Never captures or reroutes WebView2 audio; YouTube audio plays through standard Windows
//!   WASAPI shared mode while Amp-rs DSP remains lock-free and independent.
//! - Enforces a compliant minimum visible window size and automatically pauses playback whenever
//!   the player window is closed/hidden (no background audio-only playback).

pub mod session;
pub mod url;
pub mod webview;

