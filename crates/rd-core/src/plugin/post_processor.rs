use std::sync::Arc;

use async_trait::async_trait;

use crate::{Link, Package};

/// A step after a download or a package finished (remux, extraction, ...).
#[async_trait]
pub trait PostProcessor: Send + Sync {
    fn id(&self) -> &'static str;
    /// Steps that only care about one of the two events return `Ok(())` for the other.
    async fn run(&self, finished: &Finished<'_>) -> Result<(), PostProcessError>;
}

/// What just finished.
#[derive(Debug, Clone, Copy)]
pub enum Finished<'a> {
    Download {
        package: &'a Package,
        link: &'a Link,
    },
    Package(&'a Package),
}

#[derive(Debug, thiserror::Error)]
pub enum PostProcessError {
    #[error("{0}")]
    Failed(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

#[derive(Default)]
pub struct PostProcessorChain {
    steps: Vec<Arc<dyn PostProcessor>>,
}

impl PostProcessorChain {
    pub fn push(&mut self, step: Arc<dyn PostProcessor>) {
        self.steps.push(step);
    }

    /// Runs the steps in order and stops at the first failure.
    pub async fn run(&self, finished: &Finished<'_>) -> Result<(), PostProcessError> {
        for step in &self.steps {
            step.run(finished).await?;
        }
        Ok(())
    }
}
