#![cfg(test)]
//! RAR fixtures in `fixtures/` come from the test data of the `unrar` crate (see `fixtures/README.md`);
//! RAR archives can't be created here, so zip and 7z archives are built by the tests instead.

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rd_core::plugin::{Finished, PostProcessor};
use rd_core::{Link, LinkId, LinkStatus, MediaItem, Package, PackageId, PackageList};
use rd_unpack::{
    ArchiveSet, ExtractOptions, ExtractPostProcessor, UnpackError, extract, find_archives,
};
use tempfile::TempDir;
use zip::write::SimpleFileOptions;
use zip::{AesMode, ZipWriter};

const KEEP: ExtractOptions = ExtractOptions {
    to_subfolder: true,
    delete_archives: false,
};

fn passwords(list: &[&str]) -> Vec<String> {
    list.iter().map(|p| (*p).to_owned()).collect()
}

fn only_set(files: &[PathBuf]) -> ArchiveSet {
    let mut sets = find_archives(files);
    assert_eq!(sets.len(), 1, "{sets:?}");
    sets.remove(0)
}

fn write_zip(path: &Path, entries: &[(&str, &str)], password: Option<&str>) {
    let mut zip = ZipWriter::new(File::create(path).unwrap());
    let mut options = SimpleFileOptions::default();
    if let Some(password) = password {
        options = options.with_aes_encryption(AesMode::Aes256, password);
    }
    for (name, content) in entries {
        zip.start_file(*name, options).unwrap();
        zip.write_all(content.as_bytes()).unwrap();
    }
    zip.finish().unwrap();
}

fn write_7z(path: &Path, password: Option<&str>) {
    let src = TempDir::new().unwrap();
    fs::create_dir(src.path().join("dir")).unwrap();
    fs::write(src.path().join("dir/inner.txt"), "seven").unwrap();
    match password {
        Some(p) => sevenz_rust2::compress_to_path_encrypted(src.path(), path, p.into()).unwrap(),
        None => sevenz_rust2::compress_to_path(src.path(), path).unwrap(),
    }
}

/// Cuts `path` into `parts` byte-split volumes `<path>.001`, ... and removes it.
fn split(path: &Path, parts: usize) -> Vec<PathBuf> {
    let bytes = fs::read(path).unwrap();
    fs::remove_file(path).unwrap();
    bytes
        .chunks(bytes.len().div_ceil(parts))
        .enumerate()
        .map(|(i, chunk)| {
            let volume = PathBuf::from(format!("{}.{:03}", path.display(), i + 1));
            fs::write(&volume, chunk).unwrap();
            volume
        })
        .collect()
}

fn fixture(dir: &TempDir, name: &str) -> PathBuf {
    let path = dir.path().join(name);
    fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name),
        &path,
    )
    .unwrap();
    path
}

fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[test]
fn zip_goes_to_subfolder_and_volumes_are_deleted_after_success() {
    let dir = TempDir::new().unwrap();
    let archive = dir.path().join("pack.zip");
    write_zip(&archive, &[("a.txt", "A"), ("sub/b.txt", "B")], None);

    let target = extract(&only_set(&[archive]), &[], ExtractOptions::default()).unwrap();

    assert_eq!(target, dir.path().join("pack"));
    assert_eq!(fs::read_to_string(target.join("sub/b.txt")).unwrap(), "B");
    assert_eq!(names_in(dir.path()), ["pack"]);
}

#[test]
fn split_zip_and_split_7z_are_joined() {
    let dir = TempDir::new().unwrap();
    let zip = dir.path().join("z.zip");
    write_zip(&zip, &[("a.txt", "joined zip")], None);
    let seven = dir.path().join("s.7z");
    write_7z(&seven, None);
    let mut volumes = split(&zip, 3);
    volumes.extend(split(&seven, 2));

    let sets = find_archives(&volumes);
    assert_eq!(sets.len(), 2);
    for set in &sets {
        extract(set, &[], ExtractOptions::default()).unwrap();
    }

    assert_eq!(
        fs::read_to_string(dir.path().join("z/a.txt")).unwrap(),
        "joined zip"
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("s/dir/inner.txt")).unwrap(),
        "seven"
    );
    assert_eq!(names_in(dir.path()), ["s", "z"]);
}

#[test]
fn encrypted_zip_and_7z_open_with_a_later_password_in_the_list() {
    let dir = TempDir::new().unwrap();
    let zip = dir.path().join("z.zip");
    write_zip(&zip, &[("a.txt", "secret")], Some("right"));
    let seven = dir.path().join("s.7z");
    write_7z(&seven, Some("right"));

    for archive in [zip, seven] {
        extract(
            &only_set(&[archive]),
            &passwords(&["package", "wrong", "right"]),
            KEEP,
        )
        .unwrap();
    }

    assert_eq!(
        fs::read_to_string(dir.path().join("z/a.txt")).unwrap(),
        "secret"
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("s/dir/inner.txt")).unwrap(),
        "seven"
    );
}

#[test]
fn no_fitting_password_means_password_needed_and_leaves_no_trace() {
    let dir = TempDir::new().unwrap();
    let zip = dir.path().join("z.zip");
    write_zip(&zip, &[("a.txt", "secret")], Some("right"));
    let seven = dir.path().join("s.7z");
    write_7z(&seven, Some("right"));

    for archive in [zip, seven] {
        let result = extract(
            &only_set(&[archive]),
            &passwords(&["wrong"]),
            ExtractOptions::default(),
        );
        assert!(
            matches!(result, Err(UnpackError::PasswordNeeded)),
            "{result:?}"
        );
    }

    assert_eq!(names_in(dir.path()), ["s.7z", "z.zip"]);
}

#[test]
fn rar4_and_rar5_fixtures_extract_with_and_without_password() {
    let dir = TempDir::new().unwrap();
    let cases = [
        ("rar4.rar", None, "VERSION"),
        ("rar5.rar", None, ".gitignore"),
        ("rar4-crypted.rar", Some("unrar"), ".gitignore"),
        ("rar5-crypted-headers.rar", Some("password"), ".gitignore"),
    ];
    for (name, password, file) in cases {
        let set = only_set(&[fixture(&dir, name)]);
        let list: Vec<String> = password.into_iter().map(str::to_owned).collect();

        let target = extract(&set, &list, ExtractOptions::default()).unwrap();

        assert!(fs::metadata(target.join(file)).unwrap().len() > 0, "{name}");
    }
    assert_eq!(
        names_in(dir.path()),
        ["rar4", "rar4-crypted", "rar5", "rar5-crypted-headers"]
    );
}

#[test]
fn rar_with_wrong_password_needs_password() {
    let dir = TempDir::new().unwrap();
    for name in ["rar4-crypted.rar", "rar5-crypted-headers.rar"] {
        let result = extract(
            &only_set(&[fixture(&dir, name)]),
            &passwords(&["wrong"]),
            KEEP,
        );
        assert!(
            matches!(result, Err(UnpackError::PasswordNeeded)),
            "{name}: {result:?}"
        );
    }
    assert_eq!(
        names_in(dir.path()),
        ["rar4-crypted.rar", "rar5-crypted-headers.rar"]
    );
}

#[test]
fn entries_escaping_the_target_are_refused_and_nothing_is_written() {
    for name in ["../evil.txt", "/abs.txt", "ok/../../evil.txt"] {
        let root = TempDir::new().unwrap();
        let downloads = root.path().join("downloads");
        fs::create_dir(&downloads).unwrap();
        let archive = downloads.join("bad.zip");
        write_zip(&archive, &[("first.txt", "1"), (name, "x")], None);

        let result = extract(&only_set(&[archive]), &[], ExtractOptions::default());

        assert!(
            matches!(result, Err(UnpackError::UnsafePath(_))),
            "{name}: {result:?}"
        );
        assert_eq!(names_in(root.path()), ["downloads"]);
        assert_eq!(names_in(&downloads), ["bad.zip"], "{name}");
    }
}

#[test]
fn escaping_7z_entry_is_refused() {
    let dir = TempDir::new().unwrap();
    let archive = dir.path().join("bad.7z");
    let mut writer = sevenz_rust2::ArchiveWriter::create(&archive).unwrap();
    writer
        .push_archive_entry(
            sevenz_rust2::ArchiveEntry::new_file("../evil.txt"),
            Some(&b"x"[..]),
        )
        .unwrap();
    writer.finish().unwrap();

    let result = extract(&only_set(&[archive]), &[], ExtractOptions::default());

    assert!(
        matches!(result, Err(UnpackError::UnsafePath(_))),
        "{result:?}"
    );
    assert_eq!(names_in(dir.path()), ["bad.7z"]);
}

#[test]
fn symlink_entries_are_refused() {
    let dir = TempDir::new().unwrap();
    let archive = dir.path().join("link.zip");
    let mut zip = ZipWriter::new(File::create(&archive).unwrap());
    zip.add_symlink("escape", "../../etc", SimpleFileOptions::default())
        .unwrap();
    zip.start_file("escape/passwd", SimpleFileOptions::default())
        .unwrap();
    zip.finish().unwrap();

    let result = extract(&only_set(&[archive]), &[], ExtractOptions::default());

    assert!(matches!(result, Err(UnpackError::Symlink(_))), "{result:?}");
    assert_eq!(names_in(dir.path()), ["link.zip"]);
}

#[test]
fn without_subfolder_files_land_next_to_the_archive_but_never_overwrite() {
    let dir = TempDir::new().unwrap();
    let archive = dir.path().join("flat.zip");
    write_zip(&archive, &[("a.txt", "new")], None);
    let flat = ExtractOptions {
        to_subfolder: false,
        delete_archives: true,
    };

    extract(&only_set(std::slice::from_ref(&archive)), &[], flat).unwrap();
    assert_eq!(names_in(dir.path()), ["a.txt"]);

    write_zip(&archive, &[("a.txt", "newer")], None);
    let result = extract(&only_set(&[archive]), &[], flat);

    assert!(matches!(result, Err(UnpackError::Exists(_))), "{result:?}");
    assert_eq!(fs::read_to_string(dir.path().join("a.txt")).unwrap(), "new");
    assert_eq!(names_in(dir.path()), ["a.txt", "flat.zip"]);
}

#[test]
fn stale_staging_folders_of_an_earlier_run_are_removed() {
    let dir = TempDir::new().unwrap();
    for stale in [".old.4000000000-0.rd-extract", ".legacy.rd-extract"] {
        fs::create_dir_all(dir.path().join(stale).join("half")).unwrap();
    }
    let archive = dir.path().join("pack.zip");
    write_zip(&archive, &[("a.txt", "A")], None);

    extract(&only_set(&[archive]), &[], ExtractOptions::default()).unwrap();

    assert_eq!(names_in(dir.path()), ["pack"]);
}

#[test]
fn rar_set_with_a_missing_volume_fails_and_leaves_no_trace() {
    let dir = TempDir::new().unwrap();
    let first = fixture(&dir, "archive.part1.rar");

    let result = extract(&only_set(&[first]), &[], ExtractOptions::default());

    assert!(matches!(result, Err(UnpackError::Archive(_))), "{result:?}");
    assert_eq!(names_in(dir.path()), ["archive.part1.rar"]);
}

fn package_of(dir: &Path, files: &[PathBuf]) -> Package {
    Package {
        id: PackageId(1),
        name: "Package".into(),
        folder: dir.to_path_buf(),
        list: PackageList::Downloads,
        subfolder: None,
        links: files
            .iter()
            .zip(1..)
            .map(|(file, id)| finished_link(id, file))
            .collect(),
    }
}

/// Needs `fixtures/multipart/` (see `fixtures/README.md`); skipped until it exists.
#[tokio::test]
async fn multi_part_rar_sets_extract_through_the_post_processor() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/multipart");
    let Ok(entries) = fs::read_dir(&source) else {
        eprintln!(
            "SKIPPED: no multi-part RAR fixtures in {}",
            source.display()
        );
        return;
    };
    let dir = TempDir::new().unwrap();
    let files: Vec<PathBuf> = entries
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext != "md"))
        .map(|path| {
            let copy = dir.path().join(path.file_name().unwrap());
            fs::copy(&path, &copy).unwrap();
            copy
        })
        .collect();
    let sets = find_archives(&files);
    assert!(!sets.is_empty());
    assert!(sets.iter().all(|set| set.volumes.len() > 1), "{sets:?}");
    let step = ExtractPostProcessor::new(
        ExtractOptions::default(),
        Arc::new(|_: &Package| passwords(&["wrong", "right"])),
    );

    step.run(&Finished::Package(&package_of(dir.path(), &files)))
        .await
        .unwrap();

    for set in &sets {
        let payload = dir.path().join(&set.name).join("payload.bin");
        assert!(fs::metadata(&payload).unwrap().len() > 0, "{}", set.name);
    }
    let mut names: Vec<String> = sets.iter().map(|set| set.name.clone()).collect();
    names.sort();
    assert_eq!(names_in(dir.path()), names);
}

fn finished_link(id: i64, file: &Path) -> Link {
    Link {
        id: LinkId(id),
        item: MediaItem {
            source_url: "https://example.com/f".parse().unwrap(),
            title: String::new(),
            file_name: String::new(),
            size: None,
            variants: Vec::new(),
            selected: 0,
            package_hint: None,
            headers: Vec::new(),
            restricted: false,
        },
        status: LinkStatus::Finished,
        // No part path: extraction must use the final path (the policy may have renamed the file).
        part_path: None,
        final_path: Some(file.to_path_buf()),
        state: None,
    }
}

#[tokio::test]
async fn post_processor_extracts_a_finished_package_with_its_password() {
    let dir = TempDir::new().unwrap();
    let volumes = {
        let zip = dir.path().join("movie.zip");
        write_zip(&zip, &[("movie.mkv", "frames")], Some("pkg"));
        split(&zip, 2)
    };
    let package = package_of(dir.path(), &volumes);
    let step = ExtractPostProcessor::new(
        ExtractOptions::default(),
        Arc::new(|_: &Package| passwords(&["pkg"])),
    );

    step.run(&Finished::Download {
        package: &package,
        link: &package.links[0],
    })
    .await
    .unwrap();
    assert_eq!(names_in(dir.path()), ["movie.zip.001", "movie.zip.002"]);

    step.run(&Finished::Package(&package)).await.unwrap();
    assert_eq!(
        fs::read_to_string(dir.path().join("movie/movie.mkv")).unwrap(),
        "frames"
    );
    assert_eq!(names_in(dir.path()), ["movie"]);
}
