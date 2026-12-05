//! A downloader for the fake `demo` protocol: it never touches the network, it only counts bytes up
//! from the stored progress at a wobbling rate, so rows, speed meter and window title look alive.

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use rd_core::Transfer;
use rd_core::plugin::{DownloadCtx, DownloadError, DownloadOutcome, Downloader};
use serde_json::Value;

pub const PROTOCOL: &str = "demo";

pub struct DemoDownloader;

#[async_trait]
impl Downloader for DemoDownloader {
    fn protocol(&self) -> &'static str {
        PROTOCOL
    }

    async fn download(
        &self,
        transfer: &Transfer,
        ctx: &DownloadCtx,
    ) -> Result<DownloadOutcome, DownloadError> {
        let Transfer::Other { data, .. } = transfer else {
            return Err(DownloadError::Unsupported(transfer.protocol().to_owned()));
        };
        let number = |key: &str| data.get(key).and_then(Value::as_f64).unwrap_or(0.0);
        let size = ctx.expected_size.unwrap_or(1 << 30) as f64;
        let (done, rate) = (number("done"), number("rate"));
        let started = Instant::now();
        // Runs until the engine drops the future (pause, quit): a screenshot never sees it finish.
        loop {
            let t = started.elapsed().as_secs_f64();
            let bytes = size * done + rate * (t + 0.6 * (0.9 * t).sin() / 0.9);
            ctx.downloaded
                .store(bytes.min(size * 0.99) as u64, Ordering::Relaxed);
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}
