use std::sync::Arc;

use async_trait::async_trait;
use url::Url;

/// Reads a link list format (file or drop) into URLs.
#[async_trait]
pub trait ContainerImporter: Send + Sync {
    fn id(&self) -> &'static str;
    fn accepts(&self, file_name: &str) -> bool;
    async fn import(&self, data: &[u8]) -> Result<Vec<Url>, ImportError>;
}

#[derive(Debug, thiserror::Error)]
pub enum ImportError {
    #[error("invalid container: {0}")]
    Invalid(String),
}

#[derive(Default)]
pub struct ImporterRegistry {
    importers: Vec<Arc<dyn ContainerImporter>>,
}

impl ImporterRegistry {
    pub fn register(&mut self, importer: Arc<dyn ContainerImporter>) {
        self.importers.push(importer);
    }

    pub fn find(&self, file_name: &str) -> Option<Arc<dyn ContainerImporter>> {
        self.importers
            .iter()
            .find(|importer| importer.accepts(file_name))
            .cloned()
    }
}
