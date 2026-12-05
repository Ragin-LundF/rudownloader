//! UI strings in English and German: one embedded table per language with the same keys. A key the
//! German table lacks falls back to English; an unknown key shows itself.

mod de;
mod en;

use std::collections::HashMap;
use std::fmt::Display;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use rd_core::Language;

static GERMAN: AtomicBool = AtomicBool::new(false);

/// Every string is looked up per frame, so a switch shows on the next frame.
pub fn set_language(language: Language) {
    GERMAN.store(language == Language::De, Ordering::Relaxed);
}

pub fn t(key: &'static str) -> &'static str {
    lookup(key, GERMAN.load(Ordering::Relaxed))
}

fn lookup(key: &'static str, german_wanted: bool) -> &'static str {
    static TABLES: OnceLock<[HashMap<&str, &str>; 2]> = OnceLock::new();
    let [english, german] = TABLES.get_or_init(|| {
        [
            en::STRINGS.iter().copied().collect(),
            de::STRINGS.iter().copied().collect(),
        ]
    });
    let local = german_wanted.then(|| german.get(key)).flatten();
    local.or_else(|| english.get(key)).copied().unwrap_or(key)
}

/// [`t`] with `{name}` placeholders filled in.
pub fn tr(key: &'static str, args: &[(&str, &dyn Display)]) -> String {
    args.iter().fold(t(key).to_owned(), |text, (name, value)| {
        text.replace(&format!("{{{name}}}"), &value.to_string())
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::Path;

    use super::*;

    fn keys(table: &[(&str, &str)]) -> BTreeSet<String> {
        table.iter().map(|(key, _)| (*key).to_owned()).collect()
    }

    #[test]
    fn both_tables_have_the_same_keys_once() {
        assert_eq!(
            keys(en::STRINGS).len(),
            en::STRINGS.len(),
            "duplicate English key"
        );
        assert_eq!(
            keys(de::STRINGS).len(),
            de::STRINGS.len(),
            "duplicate German key"
        );
        assert_eq!(keys(en::STRINGS), keys(de::STRINGS));
    }

    #[test]
    fn placeholders_match_in_both_languages() {
        let german: HashMap<_, _> = de::STRINGS.iter().copied().collect();
        let names = |text: &str| -> BTreeSet<String> {
            text.split('{')
                .skip(1)
                .filter_map(|part| part.split_once('}').map(|(name, _)| name.to_owned()))
                .collect()
        };
        for (key, english) in en::STRINGS {
            let local = german.get(key).copied().unwrap_or_default();
            assert_eq!(names(english), names(local), "{key}");
        }
    }

    /// Every `t("…")` / `tr("…"` in the UI sources names a key of the English table.
    #[test]
    fn every_key_used_in_the_ui_exists() {
        let known = keys(en::STRINGS);
        let mut missing = Vec::new();
        visit(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("src/ui")
                .as_path(),
            &mut |text| {
                for (at, _) in text.match_indices("(\"") {
                    let name_start = text[..at]
                        .char_indices()
                        .rev()
                        .find(|(_, c)| !(c.is_alphanumeric() || *c == '_'))
                        .map_or(0, |(i, c)| i + c.len_utf8());
                    if !matches!(&text[name_start..at], "t" | "tr") {
                        continue;
                    }
                    let key = text[at + 2..].split('"').next().unwrap_or_default();
                    if !known.contains(key) {
                        missing.push(key.to_owned());
                    }
                }
            },
        );
        assert!(missing.is_empty(), "keys missing in en.rs: {missing:?}");
    }

    /// Keys reached through tables instead of a `t("…")` literal. Values without a dot are shown as
    /// they are ("yt-dlp", "Esc").
    #[test]
    fn every_key_in_the_ui_tables_exists() {
        let known = keys(en::STRINGS);
        let rows = crate::ui::settings::rows::GROUPS
            .iter()
            .flat_map(|(group, rows)| {
                let texts = rows.iter().flat_map(|row| {
                    let (label, description) = row.texts();
                    std::iter::once(label).chain(description)
                });
                std::iter::once(*group).chain(texts)
            });
        let shortcuts = crate::ui::SHORTCUTS
            .iter()
            .flat_map(|(action, keys)| [*action, *keys]);
        let missing: Vec<&str> = rows
            .chain(shortcuts)
            .filter(|key| key.contains('.') && !known.contains(*key))
            .collect();
        assert!(missing.is_empty(), "keys missing in en.rs: {missing:?}");
    }

    fn visit(dir: &Path, check: &mut impl FnMut(&str)) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                visit(&path, check);
            } else if path.extension().is_some_and(|ext| ext == "rs")
                && !path.ends_with("i18n/mod.rs")
            {
                check(&std::fs::read_to_string(&path).unwrap());
            }
        }
    }

    #[test]
    fn german_comes_from_its_table_and_unknown_keys_show_themselves() {
        let (key, german) = de::STRINGS[0];
        assert_eq!(lookup(key, true), german);
        assert_eq!(lookup("no.such.key", true), "no.such.key");
        assert_eq!(
            tr("add.found_many", &[("count", &3)]),
            t("add.found_many").replace("{count}", "3")
        );
    }
}
