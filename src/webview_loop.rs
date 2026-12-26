//! What the WebView2 windows (YouTube player, Tab Player) share: each runs a `tao` event loop
//! on its own thread, and those loops must all use the same user event type.

use tao::event_loop::{EventLoop, EventLoopBuilder, EventLoopProxy};

use crate::tab::TabCommand;
use crate::youtube::webview::WebViewCommand;

/// User event of every `tao` event loop in this process.
///
/// On Windows, tao receives user events in a hidden window whose class is registered once per
/// process, together with a window procedure compiled for the event type of the first loop.
/// A second loop with another type would have its events read as the wrong type, which
/// crashes the process.
#[derive(Debug, Clone)]
pub enum WindowCommand {
    Youtube(WebViewCommand),
    Tab(TabCommand),
}

pub type WindowProxy = EventLoopProxy<WindowCommand>;

/// Event loop for a window thread.
pub fn build_event_loop() -> EventLoop<WindowCommand> {
    let mut builder = EventLoopBuilder::with_user_event();
    #[cfg(windows)]
    {
        use tao::platform::windows::EventLoopBuilderExtWindows;
        builder.with_any_thread(true);
    }
    builder.build()
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use crate::tab::{DEMO_TAB, TabCommand, TabEvent, TabWebViewHost};
    use crate::youtube::webview::{WebViewCommand, WebViewEvent, YoutubeWebViewHost};

    #[track_caller]
    fn wait_for<E>(drain: impl Fn() -> Vec<E>, wanted: impl Fn(&E) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(60);
        while !drain().iter().any(&wanted) {
            assert!(Instant::now() < deadline, "the window did not answer");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Sends commands to both windows in turn and closes them.
    fn use_both(mut youtube: YoutubeWebViewHost, mut tab: TabWebViewHost) {
        let show_youtube = || {
            youtube.drain_events();
            assert!(youtube.send(WebViewCommand::Show));
            wait_for(
                || youtube.drain_events(),
                |e| matches!(e, WebViewEvent::WindowOpened),
            );
        };
        wait_for(|| tab.drain_events(), |e| *e == TabEvent::PageReady);
        for _ in 0..3 {
            assert!(tab.send(TabCommand::Load {
                tex: DEMO_TAB.to_string(),
                name: "Demo".to_string(),
            }));
            wait_for(|| tab.drain_events(), |e| matches!(e, TabEvent::Loaded(_)));
            show_youtube();
        }
        tab.shutdown();
        show_youtube();
        youtube.shutdown();
        assert!(!youtube.send(WebViewCommand::Show));
    }

    // These need a desktop session and the WebView2 Runtime. Run them one at a time: what the
    // first window of the process registers with Windows stays registered.
    // `cargo test youtube_then_tab -- --ignored`, `cargo test tab_then_youtube -- --ignored`

    #[test]
    #[ignore = "opens windows"]
    fn youtube_then_tab() {
        let youtube = YoutubeWebViewHost::spawn().unwrap();
        use_both(youtube, TabWebViewHost::spawn().unwrap());
    }

    #[test]
    #[ignore = "opens windows"]
    fn tab_then_youtube() {
        let tab = TabWebViewHost::spawn().unwrap();
        use_both(YoutubeWebViewHost::spawn().unwrap(), tab);
    }
}
