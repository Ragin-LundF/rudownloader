use std::time::Duration;

use rd_core::plugin::DownloadError;

/// Retry rule for network errors and HTTP 5xx/429 (R19).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    /// Attempts per request, the first one included.
    pub tries: u32,
    /// Wait after the first failure; doubled after each further failure up to `max_delay`.
    pub first_delay: Duration,
    pub max_delay: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            tries: 3,
            first_delay: Duration::from_secs(5),
            max_delay: Duration::from_secs(60),
        }
    }
}

pub enum Failure {
    Transient(String),
    Fatal(DownloadError),
}

impl From<reqwest::Error> for Failure {
    fn from(error: reqwest::Error) -> Self {
        // Asking again would be refused again.
        if crate::refused_local(&error) {
            Self::Fatal(DownloadError::LocalAddress)
        } else if crate::guard::unreadable_target(&error) || error.is_builder() {
            Self::Fatal(DownloadError::Network(error.to_string()))
        } else {
            Self::Transient(error.to_string())
        }
    }
}

impl From<std::io::Error> for Failure {
    fn from(error: std::io::Error) -> Self {
        Self::Fatal(DownloadError::Io(error))
    }
}

pub struct Backoff {
    policy: RetryPolicy,
    failures: u32,
}

impl Backoff {
    pub fn new(policy: RetryPolicy) -> Self {
        Self {
            policy,
            failures: 0,
        }
    }

    pub fn reset(&mut self) {
        self.failures = 0;
    }

    /// Waits before the next try, or returns the error when it is fatal or the tries are used up.
    pub async fn wait(&mut self, failure: Failure) -> Result<(), DownloadError> {
        let message = match failure {
            Failure::Fatal(error) => return Err(error),
            Failure::Transient(message) => message,
        };
        self.failures += 1;
        if self.failures >= self.policy.tries {
            return Err(DownloadError::Network(message));
        }
        let factor = 1u32 << (self.failures - 1).min(16);
        let delay = self.policy.first_delay.saturating_mul(factor);
        tokio::time::sleep(delay.min(self.policy.max_delay)).await;
        Ok(())
    }
}
