use rd_core::{Language, Settings, Theme, VideoQuality};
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
