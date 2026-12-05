//! The rows of the Settings page: what each shows and the control that edits it.

use std::path::PathBuf;

use eframe::egui::{self, ComboBox, DragValue, RichText, Spinner, TextEdit, Ui};
use rd_core::{FileExistsPolicy, FinishedCleanup, Language, Settings, Theme, VideoQuality};

use super::passwords::PasswordEditor;
use crate::core::{Command, Core, Snapshot};
use crate::ui::i18n::{t, tr};
use crate::ui::theme::Palette;

const MB: u64 = 1_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Row {
    Folder,
    Theme,
    Language,
    Parallel,
    PerHost,
    Chunks,
    SpeedLimit,
    FileExists,
    FinishedCleanup,
    Quality,
    Subtitles,
    Extract,
    DeleteArchives,
    Passwords,
    Clipboard,
    ClickNLoad,
    YtDlpEnabled,
    YtDlpPath,
    FfmpegPath,
    YtDlpStatus,
    DenoStatus,
    FfmpegStatus,
}

/// One entry of the sub-navigation: what the page shows when it is selected.
pub struct Group {
    /// Checked to render with the bundled fonts: "◐", "⧉" and "⇅" have no glyph (debug builds panic).
    pub icon: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub rows: &'static [Row],
}

pub const GROUPS: [Group; 7] = [
    Group {
        icon: "↓",
        title: "settings.group.downloads",
        description: "settings.group.downloads_hint",
        rows: &[
            Row::Folder,
            Row::FileExists,
            Row::Parallel,
            Row::FinishedCleanup,
        ],
    },
    Group {
        icon: "⚡",
        title: "settings.group.connection",
        description: "settings.group.connection_hint",
        rows: &[Row::PerHost, Row::Chunks, Row::SpeedLimit],
    },
    Group {
        icon: "▶",
        title: "settings.group.video",
        description: "settings.group.video_hint",
        rows: &[Row::Quality, Row::Subtitles, Row::YtDlpEnabled],
    },
    Group {
        icon: "🗄",
        title: "settings.group.archives",
        description: "settings.group.archives_hint",
        rows: &[Row::Extract, Row::DeleteArchives, Row::Passwords],
    },
    Group {
        icon: "📋",
        title: "settings.group.integration",
        description: "settings.group.integration_hint",
        rows: &[Row::Clipboard, Row::ClickNLoad],
    },
    Group {
        icon: "🛠",
        title: "settings.group.tools",
        description: "settings.group.tools_hint",
        rows: &[
            Row::YtDlpStatus,
            Row::DenoStatus,
            Row::FfmpegStatus,
            Row::YtDlpPath,
            Row::FfmpegPath,
        ],
    },
    Group {
        icon: "🎨",
        title: "settings.group.appearance",
        description: "settings.group.appearance_hint",
        rows: &[Row::Theme, Row::Language],
    },
];

/// The rows matching `query` (lower case, not empty) as (index in [`GROUPS`], rows), groups
/// without a match left out.
pub fn search(query: &str) -> Vec<(usize, Vec<Row>)> {
    GROUPS
        .iter()
        .enumerate()
        .filter_map(|(index, group)| {
            let rows: Vec<Row> = group
                .rows
                .iter()
                .copied()
                .filter(|row| row.matches(group.title, query))
                .collect();
            (!rows.is_empty()).then_some((index, rows))
        })
        .collect()
}

impl Row {
    /// Label and description keys.
    pub fn texts(self) -> (&'static str, Option<&'static str>) {
        let (label, description) = match self {
            Self::Folder => ("settings.folder", "settings.folder_hint"),
            Self::Theme => ("settings.theme", "settings.theme_hint"),
            Self::Language => ("settings.language", ""),
            Self::Parallel => ("settings.parallel", "settings.parallel_hint"),
            Self::PerHost => ("settings.per_host", "settings.per_host_hint"),
            Self::Chunks => ("settings.chunks", "settings.chunks_hint"),
            Self::SpeedLimit => ("settings.speed_limit", "settings.speed_limit_hint"),
            Self::FileExists => ("settings.file_exists", ""),
            Self::FinishedCleanup => (
                "settings.finished_cleanup",
                "settings.finished_cleanup_hint",
            ),
            Self::Quality => ("settings.quality", "settings.quality_hint"),
            Self::Subtitles => ("settings.subtitles", "settings.subtitles_hint"),
            Self::Extract => ("settings.extract", "settings.extract_hint"),
            Self::DeleteArchives => ("settings.delete_archives", "settings.delete_archives_hint"),
            Self::Passwords => ("settings.passwords", "settings.passwords_hint"),
            Self::Clipboard => ("settings.clipboard", "settings.clipboard_hint"),
            Self::ClickNLoad => ("settings.cnl", "settings.cnl_hint"),
            Self::YtDlpEnabled => ("settings.ytdlp_enabled", "settings.ytdlp_enabled_hint"),
            Self::YtDlpPath => ("settings.ytdlp_path", "settings.path_hint"),
            Self::FfmpegPath => ("settings.ffmpeg_path", "settings.path_hint"),
            Self::YtDlpStatus => ("yt-dlp", "settings.ytdlp_status_hint"),
            Self::DenoStatus => ("deno", "settings.deno_status_hint"),
            Self::FfmpegStatus => ("ffmpeg", "settings.ffmpeg_status_hint"),
        };
        (label, (!description.is_empty()).then_some(description))
    }

    /// `query` is lower case; the group name counts too.
    pub fn matches(self, group: &'static str, query: &str) -> bool {
        let (label, description) = self.texts();
        [Some(group), Some(label), description]
            .into_iter()
            .flatten()
            .any(|key| t(key).to_lowercase().contains(query))
    }
}

/// Text fields are edited as text and saved when they lose the focus.
pub struct Texts {
    folder: String,
    /// Why the typed folder was not taken (a string key).
    folder_error: Option<&'static str>,
    ytdlp: String,
    ffmpeg: String,
    subtitles: String,
}

impl Texts {
    pub fn of(settings: &Settings) -> Self {
        Self {
            folder: settings.download_folder.display().to_string(),
            folder_error: None,
            ytdlp: shown(&settings.ytdlp_path),
            ffmpeg: shown(&settings.ffmpeg_path),
            subtitles: settings.subtitle_language.clone().unwrap_or_default(),
        }
    }
}

fn shown(path: &Option<PathBuf>) -> String {
    path.as_ref()
        .map(|path| path.display().to_string())
        .unwrap_or_default()
}

/// A leading `~` is the home folder. Only absolute paths: a relative one would depend on where the
/// app was started. Errors are string keys.
fn folder_path(typed: &str) -> Result<PathBuf, &'static str> {
    let home_relative = typed
        .strip_prefix('~')
        .filter(|rest| rest.is_empty() || rest.starts_with('/'));
    let path = match (home_relative, std::env::home_dir()) {
        (Some(rest), Some(home)) => home.join(rest.trim_start_matches('/')),
        _ => PathBuf::from(typed),
    };
    if !path.is_absolute() {
        return Err("settings.folder_not_absolute");
    }
    if path.is_file() {
        return Err("settings.folder_is_file");
    }
    Ok(path)
}

/// Draws the control of `row`, laid out right to left; returns whether `draft` changed.
pub fn control(
    ui: &mut Ui,
    row: Row,
    draft: &mut Settings,
    texts: &mut Texts,
    core: &Core,
    snapshot: &Snapshot,
    passwords: &mut PasswordEditor,
) -> bool {
    let label = t(row.texts().0);
    match row {
        // shortcut: no folder picker (rfd is not a dependency); add one when a native dialog crate is in.
        Row::Folder => {
            let saved = || draft.download_folder.display().to_string();
            let typed = text(ui, &mut texts.folder, saved, label, "", 300.0);
            let changed = match typed.map(|typed| folder_path(&typed)) {
                Some(Ok(path)) => {
                    texts.folder_error = None;
                    texts.folder = path.display().to_string();
                    let changed = path != draft.download_folder;
                    draft.download_folder = path;
                    changed
                }
                Some(Err(key)) => {
                    texts.folder_error = Some(key);
                    false
                }
                None => false,
            };
            if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                texts.folder_error = None;
            }
            if let Some(key) = texts.folder_error {
                let p = Palette::of(ui.ctx());
                ui.label(RichText::new(t(key)).size(12.0).color(p.err));
            }
            changed
        }
        Row::Theme => choice(
            ui,
            label,
            &mut draft.theme,
            &[
                (Theme::System, t("settings.theme_system")),
                (Theme::Light, t("settings.theme_light")),
                (Theme::Dark, t("settings.theme_dark")),
            ],
        ),
        Row::Language => choice(
            ui,
            label,
            &mut draft.language,
            &[(Language::En, "English"), (Language::De, "Deutsch")],
        ),
        Row::Parallel => stepper(ui, label, &mut draft.max_parallel_downloads, 20),
        Row::PerHost => stepper(ui, label, &mut draft.max_downloads_per_host, 20),
        Row::Chunks => stepper(ui, label, &mut draft.chunks_per_download, 16),
        Row::SpeedLimit => speed_limit(ui, draft),
        Row::FileExists => choice(
            ui,
            label,
            &mut draft.file_exists,
            &[
                (FileExistsPolicy::Ask, t("settings.exists_ask")),
                (FileExistsPolicy::Skip, t("settings.exists_skip")),
                (FileExistsPolicy::Rename, t("settings.exists_rename")),
                (FileExistsPolicy::Overwrite, t("settings.exists_overwrite")),
            ],
        ),
        Row::FinishedCleanup => choice(
            ui,
            label,
            &mut draft.finished_cleanup,
            &[
                (FinishedCleanup::Never, t("settings.cleanup_never")),
                (
                    FinishedCleanup::WhenPackageFinished,
                    t("settings.cleanup_package"),
                ),
                (FinishedCleanup::AtStart, t("settings.cleanup_start")),
            ],
        ),
        Row::Quality => choice(
            ui,
            label,
            &mut draft.preferred_video_quality,
            &[
                (VideoQuality::Highest, t("add.highest")),
                (VideoQuality::P2160, "2160p (4K)"),
                (VideoQuality::P1440, "1440p"),
                (VideoQuality::P1080, "1080p"),
                (VideoQuality::P720, "720p"),
                (VideoQuality::AudioOnly, t("settings.audio_only")),
            ],
        ),
        Row::Subtitles => {
            let hint = t("settings.subtitles_system");
            let saved = || draft.subtitle_language.clone().unwrap_or_default();
            let language = text(ui, &mut texts.subtitles, saved, label, hint, 160.0);
            set_optional(language, &mut draft.subtitle_language)
        }
        Row::Extract => toggle(ui, label, &mut draft.extract_to_subfolder),
        Row::DeleteArchives => toggle(ui, label, &mut draft.delete_archives_after_extract),
        Row::Passwords => {
            if ui.button(t("settings.passwords_edit")).clicked() {
                passwords.open(ui.ctx());
            }
            false
        }
        Row::Clipboard => toggle(ui, label, &mut draft.clipboard_monitoring),
        Row::ClickNLoad => toggle(ui, label, &mut draft.click_n_load),
        Row::YtDlpEnabled => toggle(ui, label, &mut draft.ytdlp_enabled),
        Row::YtDlpPath => {
            let hint = t("settings.path_auto");
            let saved = || shown(&draft.ytdlp_path);
            let path = text(ui, &mut texts.ytdlp, saved, label, hint, 300.0);
            set_optional(path, &mut draft.ytdlp_path)
        }
        Row::FfmpegPath => {
            let hint = t("settings.path_auto");
            let saved = || shown(&draft.ffmpeg_path);
            let path = text(ui, &mut texts.ffmpeg, saved, label, hint, 300.0);
            set_optional(path, &mut draft.ffmpeg_path)
        }
        Row::YtDlpStatus => {
            ytdlp_status(ui, core, snapshot);
            false
        }
        Row::DenoStatus => {
            let deno = snapshot.tools.deno.as_ref();
            found(
                ui,
                deno.map(|version| version.to_owned()),
                t("settings.deno_missing"),
            );
            false
        }
        Row::FfmpegStatus => {
            let ffmpeg = snapshot.tools.ffmpeg.as_ref();
            let path = ffmpeg.map(|path| path.display().to_string());
            found(ui, path, t("settings.ffmpeg_missing"));
            false
        }
    }
}

fn toggle(ui: &mut Ui, label: &str, value: &mut bool) -> bool {
    let response = ui.checkbox(value, "");
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, true, *value, label));
    response.changed()
}

fn stepper(ui: &mut Ui, label: &str, value: &mut u32, max: u32) -> bool {
    let response = ui.add(DragValue::new(value).range(1..=max));
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::SpinButton, true, label));
    settled(&response)
}

/// A drag value is saved once the drag ends, not on every frame of it.
fn settled(response: &egui::Response) -> bool {
    response.drag_stopped() || (response.changed() && !response.dragged())
}

fn choice<T: Copy + PartialEq>(
    ui: &mut Ui,
    label: &str,
    value: &mut T,
    options: &[(T, &str)],
) -> bool {
    let before = *value;
    let selected = options
        .iter()
        .find(|(option, _)| option == value)
        .map_or("", |(_, name)| name);
    ComboBox::from_id_salt(label)
        .selected_text(selected)
        .width(200.0)
        .show_ui(ui, |ui| {
            for (option, name) in options {
                ui.selectable_value(value, *option, *name);
            }
        });
    *value != before
}

/// The trimmed text once the field loses the focus (Enter or clicking away); Escape puts the
/// `saved` text back instead.
fn text(
    ui: &mut Ui,
    value: &mut String,
    saved: impl FnOnce() -> String,
    label: &str,
    hint: &str,
    width: f32,
) -> Option<String> {
    let response = ui.add(
        TextEdit::singleline(value)
            .hint_text(hint)
            .desired_width(width),
    );
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::TextInput, true, label));
    if !response.lost_focus() {
        return None;
    }
    if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
        *value = saved();
        return None;
    }
    Some(value.trim().to_owned())
}

/// Blank = `None` (automatic / system default).
fn set_optional<T: PartialEq + From<String>>(text: Option<String>, value: &mut Option<T>) -> bool {
    let Some(text) = text else {
        return false;
    };
    let new = (!text.is_empty()).then(|| T::from(text));
    let changed = new != *value;
    *value = new;
    changed
}

fn speed_limit(ui: &mut Ui, draft: &mut Settings) -> bool {
    let mut changed = false;
    if draft.speed_limit_enabled {
        let mut megabytes = (draft.speed_limit_bytes_per_sec / MB).max(1);
        let response = ui.add(
            DragValue::new(&mut megabytes)
                .range(1..=1000)
                .suffix(" MB/s"),
        );
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::Role::SpinButton, true, t("settings.speed_limit"))
        });
        if response.changed() {
            draft.speed_limit_bytes_per_sec = megabytes * MB;
        }
        changed = settled(&response);
    }
    let label = t("settings.speed_limit_on");
    changed | ui.checkbox(&mut draft.speed_limit_enabled, label).changed()
}

fn found(ui: &mut Ui, value: Option<String>, missing: &str) {
    let p = Palette::of(ui.ctx());
    match value {
        Some(value) => ui.label(RichText::new(format!("✓ {value}")).color(p.ok)),
        None => ui.label(RichText::new(missing).color(p.warn)),
    };
}

/// Version, update notice and the Install / Update / Check now buttons; nothing downloads without a click.
fn ytdlp_status(ui: &mut Ui, core: &Core, snapshot: &Snapshot) {
    let p = Palette::of(ui.ctx());
    let tools = &snapshot.tools;
    if tools.busy {
        ui.add(Spinner::new().size(16.0));
    } else {
        if ui.button(t("settings.check_now")).clicked() {
            core.send(Command::CheckToolUpdates);
        }
        let install = match (&tools.ytdlp, &tools.ytdlp_update) {
            (None, _) => Some(t("settings.install")),
            (Some(_), Some(_)) => Some(t("settings.update")),
            (Some(_), None) => None,
        };
        if let Some(label) = install
            && ui.button(label).clicked()
        {
            core.send(Command::InstallYtDlp);
        }
    }
    ui.vertical(|ui| {
        match (&tools.ytdlp, &tools.ytdlp_update) {
            (Some(version), Some(latest)) => {
                let text = tr(
                    "settings.update_available",
                    &[("from", version), ("to", latest)],
                );
                ui.label(RichText::new(text).color(p.warn));
            }
            (Some(version), None) => {
                ui.label(RichText::new(format!("✓ {version}")).color(p.ok));
            }
            (None, _) => {
                ui.label(RichText::new(t("settings.ytdlp_missing")).color(p.warn));
            }
        }
        if let Some(error) = &tools.error {
            ui.label(RichText::new(error).size(12.0).color(p.err));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_finds_rows_across_groups_and_whole_groups_by_their_title() {
        let titles = |query: &str| -> Vec<(&str, Vec<Row>)> {
            search(query)
                .into_iter()
                .map(|(index, rows)| (GROUPS[index].title, rows))
                .collect()
        };

        assert_eq!(
            titles("folder"),
            [
                ("settings.group.downloads", vec![Row::Folder]),
                ("settings.group.archives", vec![Row::Extract]),
            ]
        );
        assert_eq!(
            titles("archives"),
            [(
                "settings.group.archives",
                vec![Row::Extract, Row::DeleteArchives, Row::Passwords]
            )]
        );
        assert!(search("no such setting").is_empty());
    }

    #[test]
    fn folder_takes_home_relative_and_absolute_paths_but_no_relative_one_or_file() {
        let home = std::env::home_dir().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("note.txt");
        std::fs::write(&file, "x").unwrap();

        assert_eq!(folder_path("~/Downloads"), Ok(home.join("Downloads")));
        assert_eq!(folder_path("~"), Ok(home));
        assert_eq!(
            folder_path(dir.path().to_str().unwrap()),
            Ok(dir.path().to_path_buf())
        );
        assert_eq!(folder_path("~other/x"), Err("settings.folder_not_absolute"));
        assert_eq!(
            folder_path("Downloads"),
            Err("settings.folder_not_absolute")
        );
        assert_eq!(
            folder_path(file.to_str().unwrap()),
            Err("settings.folder_is_file")
        );
    }
}
