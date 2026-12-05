use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use rd_core::plugin::{Finished, PostProcessError, PostProcessor};
use rd_core::{LinkStatus, Package};

use crate::{ExtractOptions, extract, find_archives};

/// Passwords to try for a package, in order: the package password first, then the settings list (R25).
/// The composition root reads them from the keychain (Q12).
pub type PasswordSource = Arc<dyn Fn(&Package) -> Vec<String> + Send + Sync>;

/// Extracts the archives of a package once all its downloads are done (R24).
///
/// Runs on `Finished::Package` only: a multi-part set is only known to be complete when the whole
/// package is, because the last volume can't be told from its name.
pub struct ExtractPostProcessor {
    options: ExtractOptions,
    passwords: PasswordSource,
}

impl ExtractPostProcessor {
    pub fn new(options: ExtractOptions, passwords: PasswordSource) -> Self {
        Self { options, passwords }
    }
}

#[async_trait]
impl PostProcessor for ExtractPostProcessor {
    fn id(&self) -> &'static str {
        "extract"
    }

    async fn run(&self, finished: &Finished<'_>) -> Result<(), PostProcessError> {
        let Finished::Package(package) = finished else {
            return Ok(());
        };
        let sets = find_archives(&finished_files(package));
        if sets.is_empty() {
            // Reading the passwords may ask the keychain: only when there is something to extract.
            return Ok(());
        }
        let (source, package, options) = (
            Arc::clone(&self.passwords),
            Package::clone(package),
            self.options,
        );
        let task = tokio::task::spawn_blocking(move || {
            // The keychain may block on an access prompt: never on the async runtime.
            let passwords = source(&package);
            let mut first_error = None;
            for set in sets {
                if let Err(e) = extract(&set, &passwords, options) {
                    first_error.get_or_insert_with(|| {
                        PostProcessError::Failed(format!("{}: {e}", set.name))
                    });
                }
            }
            first_error.map_or(Ok(()), Err)
        });
        task.await
            .map_err(|e| PostProcessError::Failed(e.to_string()))?
    }
}

fn finished_files(package: &Package) -> Vec<PathBuf> {
    package
        .links
        .iter()
        .filter(|link| link.status == LinkStatus::Finished)
        .filter_map(|link| link.final_path.clone())
        .collect()
}
