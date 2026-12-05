// Marks helper fns as test code, so `allow-unwrap-in-tests` covers them too (not only #[test] fns).
#![cfg(test)]

use rd_core::Settings;
use rd_store::{
    MemoryPasswords, PasswordError, PasswordStore, load_settings, migrate_plain_passwords,
    plain_passwords, save_settings,
};

fn settings_from(text: &str) -> Settings {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.toml");
    std::fs::write(&path, text).unwrap();
    load_settings(&path).unwrap()
}

#[test]
fn plain_passwords_move_to_the_store_and_leave_the_settings_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.toml");
    std::fs::write(
        &path,
        "max_parallel_downloads = 5\narchive_passwords = [\"new\", \"kept\", \"\"]\n",
    )
    .unwrap();
    let mut settings = load_settings(&path).unwrap();
    let store = MemoryPasswords::default();
    store.save(&["kept".to_owned(), "old".to_owned()]).unwrap();

    let changed = migrate_plain_passwords(&mut settings, &store).unwrap();
    save_settings(&path, &settings).unwrap();

    assert!(changed);
    assert_eq!(store.load().unwrap(), ["kept", "old", "new"]);
    let written = std::fs::read_to_string(&path).unwrap();
    assert!(!written.contains("archive_passwords"), "{written}");
    assert!(!written.contains("new"), "{written}");
    assert_eq!(load_settings(&path).unwrap().max_parallel_downloads, 5);
}

#[test]
fn settings_without_plain_passwords_stay_unchanged() {
    let mut settings = settings_from("max_parallel_downloads = 5\n");
    let store = MemoryPasswords::default();

    assert!(!migrate_plain_passwords(&mut settings, &store).unwrap());
    assert!(store.load().unwrap().is_empty());
}

struct BrokenKeychain;

impl PasswordStore for BrokenKeychain {
    fn load(&self) -> Result<Vec<String>, PasswordError> {
        Ok(Vec::new())
    }

    fn save(&self, _: &[String]) -> Result<(), PasswordError> {
        Err(PasswordError("locked".to_owned()))
    }
}

#[test]
fn plain_passwords_stay_in_the_settings_while_the_keychain_fails() {
    let mut settings = settings_from("archive_passwords = \"secret\"\n");

    assert!(migrate_plain_passwords(&mut settings, &BrokenKeychain).is_err());
    assert!(settings.plugins.contains_key("archive_passwords"));
}

#[test]
fn plain_numbers_are_kept_as_their_text() {
    let settings = settings_from("archive_passwords = [\"word\", 1234, 1.5]\n");

    assert_eq!(plain_passwords(&settings), ["word", "1234", "1.5"]);
}
