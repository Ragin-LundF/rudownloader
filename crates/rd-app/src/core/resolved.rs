//! Turns a resolver result into Add links entries grouped into packages (02 B10).

use rd_core::file_name::sanitize;
use rd_core::plugin::ExtractError;
use rd_core::{Link, LinkStatus, MediaItem};
use rd_extract::Resolution;
use url::Url;

/// `(package name, item, status)` for every item and every failure, so offline, DRM and unsupported
/// URLs stay visible with their reason. The package is `package` if given, else the item's package
/// hint, else its host. Names are sanitised: they become file and folder names.
pub(super) fn links(
    resolution: Resolution,
    package: Option<String>,
) -> Vec<(String, MediaItem, LinkStatus)> {
    let failed = resolution
        .errors
        .into_iter()
        // Links past the depth limit were never checked: not results.
        .filter(|(_, error, _)| !matches!(error, ExtractError::DepthLimit))
        .map(|(url, error, restricted)| {
            let item = MediaItem {
                restricted,
                ..failed_item(url)
            };
            (item, status_of(&error))
        });
    resolution
        .items
        .into_iter()
        .map(|item| (item, LinkStatus::Online))
        .chain(failed)
        .map(|(mut item, status)| {
            item.file_name = sanitize(&item.file_name);
            let name = package
                .clone()
                .or_else(|| item.package_hint.clone())
                .unwrap_or_else(|| host(&item.source_url).to_owned());
            (sanitize(&name), item, status)
        })
        .collect()
}

/// Whether the link came from a resolved item; links that failed while being checked (offline, DRM,
/// unsupported) have no variant and are never downloaded.
pub(super) fn is_startable(link: &Link) -> bool {
    !link.item.variants.is_empty()
}

fn status_of(error: &ExtractError) -> LinkStatus {
    match error {
        ExtractError::Offline => LinkStatus::Offline,
        ExtractError::Drm { .. } => LinkStatus::Drm,
        other => LinkStatus::Failed {
            reason: other.to_string(),
        },
    }
}

fn failed_item(url: Url) -> MediaItem {
    let file_name = url
        .path_segments()
        .and_then(|mut segments| segments.next_back())
        .filter(|segment| !segment.is_empty())
        .unwrap_or_else(|| host(&url))
        .to_owned();
    MediaItem {
        title: file_name.clone(),
        file_name,
        size: None,
        // No variant: there is nothing to download (see `is_startable`).
        variants: Vec::new(),
        selected: 0,
        package_hint: None,
        headers: Vec::new(),
        source_url: url,
        restricted: false,
    }
}

fn host(url: &Url) -> &str {
    url.host_str().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(text: &str) -> Url {
        Url::parse(text).unwrap()
    }

    fn item(source: &str, file_name: &str, hint: Option<&str>) -> MediaItem {
        MediaItem {
            package_hint: hint.map(str::to_owned),
            file_name: file_name.to_owned(),
            ..failed_item(url(source))
        }
    }

    #[test]
    fn items_and_failures_are_grouped_by_hint_then_host() {
        let resolution = Resolution {
            input: url("https://a.example/page"),
            items: vec![
                item("https://a.example/1", "../x.mp4", None),
                item("https://a.example/2", "y.mp4", Some("Live: Show/2024")),
            ],
            errors: vec![
                (
                    url("https://b.example/gone.zip"),
                    ExtractError::Offline,
                    true,
                ),
                (url("https://b.example/"), ExtractError::Unsupported, false),
                (
                    url("https://b.example/deep"),
                    ExtractError::DepthLimit,
                    true,
                ),
            ],
        };

        let found: Vec<(String, String, LinkStatus, bool)> = links(resolution, None)
            .into_iter()
            .map(|(package, item, status)| (package, item.file_name, status, item.restricted))
            .collect();

        let failed = LinkStatus::Failed {
            reason: "unsupported".to_owned(),
        };
        assert_eq!(
            found,
            [
                (
                    "a.example".into(),
                    "_x.mp4".into(),
                    LinkStatus::Online,
                    false
                ),
                (
                    "Live_ Show_2024".into(),
                    "y.mp4".into(),
                    LinkStatus::Online,
                    false
                ),
                (
                    "b.example".into(),
                    "gone.zip".into(),
                    LinkStatus::Offline,
                    true
                ),
                ("b.example".into(), "b.example".into(), failed, false),
            ]
        );
    }
}
