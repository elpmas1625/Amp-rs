//! Tab Player: a separate WebView2 window that shows and plays alphaTex guitar tabs with
//! the bundled alphaTab library.
//!
//! - Works offline: the page, alphaTab, its music font and soundfont are embedded in the
//!   executable and served through a custom protocol.
//! - The tab plays on its own tempo with alphaTab's synthesizer through the standard Windows
//!   audio output, independent of the real-time guitar DSP.
//! - The notes of the beat being played are sent back so the main window can show them.
//!
//! Like the YouTube player, the window runs on its own thread with its own `tao` event loop.

use std::borrow::Cow;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::JoinHandle;

use anyhow::{Result, anyhow};
use serde::Deserialize;
use tracing::{error, info, warn};

const TAB_PLAYER_HTML: &str = include_str!("../../resources/tab_player.html");
// See resources/alphatab/README.md for versions and licenses.
const ALPHATAB_JS: &[u8] = include_bytes!("../../resources/alphatab/alphaTab.min.js");
const BRAVURA_WOFF2: &[u8] = include_bytes!("../../resources/alphatab/Bravura.woff2");
const SONIVOX_SF3: &[u8] = include_bytes!("../../resources/alphatab/sonivox.sf3");

/// Original two-track example, so the player can be tried without a tab file.
pub const DEMO_TAB: &str = include_str!("../../resources/demo.atex");

const DEFAULT_WIDTH: u32 = 1000;
const DEFAULT_HEIGHT: u32 = 720;
const MIN_WIDTH: u32 = 560;
const MIN_HEIGHT: u32 = 360;

/// One note of the beat being played.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct TabNote {
    /// 1 = highest string.
    pub string: u8,
    /// Position on the neck, including the tab's capo.
    pub fret: u8,
    /// Sounding pitch, including the tab's tuning and capo.
    pub midi: i32,
}

/// The tab shown in the window.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct TabInfo {
    pub title: String,
    pub bars: usize,
    /// Open strings of the selected track as MIDI notes, highest string first.
    pub tuning: Vec<i32>,
    /// Capo fret of the selected track (0 = none); not included in `tuning`.
    pub capo: u8,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TabEvent {
    /// The page can accept [`TabCommand::Load`] now.
    PageReady,
    WindowOpened,
    WindowClosed,
    /// A tab finished loading, or another of its tracks was selected.
    Loaded(TabInfo),
    /// Notes being played; empty for rests and when stopped.
    Notes(Vec<TabNote>),
    PlayState {
        playing: bool,
    },
    Error(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum TabCommand {
    Show,
    /// alphaTex source and the name to display.
    Load {
        tex: String,
        name: String,
    },
    Clear,
    Shutdown,
}

/// Messages posted by `tab_player.html`.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum IpcMessage {
    PageReady,
    TabLoaded(TabInfo),
    TabNotes { notes: Vec<TabNote> },
    TabState { playing: bool },
    TabError { message: String },
}

impl From<IpcMessage> for TabEvent {
    fn from(message: IpcMessage) -> Self {
        match message {
            IpcMessage::PageReady => Self::PageReady,
            IpcMessage::TabLoaded(info) => Self::Loaded(info),
            IpcMessage::TabNotes { notes } => Self::Notes(notes),
            IpcMessage::TabState { playing } => Self::PlayState { playing },
            IpcMessage::TabError { message } => Self::Error(message),
        }
    }
}

const STOP_JS: &str = "window.ampTab && window.ampTab.stop();";

/// JavaScript for commands handled by the page (`None`: handled by the window itself).
fn command_to_js(cmd: &TabCommand) -> Option<String> {
    match cmd {
        TabCommand::Load { tex, name } => {
            // JSON strings are valid JavaScript string literals.
            let tex = serde_json::Value::from(tex.as_str());
            let name = serde_json::Value::from(name.as_str());
            Some(format!(
                "window.ampTab && window.ampTab.load({tex}, {name});"
            ))
        }
        TabCommand::Clear => Some("window.ampTab && window.ampTab.clear();".to_string()),
        TabCommand::Show | TabCommand::Shutdown => None,
    }
}

/// Content type and body of the files the page is made of.
fn asset(path: &str) -> Option<(&'static str, &'static [u8])> {
    match path {
        "/index.html" => Some(("text/html; charset=utf-8", TAB_PLAYER_HTML.as_bytes())),
        "/alphatab/alphaTab.min.js" => Some(("text/javascript; charset=utf-8", ALPHATAB_JS)),
        "/alphatab/font/Bravura.woff2" => Some(("font/woff2", BRAVURA_WOFF2)),
        "/alphatab/soundfont/sonivox.sf3" => Some(("application/octet-stream", SONIVOX_SF3)),
        _ => None,
    }
}

fn webview_user_data_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("LOCALAPPDATA")
            .filter(|v| !v.is_empty())
            .map(|local| PathBuf::from(local).join("Amp-rs").join("WebView2-Tab"))
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Handle to the lazily-spawned Tab Player window.
pub struct TabWebViewHost {
    proxy: tao::event_loop::EventLoopProxy<TabCommand>,
    event_rx: Receiver<TabEvent>,
    thread: Option<JoinHandle<()>>,
}

impl TabWebViewHost {
    /// Spawns the window thread and waits for its initialization.
    pub fn spawn() -> Result<Self> {
        let (event_tx, event_rx) = mpsc::channel::<TabEvent>();
        let (init_tx, init_rx) =
            mpsc::sync_channel::<Result<tao::event_loop::EventLoopProxy<TabCommand>>>(1);

        let thread = std::thread::Builder::new()
            .name("amp-rs-tab-webview".to_string())
            .spawn(move || run_tab_thread(init_tx, event_tx))
            .map_err(|err| anyhow!("Failed to spawn Tab Player thread: {err}"))?;

        let proxy = init_rx
            .recv()
            .map_err(|_| anyhow!("Tab Player thread exited before initializing"))??;

        Ok(Self {
            proxy,
            event_rx,
            thread: Some(thread),
        })
    }

    pub fn send(&self, cmd: TabCommand) -> bool {
        self.proxy.send_event(cmd).is_ok()
    }

    pub fn drain_events(&self) -> Vec<TabEvent> {
        self.event_rx.try_iter().collect()
    }

    pub fn shutdown(&mut self) {
        let _ = self.proxy.send_event(TabCommand::Shutdown);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for TabWebViewHost {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(windows)]
fn build_event_loop() -> tao::event_loop::EventLoop<TabCommand> {
    use tao::platform::windows::EventLoopBuilderExtWindows;
    tao::event_loop::EventLoopBuilder::<TabCommand>::with_user_event()
        .with_any_thread(true)
        .build()
}

#[cfg(not(windows))]
fn build_event_loop() -> tao::event_loop::EventLoop<TabCommand> {
    tao::event_loop::EventLoopBuilder::<TabCommand>::with_user_event().build()
}

fn run_tab_thread(
    init_tx: mpsc::SyncSender<Result<tao::event_loop::EventLoopProxy<TabCommand>>>,
    event_tx: Sender<TabEvent>,
) {
    use tao::dpi::LogicalSize;
    use tao::event::{Event, WindowEvent};
    use tao::event_loop::ControlFlow;
    use tao::platform::run_return::EventLoopExtRunReturn;
    #[cfg(windows)]
    use tao::platform::windows::WindowBuilderExtWindows;
    use tao::window::WindowBuilder;
    #[cfg(windows)]
    use wry::WebViewBuilderExtWindows;
    use wry::http::{Response, header};
    use wry::{WebContext, WebViewBuilder};

    info!("Initializing Tab Player WebView2 thread");
    let mut event_loop = build_event_loop();
    let proxy = event_loop.create_proxy();

    let window_builder = WindowBuilder::new()
        .with_title("Amp-rs — Tab Player")
        .with_inner_size(LogicalSize::new(DEFAULT_WIDTH, DEFAULT_HEIGHT))
        .with_min_inner_size(LogicalSize::new(MIN_WIDTH, MIN_HEIGHT));
    // Own window class for the same reason as the YouTube player: sharing one with
    // eframe/winit crashes the process.
    #[cfg(windows)]
    let window_builder = window_builder.with_window_classname("AmpRsTabPlayerWindow");

    let window = match window_builder.build(&event_loop) {
        Ok(w) => w,
        Err(err) => {
            error!(error = %err, "Failed to create Tab Player window");
            let _ = init_tx.send(Err(anyhow!("Failed to create Tab Player window: {err}")));
            return;
        }
    };

    let mut web_context = WebContext::new(webview_user_data_dir());
    let ipc_tx = event_tx.clone();

    let webview_builder = WebViewBuilder::new_with_web_context(&mut web_context)
        .with_custom_protocol("amptab".into(), |_webview_id, request| {
            let (status, mime, body) = match asset(request.uri().path()) {
                Some((mime, body)) => (200, mime, body),
                None => (404, "text/plain", &b"Not found"[..]),
            };
            Response::builder()
                .status(status)
                .header(header::CONTENT_TYPE, mime)
                .body(Cow::Borrowed(body))
                .unwrap_or_else(|_| Response::new(Cow::Borrowed(body)))
        })
        .with_autoplay(true)
        .with_ipc_handler(
            move |request| match serde_json::from_str::<IpcMessage>(request.body()) {
                Ok(message) => {
                    let _ = ipc_tx.send(message.into());
                }
                Err(err) => warn!(error = %err, "Ignored malformed Tab Player IPC payload"),
            },
        )
        .with_url("https://amptab.localhost/index.html");
    #[cfg(windows)]
    let webview_builder = webview_builder.with_https_scheme(true);

    let webview = match webview_builder.build(&window) {
        Ok(wv) => wv,
        Err(err) => {
            error!(error = %err, "Failed to initialize Tab Player WebView2");
            let _ = init_tx.send(Err(anyhow!(
                "Failed to initialize WebView2 (ensure Microsoft Edge WebView2 Runtime is installed): {err}"
            )));
            return;
        }
    };

    let _ = event_tx.send(TabEvent::WindowOpened);
    if init_tx.send(Ok(proxy)).is_err() {
        return;
    }

    let evaluate = |js: &str| {
        if let Err(err) = webview.evaluate_script(js) {
            error!(error = %err, "Failed to evaluate Tab Player script");
            let _ = event_tx.send(TabEvent::Error(format!("Tab Player script error: {err}")));
        }
    };

    // `run_return` instead of `run`: the latter ends the whole process on exit, which would
    // skip the rest of the application's shutdown.
    event_loop.run_return(|event, _, control_flow| {
        *control_flow = ControlFlow::Wait;

        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                // Closing only hides the window; stop first so nothing plays unseen.
                evaluate(STOP_JS);
                window.set_visible(false);
                let _ = event_tx.send(TabEvent::WindowClosed);
            }
            Event::UserEvent(TabCommand::Show) => {
                window.set_visible(true);
                window.set_focus();
                let _ = event_tx.send(TabEvent::WindowOpened);
            }
            Event::UserEvent(TabCommand::Shutdown) => *control_flow = ControlFlow::Exit,
            Event::UserEvent(cmd) => {
                if let Some(js) = command_to_js(&cmd) {
                    evaluate(&js);
                }
            }
            _ => {}
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(json: &str) -> TabEvent {
        serde_json::from_str::<IpcMessage>(json).unwrap().into()
    }

    #[test]
    fn page_messages_become_events() {
        assert_eq!(parse(r#"{"type":"page_ready"}"#), TabEvent::PageReady);
        assert_eq!(
            parse(
                r#"{"type":"tab_loaded","title":"T","bars":8,"tuning":[64,59,55,50,45,40],"capo":2}"#
            ),
            TabEvent::Loaded(TabInfo {
                title: "T".to_string(),
                bars: 8,
                tuning: vec![64, 59, 55, 50, 45, 40],
                capo: 2,
            })
        );
        assert_eq!(
            parse(r#"{"type":"tab_notes","notes":[{"string":3,"fret":4,"midi":59}]}"#),
            TabEvent::Notes(vec![TabNote {
                string: 3,
                fret: 4,
                midi: 59
            }])
        );
        assert_eq!(
            parse(r#"{"type":"tab_state","playing":true}"#),
            TabEvent::PlayState { playing: true }
        );
        assert_eq!(
            parse(r#"{"type":"tab_error","message":"Line 2: bad"}"#),
            TabEvent::Error("Line 2: bad".to_string())
        );
    }

    /// Drives the real window; needs a desktop session and the WebView2 Runtime:
    /// `cargo test tab_window -- --ignored`
    #[test]
    #[ignore = "opens a window"]
    fn tab_window_loads_the_demo_and_shuts_down() {
        fn wait_for(host: &TabWebViewHost, wanted: impl Fn(&TabEvent) -> bool) -> TabEvent {
            loop {
                let event = host
                    .event_rx
                    .recv_timeout(std::time::Duration::from_secs(60))
                    .expect("no event from the Tab Player");
                if wanted(&event) {
                    return event;
                }
            }
        }

        let mut host = TabWebViewHost::spawn().unwrap();
        wait_for(&host, |e| *e == TabEvent::PageReady);
        assert!(host.send(TabCommand::Load {
            tex: DEMO_TAB.to_string(),
            name: "Demo".to_string(),
        }));
        match wait_for(&host, |e| {
            matches!(e, TabEvent::Loaded(_) | TabEvent::Error(_))
        }) {
            TabEvent::Loaded(info) => assert_eq!(info.bars, 8),
            other => panic!("{other:?}"),
        }
        host.shutdown();
        assert!(!host.send(TabCommand::Show));
    }

    #[test]
    fn load_command_escapes_the_tab_source() {
        let js = command_to_js(&TabCommand::Load {
            tex: "\\title \"花\"\n3.3.4".to_string(),
            name: "a\"b.atex".to_string(),
        })
        .unwrap();
        assert_eq!(
            js,
            r#"window.ampTab && window.ampTab.load("\\title \"花\"\n3.3.4", "a\"b.atex");"#
        );
        assert!(command_to_js(&TabCommand::Show).is_none());
    }

    #[test]
    fn serves_every_file_the_page_requests() {
        for path in [
            "/index.html",
            "/alphatab/alphaTab.min.js",
            "/alphatab/font/Bravura.woff2",
            "/alphatab/soundfont/sonivox.sf3",
        ] {
            let (_, body) = asset(path).unwrap_or_else(|| panic!("{path} is not served"));
            assert!(!body.is_empty());
        }
        assert!(TAB_PLAYER_HTML.contains("/alphatab/alphaTab.min.js"));
        assert!(TAB_PLAYER_HTML.contains("/alphatab/font/"));
        assert!(TAB_PLAYER_HTML.contains("/alphatab/soundfont/sonivox.sf3"));
        assert!(asset("/favicon.ico").is_none());
    }
}
