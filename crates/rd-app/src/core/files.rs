//! Where downloads go on disk and what a removed entry leaves behind.

use std::path::{Component, Path, PathBuf};

use rd_core::Link;
use rd_core::file_name::sanitize;
use rd_core::plugin::DownloaderRegistry;

/// One folder per package; a package with a single downloadable file goes into the download folder
/// itself (UI-Q6).
pub(super) fn package_folder(download_folder: &Path, package_name: &str, links: usize) -> PathBuf {
    if links > 1 {
        download_folder.join(package_name)
    } else {
        download_folder.to_path_buf()
    }
}

/// `folder` as a path relative to `download_folder`, each part sanitised: a relative path, or an
/// absolute one inside the download folder. `None` when it leads outside (`..`, an absolute path
/// elsewhere) or names no folder.
pub(super) fn subfolder_inside(download_folder: &Path, folder: &str) -> Option<PathBuf> {
    let path = Path::new(folder);
    let relative = if path.has_root() {
        path.strip_prefix(download_folder).ok()?
    } else {
        path
    };
    let mut subfolder = PathBuf::new();
    for component in relative.components() {
        match component {
            Component::Normal(part) => subfolder.push(sanitize(&part.to_string_lossy())),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    (!subfolder.as_os_str().is_empty()).then_some(subfolder)
}

/// `<folder>/<file_name>.part`, numbered (`name (2).ext.part`) while `taken` says it is in use.
pub(super) fn free_part_path(
    folder: &Path,
    file_name: &str,
    taken: impl Fn(&Path) -> bool,
) -> PathBuf {
    let mut path = folder.join(format!("{file_name}.part"));
    let mut number = 2;
    while taken(&path) {
        let numbered = match file_name.rsplit_once('.') {
            Some((stem, extension)) if !stem.is_empty() => format!("{stem} ({number}).{extension}"),
            _ => format!("{file_name} ({number})"),
        };
        path = folder.join(format!("{numbered}.part"));
        number += 1;
    }
    path
}

/// Deletes the work data of removed links through the downloader of each link's protocol (it knows
/// its side files), and their finished files with `delete_files`. Best effort: a file that is
/// already gone is fine.
pub(super) fn remove_link_files(links: &[Link], delete_files: bool, registry: &DownloaderRegistry) {
    for link in links {
        if let Some(part) = &link.part_path {
            let downloader = link
                .item
                .variants
                .get(link.item.selected)
                .and_then(|variant| registry.get(variant.transfer.protocol()).ok());
            match downloader {
                Some(downloader) => downloader.cleanup(part),
                // Its downloader is gone (plugin removed): at least the part file goes.
                None => {
                    let _ = std::fs::remove_file(part);
                }
            }
        }
        if delete_files && let Some(file) = &link.final_path {
            let _ = std::fs::remove_file(file);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subfolder_stays_inside_the_download_folder() {
        let root = Path::new("/dl");
        let inside = |folder| subfolder_inside(root, folder);

        assert_eq!(inside("Live/2024"), Some(PathBuf::from("Live/2024")));
        assert_eq!(inside("/dl/Music"), Some(PathBuf::from("Music")));
        assert_eq!(inside("./a:b"), Some(PathBuf::from("a_b")));
        for outside in ["..", "a/../../etc", "/etc", "/dl/../etc", "/dl", "."] {
            assert_eq!(inside(outside), None, "{outside}");
        }
    }

    #[test]
    fn part_path_is_numbered_while_taken() {
        let folder = Path::new("/dl");
        let taken = [
            PathBuf::from("/dl/a.zip.part"),
            PathBuf::from("/dl/a (2).zip.part"),
        ];

        let path = free_part_path(folder, "a.zip", |p| taken.iter().any(|t| t == p));
        let plain = free_part_path(folder, "README", |p| p == Path::new("/dl/README.part"));

        assert_eq!(path, Path::new("/dl/a (3).zip.part"));
        assert_eq!(plain, Path::new("/dl/README (2).part"));
    }
}
