//! Clipboard monitoring (R2, T12): polls the clipboard and suggests new http(s) URLs. Never adds anything itself;
//! the UI shows the suggestion and sends `Command::AddText` on click.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use url::Url;

const POLL_INTERVAL: Duration = Duration::from_millis(500);

/// What the clipboard holds right now; `None` = flavour not present.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClipboardContent {
    pub text: Option<String>,
    pub html: Option<String>,
}

/// Reads the clipboard. Blocking; called from the watcher's own thread only.
pub trait ClipboardSource: Send + 'static {
    fn read(&mut self) -> ClipboardContent;
}

/// The system clipboard via `arboard` (text and HTML flavour).
pub struct ArboardSource(Option<arboard::Clipboard>);

impl ArboardSource {
    pub fn new() -> Self {
        Self(None)
    }
}

impl Default for ArboardSource {
    fn default() -> Self {
        Self::new()
    }
}

impl ClipboardSource for ArboardSource {
    fn read(&mut self) -> ClipboardContent {
        if self.0.is_none() {
            self.0 = arboard::Clipboard::new().ok();
        }
        let Some(clipboard) = self.0.as_mut() else {
            return ClipboardContent::default();
        };
        ClipboardContent {
            text: clipboard.get().text().ok(),
            html: clipboard.get().html().ok(),
        }
    }
}

/// URLs found on the clipboard that neither this watcher nor the core has seen before.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardSuggestion {
    pub urls: Vec<Url>,
}

/// Background clipboard poller. Disabled = its thread is parked (no polling at all).
/// Dropping the watcher stops the thread.
pub struct ClipboardWatcher {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

struct Shared {
    enabled: AtomicBool,
    stop: AtomicBool,
    own_write: Mutex<Option<String>>,
}

impl ClipboardWatcher {
    /// `is_known` tells whether the core already has a URL (wired by the UI to the snapshot);
    /// `on_suggestion` runs on the watcher thread.
    pub fn start(
        source: impl ClipboardSource,
        enabled: bool,
        is_known: impl Fn(&Url) -> bool + Send + 'static,
        on_suggestion: impl Fn(ClipboardSuggestion) + Send + 'static,
    ) -> std::io::Result<Self> {
        let shared = Arc::new(Shared {
            enabled: AtomicBool::new(enabled),
            stop: AtomicBool::new(false),
            own_write: Mutex::new(None),
        });
        let mut poller = Poller::new(source, is_known, Arc::clone(&shared));
        let thread_shared = Arc::clone(&shared);
        let thread = thread::Builder::new()
            .name("clipboard-watcher".into())
            .spawn(move || {
                while !thread_shared.stop.load(Ordering::Acquire) {
                    if thread_shared.enabled.load(Ordering::Acquire) {
                        if let Some(suggestion) = poller.poll() {
                            on_suggestion(suggestion);
                        }
                        thread::park_timeout(POLL_INTERVAL);
                    } else {
                        thread::park();
                    }
                }
            })?;
        Ok(Self {
            shared,
            thread: Some(thread),
        })
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.shared.enabled.store(enabled, Ordering::Release);
        self.wake();
    }

    /// Call before the app writes `text` to the clipboard, so the watcher does not suggest it back.
    pub fn mark_own_write(&self, text: &str) {
        *self
            .shared
            .own_write
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(text.to_owned());
    }

    fn wake(&self) {
        if let Some(thread) = &self.thread {
            thread.thread().unpark();
        }
    }
}

impl Drop for ClipboardWatcher {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        self.wake();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Poller<S, K> {
    source: S,
    is_known: K,
    shared: Arc<Shared>,
    last: ClipboardContent,
    seen: HashSet<String>,
}

impl<S: ClipboardSource, K: Fn(&Url) -> bool> Poller<S, K> {
    fn new(source: S, is_known: K, shared: Arc<Shared>) -> Self {
        Self {
            source,
            is_known,
            shared,
            last: ClipboardContent::default(),
            seen: HashSet::new(),
        }
    }

    fn poll(&mut self) -> Option<ClipboardSuggestion> {
        let content = self.source.read();
        if content == self.last {
            return None;
        }
        self.last = content;
        if self.is_own_write() {
            return None;
        }
        let text = [&self.last.text, &self.last.html]
            .into_iter()
            .flatten()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("\n");
        let urls: Vec<Url> = rd_extract::extract_urls(&text)
            .into_iter()
            .filter(|url| self.seen.insert(rd_extract::normalized(url).to_string()))
            .filter(|url| !(self.is_known)(url))
            .collect();
        (!urls.is_empty()).then_some(ClipboardSuggestion { urls })
    }

    fn is_own_write(&self) -> bool {
        let own = self
            .shared
            .own_write
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        own.is_some() && *own == self.last.text
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;

    #[derive(Clone, Default)]
    struct FakeSource(Arc<Mutex<ClipboardContent>>);

    impl FakeSource {
        fn set_text(&self, text: &str) {
            self.0.lock().unwrap().text = Some(text.to_owned());
        }
    }

    impl ClipboardSource for FakeSource {
        fn read(&mut self) -> ClipboardContent {
            self.0.lock().unwrap().clone()
        }
    }

    fn shared() -> Arc<Shared> {
        Arc::new(Shared {
            enabled: AtomicBool::new(true),
            stop: AtomicBool::new(false),
            own_write: Mutex::new(None),
        })
    }

    fn urls(suggestion: Option<ClipboardSuggestion>) -> Vec<String> {
        suggestion
            .map(|s| s.urls.iter().map(Url::to_string).collect())
            .unwrap_or_default()
    }

    #[test]
    fn suggests_only_new_urls() {
        let source = FakeSource::default();
        let mut poller = Poller::new(source.clone(), |_: &Url| false, shared());

        source.set_text("see https://a.example/file.zip");
        assert_eq!(urls(poller.poll()), ["https://a.example/file.zip"]);
        assert_eq!(urls(poller.poll()), Vec::<String>::new());

        source.set_text("https://a.example/file.zip and https://b.example/x.bin");
        assert_eq!(urls(poller.poll()), ["https://b.example/x.bin"]);

        source.set_text("https://a.example/file.zip#part");
        assert_eq!(urls(poller.poll()), Vec::<String>::new());
    }

    #[test]
    fn reads_urls_from_html_flavour_and_skips_known_ones() {
        let source = FakeSource::default();
        let known = Url::parse("https://known.example/a").unwrap();
        let mut poller = Poller::new(source.clone(), move |url: &Url| *url == known, shared());

        *source.0.lock().unwrap() = ClipboardContent {
            text: Some("Download".into()),
            html: Some(r#"<a href="https://new.example/b">x</a> https://known.example/a"#.into()),
        };
        assert_eq!(urls(poller.poll()), ["https://new.example/b"]);
    }

    #[test]
    fn ignores_own_write() {
        let source = FakeSource::default();
        let shared = shared();
        let mut poller = Poller::new(source.clone(), |_: &Url| false, Arc::clone(&shared));

        *shared.own_write.lock().unwrap() = Some("https://own.example/a".into());
        source.set_text("https://own.example/a");
        assert_eq!(urls(poller.poll()), Vec::<String>::new());

        source.set_text("https://other.example/b");
        assert_eq!(urls(poller.poll()), ["https://other.example/b"]);
    }

    #[test]
    fn disabled_watcher_suggests_nothing_until_enabled() {
        let source = FakeSource::default();
        source.set_text("https://a.example/file.zip");
        let (tx, rx) = mpsc::channel();
        let watcher =
            ClipboardWatcher::start(source, false, |_| false, move |s| tx.send(s).unwrap())
                .unwrap();

        assert!(rx.recv_timeout(Duration::from_millis(700)).is_err());

        watcher.set_enabled(true);
        let suggestion = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(urls(Some(suggestion)), ["https://a.example/file.zip"]);
    }

    /// Manual check against the real macOS clipboard: `cargo test -p rd-app real_clipboard -- --ignored`.
    /// Overwrites the clipboard.
    #[test]
    #[ignore = "touches the real clipboard"]
    #[cfg(target_os = "macos")]
    fn real_clipboard_via_pbcopy() {
        use std::io::Write;
        use std::process::{Command, Stdio};

        let pbcopy = |text: &str| {
            let mut child = Command::new("pbcopy")
                .stdin(Stdio::piped())
                .spawn()
                .unwrap();
            child
                .stdin
                .take()
                .unwrap()
                .write_all(text.as_bytes())
                .unwrap();
            child.wait().unwrap();
        };
        pbcopy("nothing here");
        let (tx, rx) = mpsc::channel();
        let watcher = ClipboardWatcher::start(
            ArboardSource::new(),
            true,
            |_| false,
            move |s| tx.send(s).unwrap(),
        )
        .unwrap();

        pbcopy("get https://manual.example/file.zip");
        let suggestion = rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(urls(Some(suggestion)), ["https://manual.example/file.zip"]);

        watcher.mark_own_write("https://own.example/x");
        pbcopy("https://own.example/x");
        assert!(rx.recv_timeout(Duration::from_millis(1500)).is_err());
    }
}
