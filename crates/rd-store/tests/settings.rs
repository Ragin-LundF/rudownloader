use rd_core::{
    Account, AccountId, AccountSource, Browser, Language, Settings, Theme, VideoQuality,
};
use rd_store::{load_settings, save_settings};

#[test]
fn missing_file_gives_decided_defaults() {
    let dir = tempfile::tempdir().unwrap();

    let settings = load_settings(&dir.path().join("settings.toml")).unwrap();

    assert_eq!(settings, Settings::default());
    assert_eq!(settings.preferred_video_quality, VideoQuality::Highest);
    assert!(!settings.clipboard_monitoring);
    assert!(settings.delete_archives_after_extract);
    assert_eq!(settings.max_parallel_downloads, 3);
}

#[test]
fn settings_with_plugin_section_survive_save_and_load() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.toml");
    let mut settings = Settings {
        language: Language::De,
        preferred_video_quality: VideoQuality::P1080,
        subtitle_language: Some("de".to_owned()),
        ffmpeg_path: Some("/opt/ffmpeg".into()),
        speed_limit_enabled: true,
        accounts: vec![
            Account {
                id: AccountId::generate(),
                site: "youtube".to_owned(),
                enabled: true,
                source: AccountSource::Browser {
                    browser: Browser::Chrome,
                    profile: Some("Profile 1".to_owned()),
                },
                label: None,
            },
            Account {
                id: AccountId::generate(),
                site: "youtube".to_owned(),
                enabled: false,
                source: AccountSource::CookieFile {
                    file_name: "cookies.txt".to_owned(),
                },
                label: Some("spare".to_owned()),
            },
        ],
        ..Settings::default()
    };
    settings.plugins.insert(
        "extractor".to_owned(),
        toml::from_str("[magentamusik]\nquality = \"best\"").unwrap(),
    );

    save_settings(&path, &settings).unwrap();

    assert!(
        std::fs::read_to_string(&path)
            .unwrap()
            .contains("[extractor.magentamusik]")
    );
    assert_eq!(load_settings(&path).unwrap(), settings);
}

#[test]
fn partial_file_keeps_defaults_and_unknown_keys() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.toml");
    std::fs::write(&path, "theme = \"dark\"\nfrom_newer_version = 5\n").unwrap();

    let settings = load_settings(&path).unwrap();

    assert_eq!(settings.theme, Theme::Dark);
    assert_eq!(
        settings.chunks_per_download,
        Settings::default().chunks_per_download
    );
    assert_eq!(settings.plugins["from_newer_version"].as_integer(), Some(5));
}

#[test]
fn accounts_load_from_toml_and_ignore_fields_of_newer_versions() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.toml");
    std::fs::write(
        &path,
        "[[accounts]]\n\
         id = \"6f1c2b9e-3a4d-4e5f-8a7b-1c2d3e4f5a6b\"\n\
         site = \"youtube\"\n\
         enabled = true\n\
         from_newer_version = 1\n\
         source = { type = \"browser\", browser = \"safari\" }\n",
    )
    .unwrap();

    let settings = load_settings(&path).unwrap();

    assert_eq!(settings.accounts.len(), 1);
    assert_eq!(
        settings.accounts[0].source,
        AccountSource::Browser {
            browser: Browser::Safari,
            profile: None
        }
    );
}

#[test]
fn accounts_with_an_unknown_browser_or_source_type_load_and_save_back_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.toml");
    std::fs::write(
        &path,
        "max_parallel_downloads = 7\n\
         [[accounts]]\n\
         id = \"6f1c2b9e-3a4d-4e5f-8a7b-1c2d3e4f5a6b\"\n\
         site = \"youtube\"\n\
         enabled = true\n\
         source = { type = \"browser\", browser = \"opera\", profile = \"Default\" }\n\
         [[accounts]]\n\
         id = \"7f1c2b9e-3a4d-4e5f-8a7b-1c2d3e4f5a6b\"\n\
         site = \"youtube\"\n\
         enabled = true\n\
         source = { type = \"passkey\", vault = \"x\" }\n",
    )
    .unwrap();

    let settings = load_settings(&path).unwrap();

    assert_eq!(settings.max_parallel_downloads, 7);
    assert_eq!(
        settings.accounts[0].source,
        AccountSource::Browser {
            browser: Browser::Unknown("opera".to_owned()),
            profile: Some("Default".to_owned())
        }
    );
    assert!(matches!(
        settings.accounts[1].source,
        AccountSource::Other(_)
    ));

    save_settings(&path, &settings).unwrap();
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(saved.contains("\"opera\""), "{saved}");
    assert!(
        saved.contains("\"passkey\"") && saved.contains("vault"),
        "{saved}"
    );
    assert_eq!(load_settings(&path).unwrap().accounts, settings.accounts);
}
