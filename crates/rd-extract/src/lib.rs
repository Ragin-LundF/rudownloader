//! Link detection (02 B2–B5): text → candidate URLs → resolver pipeline → downloadable items.

mod dedup;
mod file_name;
mod generic;
mod magentamusik;
mod page;
mod pipeline;
mod text;

pub use dedup::{normalized, split_duplicates};
pub use generic::GenericExtractor;
pub use magentamusik::MagentaMusikExtractor;
pub use page::PageScanExtractor;
pub use pipeline::{Pipeline, PipelineLimits, Resolution};
pub use text::extract_urls;
