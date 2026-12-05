//! The four extension points (03 "Extension points") and their registries.
//!
//! Async methods use `async_trait` so the traits stay dyn-compatible behind `Arc<dyn …>`.
//! Shared resources such as the HTTP client from `rd-net` are passed to an implementation's
//! constructor in the composition root, so `rd-core` stays free of network dependencies.

mod downloader;
mod extractor;
mod importer;
mod post_processor;

pub use downloader::{DownloadCtx, DownloadError, DownloadOutcome, Downloader, DownloaderRegistry};
pub use extractor::{ExtractError, Extractor, ExtractorRegistry, ManifestProbe, ResolveCtx};
pub use importer::{ContainerImporter, ImportError, ImporterRegistry};
pub use post_processor::{Finished, PostProcessError, PostProcessor, PostProcessorChain};
