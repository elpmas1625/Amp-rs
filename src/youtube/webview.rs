//! Native Windows WebView2 sub-window hosting the official YouTube IFrame Player API.
//!
//! Runs on a dedicated STA worker thread so it never blocks `eframe`'s UI event loop
//! and never touches Amp-rs's lock-free ASIO/WASAPI audio callback threads.

use std::borrow::Cow;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::JoinHandle;

use anyhow::{Result, anyhow};
use serde::Deserialize;
use tracing::{error, info, warn};

use crate::youtube::session::{
    DEFAULT_PLAYER_HEIGHT, DEFAULT_PLAYER_WIDTH, MIN_PLAYER_HEIGHT, MIN_PLAYER_WIDTH,
    PlayerLifecycleState,
};

/// Minimal HTML page that mounts ONLY the official YouTube IFrame Player API.
///
/// Compliance notes:
/// - Full-viewport responsive container (`100vw x 100vh`) with no overlays or UI tampering.
/// - Official YouTube player branding, controls, and ads remain completely intact.
/// - `referrerpolicy="strict-origin-when-cross-origin"` ensures valid client identity headers.
const YOUTUBE_PLAYER_HTML: &str = r#"<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1.0" />
  <meta name="referrer" content="strict-origin-when-cross-origin" />
  <title>Amp-rs — YouTube Practice Player</title>
  <style>
    html, body {
      margin: 0;
      padding: 0;
      width: 100%;
      height: 100%;
      overflow: hidden;
      background: #0d0f14;
      color: #c8d0dc;
      font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif;
    }
    #stage {
      position: relative;
      width: 100vw;
      height: 100vh;
    }
    #player {
      width: 100%;
      height: 100%;
    }
    #placeholder {
      position: absolute;
      inset: 0;
      display: flex;
      flex-direction: column;
      align-items: center;
      justify-content: center;
      gap: 10px;
      padding: 24px;
      text-align: center;
      background: #0d0f14;
    }
    #placeholder.hidden {
      display: none;
    }
    .title {
      font-size: 16px;
      font-weight: 600;
      color: #f0f4f8;
    }
    .hint {
      font-size: 13px;
      color: #8b95a5;
      max-width: 440px;
      line-height: 1.5;
    }
  </style>
</head>
<body>
  <div id="stage">
    <div id="player"></div>
    <div id="placeholder">
      <div class="title">Amp-rs YouTube Practice Player</div>
      <div class="hint">
        Paste a YouTube URL or Video ID in the Amp-rs YouTube Practice panel and click Load.
        Videos play via the official YouTube IFrame Player API.
      </div>
    </div>
  </div>

  <script>
    (function () {
      let player = null;
      let apiReady = false;
      let playerReady = false;
      let currentVideoId = null;
      let pendingLoad = null;
      let pendingRate = null;
      let pendingVolume = null;
      let pendingMuted = null;
      let pollTimer = null;

      function post(msg) {
        try {
          if (window.ipc && typeof window.ipc.postMessage === "function") {
            window.ipc.postMessage(JSON.stringify(msg));
          }
        } catch (_) {}
      }

      function emitState() {
        if (!player || !playerReady) return;
        try {
          const state = typeof player.getPlayerState === "function" ? player.getPlayerState() : -1;
          const currentTime = typeof player.getCurrentTime === "function" ? player.getCurrentTime() : 0;
          const duration = typeof player.getDuration === "function" ? player.getDuration() : 0;
          const playbackRate = typeof player.getPlaybackRate === "function" ? player.getPlaybackRate() : 1.0;
          const availableRates = typeof player.getAvailablePlaybackRates === "function"
            ? player.getAvailablePlaybackRates()
            : [0.5, 0.75, 1.0, 1.25, 1.5];
          const volume = typeof player.getVolume === "function" ? Math.round(player.getVolume()) : 80;
          const muted = typeof player.isMuted === "function" ? Boolean(player.isMuted()) : false;
          const data = typeof player.getVideoData === "function" ? player.getVideoData() : null;
          const title = data && typeof data.title === "string" ? data.title : "";
          const vid = (data && typeof data.video_id === "string" && data.video_id)
            ? data.video_id
            : (currentVideoId || "");

          post({
            type: "state",
            state: Number.isFinite(state) ? state : -1,
            currentTime: Number.isFinite(currentTime) ? currentTime : 0,
            duration: Number.isFinite(duration) ? duration : 0,
            playbackRate: Number.isFinite(playbackRate) ? playbackRate : 1.0,
            availableRates: Array.isArray(availableRates) ? availableRates : [1.0],
            volume: Number.isFinite(volume) ? volume : 80,
            muted: muted,
            videoId: vid,
            title: title
          });
        } catch (_) {}
      }

      function ensurePollTimer() {
        if (pollTimer !== null) return;
        pollTimer = setInterval(emitState, 200);
      }

      function applyPendingSettings() {
        if (!player || !playerReady) return;
        try {
          if (pendingVolume !== null) {
            player.setVolume(pendingVolume);
            pendingVolume = null;
          }
          if (pendingMuted !== null) {
            if (pendingMuted) player.mute();
            else player.unMute();
            pendingMuted = null;
          }
          if (pendingRate !== null) {
            player.setPlaybackRate(pendingRate);
            pendingRate = null;
          }
        } catch (_) {}
      }

      function createOrLoad(videoId, autoplay) {
        currentVideoId = videoId;
        const placeholder = document.getElementById("placeholder");
        if (placeholder) placeholder.classList.add("hidden");

        if (!apiReady) {
          pendingLoad = { videoId, autoplay };
          return;
        }

        if (!player) {
          playerReady = false;
          player = new YT.Player("player", {
            width: "100%",
            height: "100%",
            videoId: videoId,
            playerVars: {
              enablejsapi: 1,
              origin: window.location.origin,
              playsinline: 1,
              rel: 0,
              fs: 1,
              autoplay: autoplay ? 1 : 0
            },
            events: {
              onReady: function (ev) {
                playerReady = true;
                try {
                  const iframe = ev.target.getIframe();
                  if (iframe) {
                    iframe.setAttribute("referrerpolicy", "strict-origin-when-cross-origin");
                  }
                } catch (_) {}
                applyPendingSettings();
                ensurePollTimer();
                post({ type: "ready" });
                emitState();
              },
              onStateChange: function () {
                emitState();
              },
              onPlaybackRateChange: function () {
                emitState();
              },
              onError: function (ev) {
                post({ type: "error", code: typeof ev.data === "number" ? ev.data : -1 });
              }
            }
          });
        } else if (playerReady) {
          if (autoplay) {
            player.loadVideoById(videoId);
          } else {
            player.cueVideoById(videoId);
          }
          applyPendingSettings();
          emitState();
        } else {
          pendingLoad = { videoId, autoplay };
        }
      }

      window.onYouTubeIframeAPIReady = function () {
        apiReady = true;
        if (pendingLoad) {
          const req = pendingLoad;
          pendingLoad = null;
          createOrLoad(req.videoId, req.autoplay);
        } else {
          post({ type: "api_ready" });
        }
      };

      window.ampYoutube = {
        loadVideo: function (videoId, autoplay) {
          createOrLoad(videoId, Boolean(autoplay));
        },
        play: function () {
          if (player && playerReady) {
            player.playVideo();
            emitState();
          }
        },
        pause: function () {
          if (player && playerReady) {
            player.pauseVideo();
            emitState();
          }
        },
        seekTo: function (seconds) {
          if (player && playerReady && Number.isFinite(seconds)) {
            player.seekTo(Math.max(0, seconds), true);
            emitState();
          }
        },
        setPlaybackRate: function (rate) {
          if (!Number.isFinite(rate)) return;
          if (player && playerReady) {
            player.setPlaybackRate(rate);
            emitState();
          } else {
            pendingRate = rate;
          }
        },
        setVolume: function (volume) {
          if (!Number.isFinite(volume)) return;
          const clamped = Math.max(0, Math.min(100, Math.round(volume)));
          if (player && playerReady) {
            player.setVolume(clamped);
            emitState();
          } else {
            pendingVolume = clamped;
          }
        },
        setMuted: function (muted) {
          const flag = Boolean(muted);
          if (player && playerReady) {
            if (flag) player.mute();
            else player.unMute();
            emitState();
          } else {
            pendingMuted = flag;
          }
        },
        syncNow: function () {
          emitState();
        }
      };

      const tag = document.createElement("script");
      tag.src = "https://www.youtube.com/iframe_api";
      tag.async = true;
      tag.onerror = function () {
        post({ type: "script_error", message: "Failed to load official YouTube IFrame Player API. Check your internet connection." });
      };
      document.head.appendChild(tag);
    })();
  </script>
</body>
</html>
"#;

/// Events emitted by the WebView2 YouTube player window back to the main UI thread.
#[derive(Debug, Clone)]
pub enum WebViewEvent {
    WindowOpened,
    WindowClosed,
    PlayerReady,
    StateUpdate {
        lifecycle: PlayerLifecycleState,
        current_time_secs: f64,
        duration_secs: f64,
        playback_rate: f32,
        available_rates: Vec<f32>,
        volume: u8,
        muted: bool,
        video_id: Option<String>,
        title: Option<String>,
    },
    YoutubeError(i32),
    RuntimeError(String),
}

/// Commands sent from the main UI thread to the WebView2 worker thread.
#[derive(Debug, Clone)]
pub enum WebViewCommand {
    Show,
    HideAndPause,
    LoadVideo { video_id: String, autoplay: bool },
    Play,
    Pause,
    SeekTo(f64),
    SetPlaybackRate(f32),
    SetVolume(u8),
    SetMuted(bool),
    Shutdown,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum IpcMessage {
    ApiReady,
    Ready,
    State {
        state: i32,
        #[serde(rename = "currentTime")]
        current_time: f64,
        duration: f64,
        #[serde(rename = "playbackRate")]
        playback_rate: f32,
        #[serde(rename = "availableRates", default)]
        available_rates: Vec<f32>,
        volume: i32,
        muted: bool,
        #[serde(rename = "videoId", default)]
        video_id: String,
        #[serde(default)]
        title: String,
    },
    Error {
        code: i32,
    },
    ScriptError {
        message: String,
    },
}

fn webview_user_data_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(local).join("Amp-rs").join("WebView2"));
        }
        None
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Builds the safe JavaScript snippet for a given `WebViewCommand`.
fn command_to_js(cmd: &WebViewCommand) -> Option<String> {
    match cmd {
        WebViewCommand::LoadVideo { video_id, autoplay } => {
            // `video_id` is validated to ASCII `[A-Za-z0-9_-]{11}`, and we still JSON-encode it.
            let encoded = serde_json::to_string(video_id).ok()?;
            Some(format!(
                "window.ampYoutube && window.ampYoutube.loadVideo({encoded}, {});",
                if *autoplay { "true" } else { "false" }
            ))
        }
        WebViewCommand::Play => Some("window.ampYoutube && window.ampYoutube.play();".to_string()),
        WebViewCommand::Pause | WebViewCommand::HideAndPause => {
            Some("window.ampYoutube && window.ampYoutube.pause();".to_string())
        }
        WebViewCommand::SeekTo(secs) => {
            let s = if secs.is_finite() && *secs > 0.0 {
                *secs
            } else {
                0.0
            };
            Some(format!(
                "window.ampYoutube && window.ampYoutube.seekTo({s:.3});"
            ))
        }
        WebViewCommand::SetPlaybackRate(rate) => {
            let r = if rate.is_finite() {
                rate.clamp(0.25, 2.0)
            } else {
                1.0
            };
            Some(format!(
                "window.ampYoutube && window.ampYoutube.setPlaybackRate({r:.2});"
            ))
        }
        WebViewCommand::SetVolume(vol) => {
            let v = (*vol).min(100);
            Some(format!(
                "window.ampYoutube && window.ampYoutube.setVolume({v});"
            ))
        }
        WebViewCommand::SetMuted(muted) => Some(format!(
            "window.ampYoutube && window.ampYoutube.setMuted({});",
            if *muted { "true" } else { "false" }
        )),
        WebViewCommand::Show | WebViewCommand::Shutdown => None,
    }
}

/// Handle to the lazily-spawned WebView2 YouTube Player sub-window.
pub struct YoutubeWebViewHost {
    proxy: tao::event_loop::EventLoopProxy<WebViewCommand>,
    event_rx: Receiver<WebViewEvent>,
    thread: Option<JoinHandle<()>>,
}

impl YoutubeWebViewHost {
    /// Spawns the dedicated WebView2 sub-window thread and waits for initialization.
    pub fn spawn() -> Result<Self> {
        let (event_tx, event_rx) = mpsc::channel::<WebViewEvent>();
        let (init_tx, init_rx) =
            mpsc::sync_channel::<Result<tao::event_loop::EventLoopProxy<WebViewCommand>>>(1);

        let thread = std::thread::Builder::new()
            .name("amp-rs-youtube-webview".to_string())
            .spawn(move || {
                run_webview_thread(init_tx, event_tx);
            })
            .map_err(|err| anyhow!("Failed to spawn YouTube WebView thread: {err}"))?;

        let proxy = init_rx
            .recv()
            .map_err(|_| anyhow!("YouTube WebView thread exited before initializing"))??;

        Ok(Self {
            proxy,
            event_rx,
            thread: Some(thread),
        })
    }

    pub fn send(&self, cmd: WebViewCommand) -> bool {
        self.proxy.send_event(cmd).is_ok()
    }

    pub fn drain_events(&self) -> Vec<WebViewEvent> {
        let mut out = Vec::new();
        while let Ok(ev) = self.event_rx.try_recv() {
            out.push(ev);
        }
        out
    }

    pub fn shutdown(&mut self) {
        let _ = self.proxy.send_event(WebViewCommand::Shutdown);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for YoutubeWebViewHost {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(windows)]
fn build_event_loop() -> tao::event_loop::EventLoop<WebViewCommand> {
    use tao::platform::windows::EventLoopBuilderExtWindows;
    tao::event_loop::EventLoopBuilder::<WebViewCommand>::with_user_event()
        .with_any_thread(true)
        .build()
}

#[cfg(not(windows))]
fn build_event_loop() -> tao::event_loop::EventLoop<WebViewCommand> {
    tao::event_loop::EventLoopBuilder::<WebViewCommand>::with_user_event().build()
}

fn run_webview_thread(
    init_tx: mpsc::SyncSender<Result<tao::event_loop::EventLoopProxy<WebViewCommand>>>,
    event_tx: Sender<WebViewEvent>,
) {
    use tao::dpi::LogicalSize;
    use tao::event::{Event, WindowEvent};
    use tao::event_loop::ControlFlow;
    #[cfg(windows)]
    use tao::platform::windows::WindowBuilderExtWindows;
    use tao::window::WindowBuilder;
    #[cfg(windows)]
    use wry::WebViewBuilderExtWindows;
    use wry::{WebContext, WebViewBuilder};

    info!("Initializing YouTube Practice Player WebView2 thread");
    let event_loop = build_event_loop();
    let proxy = event_loop.create_proxy();

    // Use a distinct Win32 window class name so tao does NOT collide with eframe/winit's
    // default "Window Class" registration (which would route tao's WM_NCCREATE into winit's
    // WndProc and cause a 0xc0000005 access violation).
    let window_builder = WindowBuilder::new()
        .with_title("Amp-rs — YouTube Practice Player")
        .with_inner_size(LogicalSize::new(
            DEFAULT_PLAYER_WIDTH,
            DEFAULT_PLAYER_HEIGHT,
        ))
        .with_min_inner_size(LogicalSize::new(MIN_PLAYER_WIDTH, MIN_PLAYER_HEIGHT))
        .with_visible(true);
    #[cfg(windows)]
    let window_builder = window_builder.with_window_classname("AmpRsYouTubePracticePlayerWindow");

    let window = match window_builder.build(&event_loop) {
        Ok(w) => w,
        Err(err) => {
            error!(error = %err, "Failed to create YouTube player window");
            let _ = init_tx.send(Err(anyhow!(
                "Failed to create YouTube player window: {err}"
            )));
            return;
        }
    };

    let mut web_context = WebContext::new(webview_user_data_dir());
    let ipc_tx = event_tx.clone();

    let webview = match WebViewBuilder::new_with_web_context(&mut web_context)
        .with_custom_protocol("amprs".into(), |_webview_id, _request| {
            wry::http::Response::builder()
                .status(200)
                .header(wry::http::header::CONTENT_TYPE, "text/html; charset=utf-8")
                .header("Referrer-Policy", "strict-origin-when-cross-origin")
                .body(Cow::Borrowed(YOUTUBE_PLAYER_HTML.as_bytes()))
                .unwrap_or_else(|_| {
                    wry::http::Response::new(Cow::Borrowed(YOUTUBE_PLAYER_HTML.as_bytes()))
                })
        })
        .with_https_scheme(true)
        .with_autoplay(true)
        .with_ipc_handler(move |request| {
            let body = request.body();
            match serde_json::from_str::<IpcMessage>(body) {
                Ok(IpcMessage::ApiReady) => {}
                Ok(IpcMessage::Ready) => {
                    let _ = ipc_tx.send(WebViewEvent::PlayerReady);
                }
                Ok(IpcMessage::State {
                    state,
                    current_time,
                    duration,
                    playback_rate,
                    available_rates,
                    volume,
                    muted,
                    video_id,
                    title,
                }) => {
                    let _ = ipc_tx.send(WebViewEvent::StateUpdate {
                        lifecycle: PlayerLifecycleState::from_yt_code(state),
                        current_time_secs: if current_time.is_finite() && current_time >= 0.0 {
                            current_time
                        } else {
                            0.0
                        },
                        duration_secs: if duration.is_finite() && duration >= 0.0 {
                            duration
                        } else {
                            0.0
                        },
                        playback_rate: if playback_rate.is_finite() && playback_rate > 0.0 {
                            playback_rate
                        } else {
                            1.0
                        },
                        available_rates: available_rates
                            .into_iter()
                            .filter(|r| r.is_finite() && *r > 0.0)
                            .collect(),
                        volume: volume.clamp(0, 100) as u8,
                        muted,
                        video_id: if video_id.trim().is_empty() {
                            None
                        } else {
                            Some(video_id)
                        },
                        title: if title.trim().is_empty() {
                            None
                        } else {
                            Some(title)
                        },
                    });
                }
                Ok(IpcMessage::Error { code }) => {
                    let _ = ipc_tx.send(WebViewEvent::YoutubeError(code));
                }
                Ok(IpcMessage::ScriptError { message }) => {
                    let _ = ipc_tx.send(WebViewEvent::RuntimeError(message));
                }
                Err(err) => {
                    warn!(error = %err, "Ignored malformed YouTube WebView IPC payload");
                }
            }
        })
        .with_url("https://amprs.localhost/index.html")
        .build(&window)
    {
        Ok(wv) => wv,
        Err(err) => {
            let _ = init_tx.send(Err(anyhow!(
                "Failed to initialize WebView2 (ensure Microsoft Edge WebView2 Runtime is installed): {err}"
            )));
            return;
        }
    };

    info!("YouTube Practice Player WebView2 window initialized");
    let _ = event_tx.send(WebViewEvent::WindowOpened);
    if init_tx.send(Ok(proxy)).is_err() {
        return;
    }

    let mut webview_opt = Some(webview);
    let mut window_opt = Some(window);

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;

        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                // Pause immediately before hiding so audio-only background playback never occurs.
                if let Some(ref wv) = webview_opt {
                    let _ = wv.evaluate_script("window.ampYoutube && window.ampYoutube.pause();");
                }
                if let Some(ref win) = window_opt {
                    win.set_visible(false);
                }
                let _ = event_tx.send(WebViewEvent::WindowClosed);
            }
            Event::UserEvent(cmd) => match cmd {
                WebViewCommand::Show => {
                    if let Some(ref win) = window_opt {
                        win.set_visible(true);
                        win.set_focus();
                    }
                    let _ = event_tx.send(WebViewEvent::WindowOpened);
                }
                WebViewCommand::HideAndPause => {
                    if let Some(ref wv) = webview_opt {
                        let _ =
                            wv.evaluate_script("window.ampYoutube && window.ampYoutube.pause();");
                    }
                    if let Some(ref win) = window_opt {
                        win.set_visible(false);
                    }
                    let _ = event_tx.send(WebViewEvent::WindowClosed);
                }
                WebViewCommand::Shutdown => {
                    if let Some(ref wv) = webview_opt {
                        let _ =
                            wv.evaluate_script("window.ampYoutube && window.ampYoutube.pause();");
                    }
                    webview_opt.take();
                    window_opt.take();
                    *control_flow = ControlFlow::Exit;
                }
                other => {
                    if let Some(js) = command_to_js(&other)
                        && let Some(ref wv) = webview_opt
                        && let Err(err) = wv.evaluate_script(&js)
                    {
                        error!(error = %err, "Failed to evaluate YouTube player script");
                        let _ = event_tx.send(WebViewEvent::RuntimeError(format!(
                            "WebView script error: {err}"
                        )));
                    }
                }
            },
            _ => {}
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_expected_js_for_commands() {
        let js = command_to_js(&WebViewCommand::LoadVideo {
            video_id: "dQw4w9WgXcQ".into(),
            autoplay: true,
        })
        .unwrap();
        assert!(js.contains("loadVideo(\"dQw4w9WgXcQ\", true)"));

        assert!(
            command_to_js(&WebViewCommand::Play)
                .unwrap()
                .contains("play()")
        );
        assert!(
            command_to_js(&WebViewCommand::Pause)
                .unwrap()
                .contains("pause()")
        );
        assert!(
            command_to_js(&WebViewCommand::HideAndPause)
                .unwrap()
                .contains("pause()")
        );
        assert!(
            command_to_js(&WebViewCommand::SeekTo(12.5))
                .unwrap()
                .contains("seekTo(12.500)")
        );
        assert!(
            command_to_js(&WebViewCommand::SetPlaybackRate(0.75))
                .unwrap()
                .contains("setPlaybackRate(0.75)")
        );
        assert!(
            command_to_js(&WebViewCommand::SetVolume(150))
                .unwrap()
                .contains("setVolume(100)")
        );
        assert!(
            command_to_js(&WebViewCommand::SetMuted(true))
                .unwrap()
                .contains("setMuted(true)")
        );
    }

    #[test]
    fn embedded_html_uses_official_iframe_api_and_strict_referrer_policy() {
        assert!(YOUTUBE_PLAYER_HTML.contains("https://www.youtube.com/iframe_api"));
        assert!(YOUTUBE_PLAYER_HTML.contains("strict-origin-when-cross-origin"));
        assert!(YOUTUBE_PLAYER_HTML.contains("new YT.Player"));
    }
}
