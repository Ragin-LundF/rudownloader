use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ArchiveKind {
    Zip,
    SevenZip,
    Rar,
}

/// One archive with all its volumes, first volume first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveSet {
    pub kind: ArchiveKind,
    /// File name without volume and archive extensions, e.g. `movie` for `movie.part01.rar`.
    pub name: String,
    pub volumes: Vec<PathBuf>,
}

/// How volumes are numbered; the number of the first volume.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Naming {
    Single,
    /// `name.part1.rar`, `name.part2.rar`, ...
    PartRar,
    /// `name.rar`, `name.r00`, `name.r01`, ... (`.rar` counts as 0)
    OldRar,
    /// `name.7z.001`, `name.zip.001`, ... (plain byte splits)
    Split,
}

impl Naming {
    fn first(self) -> u32 {
        match self {
            Self::OldRar => 0,
            _ => 1,
        }
    }
}

/// Groups finished files into archives and returns those whose volumes are all present (numbers
/// contiguous from the first volume). The last volume can't be told from names, so this is meant to run
/// when the whole package is done.
pub fn find_archives(files: &[PathBuf]) -> Vec<ArchiveSet> {
    let mut groups: BTreeMap<_, Vec<(u32, &PathBuf)>> = BTreeMap::new();
    for file in files {
        let Some(name) = file.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if let Some((base, kind, naming, number)) = parse(name) {
            let key = (
                file.parent().map(Path::to_path_buf),
                base.to_lowercase(),
                kind,
                naming,
            );
            groups.entry(key).or_default().push((number, file));
        }
    }
    groups
        .into_iter()
        .filter_map(|((_, _, kind, naming), mut volumes)| {
            volumes.sort_by_key(|(number, _)| *number);
            let complete = volumes
                .iter()
                .zip(naming.first()..)
                .all(|((n, _), want)| *n == want);
            if !complete || (naming == Naming::Single && volumes.len() > 1) {
                return None;
            }
            let first = volumes.first()?.1.file_name()?.to_str()?;
            Some(ArchiveSet {
                kind,
                name: parse(first)?.0.to_owned(),
                volumes: volumes.into_iter().map(|(_, path)| path.clone()).collect(),
            })
        })
        .collect()
}

fn parse(name: &str) -> Option<(&str, ArchiveKind, Naming, u32)> {
    // ASCII lowercase keeps byte offsets, so `base` can be cut from the original name.
    let lower = name.to_ascii_lowercase();
    let (stem, ext) = lower.rsplit_once('.')?;
    let base = |len: usize| name.get(..len).filter(|b| !b.is_empty());
    let number = |digits: &str| {
        digits
            .bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| digits.parse().ok())?
    };
    match ext {
        "zip" => Some((base(stem.len())?, ArchiveKind::Zip, Naming::Single, 1)),
        "7z" => Some((base(stem.len())?, ArchiveKind::SevenZip, Naming::Single, 1)),
        "rar" => match stem
            .rsplit_once(".part")
            .and_then(|(b, n)| Some((b, number(n)?)))
        {
            Some((b, n)) => Some((base(b.len())?, ArchiveKind::Rar, Naming::PartRar, n)),
            None => Some((base(stem.len())?, ArchiveKind::Rar, Naming::OldRar, 0)),
        },
        _ if ext.len() == 3 && ext.starts_with('r') => {
            let n: u32 = number(&ext[1..])?;
            Some((base(stem.len())?, ArchiveKind::Rar, Naming::OldRar, n + 1))
        }
        _ if ext.len() == 3 => {
            let n = number(ext)?;
            let (b, kind) = match stem.rsplit_once('.')? {
                (b, "zip") => (b, ArchiveKind::Zip),
                (b, "7z") => (b, ArchiveKind::SevenZip),
                _ => return None,
            };
            Some((base(b.len())?, kind, Naming::Split, n))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sets(names: &[&str]) -> Vec<(ArchiveKind, String, Vec<String>)> {
        let files: Vec<PathBuf> = names.iter().map(|n| Path::new("/d").join(n)).collect();
        find_archives(&files)
            .into_iter()
            .map(|s| {
                let volumes = s
                    .volumes
                    .iter()
                    .map(|v| v.file_name().unwrap().to_string_lossy().into_owned());
                (s.kind, s.name, volumes.collect())
            })
            .collect()
    }

    #[test]
    fn groups_all_naming_schemes_first_volume_first() {
        let found = sets(&[
            "Movie.part2.rar",
            "Movie.part01.rar",
            "old.r00",
            "old.rar",
            "old.r01",
            "b.7z.002",
            "b.7z.001",
            "c.zip.001",
            "single.ZIP",
            "s.7z",
            "notes.txt",
            "x.001",
        ]);
        assert_eq!(
            found,
            vec![
                (
                    ArchiveKind::SevenZip,
                    "b".into(),
                    vec!["b.7z.001".into(), "b.7z.002".into()]
                ),
                (ArchiveKind::Zip, "c".into(), vec!["c.zip.001".into()]),
                (
                    ArchiveKind::Rar,
                    "Movie".into(),
                    vec!["Movie.part01.rar".into(), "Movie.part2.rar".into()]
                ),
                (
                    ArchiveKind::Rar,
                    "old".into(),
                    vec!["old.rar".into(), "old.r00".into(), "old.r01".into()]
                ),
                (ArchiveKind::SevenZip, "s".into(), vec!["s.7z".into()]),
                (ArchiveKind::Zip, "single".into(), vec!["single.ZIP".into()]),
            ]
        );
    }

    #[test]
    fn skips_sets_with_missing_volumes() {
        assert!(sets(&["a.part2.rar", "a.part3.rar"]).is_empty());
        assert!(sets(&["a.part1.rar", "a.part3.rar"]).is_empty());
        assert!(sets(&["o.r00", "o.r01"]).is_empty());
        assert!(sets(&["b.7z.001", "b.7z.003"]).is_empty());
    }
}
