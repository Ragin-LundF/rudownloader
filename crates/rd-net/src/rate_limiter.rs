use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::time::Instant;

/// Longest single wait, so a changed limit reaches waiting transfers quickly.
const MAX_WAIT: Duration = Duration::from_millis(100);
const MIN_WAIT_SECS: f64 = 0.001;

/// Global speed limit (R18): a token bucket shared by all transfers, changeable while running.
///
/// The bucket holds at most 100 ms worth of bytes, so the burst after an idle phase stays small.
/// A take may drive it below zero; later takes wait until that debt is paid back.
pub struct RateLimiter {
    bucket: Mutex<Bucket>,
}

struct Bucket {
    /// `0` = unlimited.
    bytes_per_sec: u64,
    tokens: f64,
    refilled: Instant,
}

impl RateLimiter {
    /// `bytes_per_sec == 0` means unlimited.
    pub fn new(bytes_per_sec: u64) -> Self {
        Self {
            bucket: Mutex::new(Bucket {
                bytes_per_sec,
                tokens: 0.0,
                refilled: Instant::now(),
            }),
        }
    }

    /// Takes effect for transfers already waiting; `0` lifts the limit.
    /// Open debt is kept, so changing the limit is no way around it; unlimited leaves no debt.
    pub fn set_limit(&self, bytes_per_sec: u64) {
        let mut bucket = self.bucket();
        bucket.refill(Instant::now());
        bucket.tokens = if bucket.bytes_per_sec == 0 {
            0.0
        } else {
            bucket.tokens.min(0.0)
        };
        bucket.bytes_per_sec = bytes_per_sec;
    }

    /// The current limit; `0` = unlimited. For external tools that take a limit at start (yt-dlp `-r`).
    pub fn limit(&self) -> u64 {
        self.bucket().bytes_per_sec
    }

    /// Waits until `bytes` may pass.
    pub async fn acquire(&self, bytes: usize) {
        loop {
            let wait = {
                let mut bucket = self.bucket();
                let rate = bucket.bytes_per_sec as f64;
                if rate == 0.0 {
                    return;
                }
                bucket.refill(Instant::now());
                if bucket.tokens >= 0.0 {
                    bucket.tokens -= bytes as f64;
                    return;
                }
                // Clamped before the conversion: a huge debt would overflow `Duration`, and a
                // rounding-sized one would sleep 0 ns and spin.
                let seconds = (-bucket.tokens / rate).clamp(MIN_WAIT_SECS, MAX_WAIT.as_secs_f64());
                Duration::from_secs_f64(seconds)
            };
            tokio::time::sleep(wait).await;
        }
    }

    /// A poisoned lock is used as is: the bucket only holds plain numbers.
    fn bucket(&self) -> MutexGuard<'_, Bucket> {
        self.bucket.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Bucket {
    fn refill(&mut self, now: Instant) {
        let rate = self.bytes_per_sec as f64;
        let elapsed = now.duration_since(self.refilled).as_secs_f64();
        self.tokens = (self.tokens + elapsed * rate).min(rate / 10.0);
        self.refilled = now;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    const KIB: usize = 1024;
    const MIB: usize = 1024 * KIB;

    #[tokio::test(start_paused = true)]
    async fn transfers_share_the_limit() {
        let limiter = Arc::new(RateLimiter::new(MIB as u64));
        let started = Instant::now();

        let tasks: Vec<_> = (0..4)
            .map(|_| {
                let limiter = Arc::clone(&limiter);
                tokio::spawn(async move {
                    // 4 × 160 × 16 KiB = 10 MiB.
                    for _ in 0..160 {
                        limiter.acquire(16 * KIB).await;
                    }
                })
            })
            .collect();
        for task in tasks {
            task.await.unwrap();
        }

        let seconds = started.elapsed().as_secs_f64();
        assert!((9.0..=11.0).contains(&seconds), "took {seconds} s");
    }

    #[tokio::test(start_paused = true)]
    async fn lifting_the_limit_releases_a_waiting_transfer() {
        let limiter = Arc::new(RateLimiter::new(KIB as u64));
        let started = Instant::now();
        let waiter = {
            let limiter = Arc::clone(&limiter);
            tokio::spawn(async move {
                limiter.acquire(64 * KIB).await;
                // Waits for the debt of the first take: 64 s at the old limit.
                limiter.acquire(64 * KIB).await;
            })
        };

        tokio::time::sleep(Duration::from_secs(1)).await;
        limiter.set_limit(0);
        waiter.await.unwrap();

        assert!(started.elapsed() <= Duration::from_millis(1100));
    }

    #[tokio::test(start_paused = true)]
    async fn changing_the_limit_keeps_the_debt() {
        let limiter = RateLimiter::new(KIB as u64);
        limiter.acquire(64 * KIB).await;
        limiter.set_limit(64 * KIB as u64);
        let started = Instant::now();

        // The 64 KiB debt takes 1 s at the new limit.
        limiter.acquire(KIB).await;

        let seconds = started.elapsed().as_secs_f64();
        assert!((0.9..=1.2).contains(&seconds), "took {seconds} s");
    }

    #[tokio::test(start_paused = true)]
    async fn huge_debt_waits_without_overflow() {
        let limiter = RateLimiter::new(1);
        limiter.acquire(usize::MAX).await;

        let waited = tokio::time::timeout(Duration::from_secs(1), limiter.acquire(1)).await;

        assert!(
            waited.is_err(),
            "debt of usize::MAX bytes must still be waited for"
        );
    }
}
