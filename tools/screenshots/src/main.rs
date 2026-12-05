//! Renders the README screenshots headlessly from the real `App` (egui_kittest + wgpu).
//!
//! `rd-screenshots <output dir> <work dir>`; run it through `scripts/screenshots.sh`.
//! Every shot gets a fresh data folder under `<work dir>` with fake data (see `seed`), passwords in
//! memory, Click'n'Load off and yt-dlp releases pointed at a closed local port: nothing reaches the
//! network, the keychain or the user's real data.

mod demo_downloader;
mod seed;

use std::error::Error;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use demo_downloader::DemoDownloader;
use egui::{Key, Modifiers};
use egui_kittest::kittest::Queryable;
use rd_app::core::{Command, CoreConfig, Plugins, build_core};
use rd_core::{Language, Theme};
use rd_store::{MemoryPasswords, PasswordStore};
use url::Url;

type Harness = egui_kittest::Harness<'static, rd_app::ui::App>;

/// Logical window size; rendered at 2x for crisp text on Retina screens.
const WINDOW: egui::Vec2 = egui::vec2(1280.0, 800.0);
const SCALE: f32 = 2.0;

enum Page {
    Downloads,
    AddLinks,
    /// Settings with the group that many Down presses below the first one selected.
    Settings {
        group: usize,
    },
    /// Fake YouTube accounts (see `seed::accounts`), optionally with the add dialog open.
    Accounts {
        dialog: bool,
        safari: bool,
    },
}

struct Shot {
    file: &'static str,
    page: Page,
    language: Language,
    theme: Theme,
}

const SHOTS: [Shot; 8] = [
    Shot {
        file: "downloads-dark.png",
        page: Page::Downloads,
        language: Language::En,
        theme: Theme::Dark,
    },
    Shot {
        file: "downloads-light.png",
        page: Page::Downloads,
        language: Language::En,
        theme: Theme::Light,
    },
    Shot {
        file: "add-links.png",
        page: Page::AddLinks,
        language: Language::En,
        theme: Theme::Dark,
    },
    Shot {
        file: "settings.png",
        page: Page::Settings { group: 0 },
        language: Language::En,
        theme: Theme::Dark,
    },
    Shot {
        file: "settings-de.png",
        page: Page::Settings { group: 3 },
        language: Language::De,
        theme: Theme::Light,
    },
    Shot {
        file: "accounts.png",
        page: Page::Accounts {
            dialog: false,
            safari: false,
        },
        language: Language::En,
        theme: Theme::Dark,
    },
    Shot {
        file: "accounts-add.png",
        page: Page::Accounts {
            dialog: true,
            safari: false,
        },
        language: Language::En,
        theme: Theme::Dark,
    },
    Shot {
        file: "accounts-de.png",
        page: Page::Accounts {
            dialog: false,
            safari: true,
        },
        language: Language::De,
        theme: Theme::Light,
    },
];

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args().skip(1);
    let usage = "usage: rd-screenshots <output dir> <work dir>";
    let out = std::path::PathBuf::from(args.next().ok_or(usage)?);
    let work = std::path::PathBuf::from(args.next().ok_or(usage)?);
    std::fs::create_dir_all(&out)?;
    for shot in &SHOTS {
        take(
            shot,
            &work.join(shot.file.trim_end_matches(".png")),
            &out.join(shot.file),
        )?;
        println!("{}", out.join(shot.file).display());
    }
    Ok(())
}

fn take(shot: &Shot, data_dir: &Path, png: &Path) -> Result<(), Box<dyn Error>> {
    std::fs::create_dir_all(data_dir)?;
    let mut settings = seed::settings(shot.language, shot.theme);
    let mut config = CoreConfig::in_dir(data_dir);
    if let Page::Accounts { safari, .. } = shot.page {
        accounts(&mut settings, &mut config, data_dir, safari)?;
    }
    rd_store::save_settings(&config.settings_file, &settings)?;
    seed::store(data_dir)?;

    let passwords: Arc<dyn PasswordStore> = Arc::new(MemoryPasswords::default());
    config.passwords = Arc::clone(&passwords);
    config.cnl_port = 0;
    config.releases = rd_ytdlp::Releases::new(
        Url::parse("http://127.0.0.1:9/latest")?,
        Url::parse("http://127.0.0.1:9/download/")?,
    );
    config.plugins = Plugins {
        downloaders: vec![Arc::new(DemoDownloader)],
        ..Plugins::default()
    };
    let runtime = tokio::runtime::Runtime::new()?;
    let core = runtime.block_on(build_core(config))?;
    // States live in memory only: run the real checks (against the fake yt-dlp) once. The
    // cookies.txt account is left out, so it shows "Not checked" (it has no file to check anyway).
    let browsers = settings
        .accounts
        .iter()
        .filter(|account| matches!(account.source, rd_core::AccountSource::Browser { .. }));
    for account in browsers {
        core.send(Command::CheckAccount(account.id));
    }
    let handle = runtime.handle().clone();
    let egui_theme = match shot.theme {
        Theme::Light => egui::Theme::Light,
        _ => egui::Theme::Dark,
    };
    let mut harness: Harness = egui_kittest::Harness::builder()
        .with_size(WINDOW)
        .with_pixels_per_point(SCALE)
        .with_theme(egui_theme)
        .build_eframe(|cc| rd_app::ui::App::new(&cc.egui_ctx, core, handle, passwords));
    harness.run_steps(5);
    open(&mut harness, &shot.page);
    save_png(harness.render()?, png)?;
    drop(harness);
    runtime.shutdown_background();
    Ok(())
}

/// Accounts in the settings, yt-dlp replaced by `seed::FAKE_YTDLP`, and the fake browsers in the
/// temp `HOME` that `scripts/screenshots.sh` sets (the add dialog reads `HOME` itself).
fn accounts(
    settings: &mut rd_core::Settings,
    config: &mut CoreConfig,
    data_dir: &Path,
    safari: bool,
) -> Result<(), Box<dyn Error>> {
    use std::os::unix::fs::PermissionsExt;
    let home = std::env::home_dir().ok_or("HOME is not set")?;
    let work = data_dir.parent().ok_or("no work dir")?;
    if !home.starts_with(work) {
        return Err("HOME must be the temp home inside the work dir: run scripts/screenshots.sh".into());
    }
    seed::home(&home)?;
    let ytdlp = data_dir.join("yt-dlp");
    std::fs::write(&ytdlp, seed::FAKE_YTDLP)?;
    std::fs::set_permissions(&ytdlp, std::fs::Permissions::from_mode(0o755))?;
    settings.ytdlp_enabled = true;
    settings.ytdlp_path = Some(ytdlp);
    settings.accounts = seed::accounts(safari);
    config.home = Some(home);
    Ok(())
}

fn open(harness: &mut Harness, page: &Page) {
    match page {
        Page::Downloads => {
            // The speed graph takes one sample per second: let it draw a few.
            for _ in 0..20 {
                std::thread::sleep(Duration::from_secs(1));
                harness.run_steps(2);
            }
            // Expand the first package (running and queued files) and the one that needs you.
            harness.key_press(Key::ArrowDown);
            harness.key_press(Key::ArrowRight);
            harness.run_steps(2);
            for _ in 0..7 {
                harness.key_press(Key::ArrowDown);
            }
            harness.key_press(Key::ArrowRight);
            harness.run_steps(2);
        }
        Page::AddLinks => {
            harness.key_press_modifiers(Modifiers::COMMAND, Key::Num2);
            harness.run_steps(5);
        }
        Page::Settings { group } => {
            harness.key_press_modifiers(Modifiers::COMMAND, Key::Num4);
            harness.run_steps(3);
            for _ in 0..*group {
                harness.key_press(Key::ArrowDown);
                harness.run_steps(2);
            }
        }
        Page::Accounts { dialog, .. } => {
            harness.key_press_modifiers(Modifiers::COMMAND, Key::Num3);
            // The checks run yt-dlp in the background.
            for _ in 0..10 {
                std::thread::sleep(Duration::from_millis(300));
                harness.run_steps(2);
            }
            if *dialog {
                harness.get_by_label("Add account").click();
                harness.run_steps(5);
            }
        }
    }
    harness.run_steps(5);
}

/// Opaque RGB at the best zlib level: about a third smaller than the RGBA default.
fn save_png(image: image::RgbaImage, path: &Path) -> Result<(), Box<dyn Error>> {
    use image::ImageEncoder;
    use image::codecs::png::{CompressionType, FilterType, PngEncoder};
    let rgb = image::DynamicImage::ImageRgba8(image).to_rgb8();
    let file = std::io::BufWriter::new(std::fs::File::create(path)?);
    PngEncoder::new_with_quality(file, CompressionType::Best, FilterType::Adaptive).write_image(
        &rgb,
        rgb.width(),
        rgb.height(),
        image::ExtendedColorType::Rgb8,
    )?;
    Ok(())
}
