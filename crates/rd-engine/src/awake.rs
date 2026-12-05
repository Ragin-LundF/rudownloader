//! Sleep prevention while downloads run (R22), kept in one place for the later Windows/Linux ports.

pub(crate) use keepawake::KeepAwake;

/// Holds an idle-sleep assertion until dropped. `None` when the system refuses: a download should
/// not fail because the machine may sleep.
pub(crate) fn keep_awake() -> Option<KeepAwake> {
    keepawake::Builder::default()
        .idle(true)
        .reason("Downloads running")
        .app_name("RuDownloader")
        .create()
        .ok()
}
