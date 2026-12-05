use std::error::Error;
use std::path::PathBuf;
use std::sync::Arc;

use rd_app::core::{CoreConfig, build_core};
use rd_app::ui::App;
use rd_store::{KeychainPasswords, PasswordStore};

const APP_NAME: &str = "RuDownloader";

fn main() -> Result<(), Box<dyn Error>> {
    // The Core runs on background threads; the main thread belongs to the window.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    // `RD_DATA_DIR` points the app at another data folder (measurements, manual tests).
    // shortcut: macOS path only (MVP, Q15); use a per-OS lookup when Windows/Linux follow.
    let data_dir = match std::env::var_os("RD_DATA_DIR").filter(|dir| !dir.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => std::env::home_dir()
            .ok_or("no home folder")?
            .join("Library/Application Support")
            .join(APP_NAME),
    };
    std::fs::create_dir_all(&data_dir)?;
    let passwords: Arc<dyn PasswordStore> = Arc::new(KeychainPasswords::new(APP_NAME));
    let config = CoreConfig {
        passwords: Arc::clone(&passwords),
        ..CoreConfig::in_dir(&data_dir)
    };
    let core = runtime.block_on(build_core(config))?;
    let handle = runtime.handle().clone();
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title(APP_NAME)
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([720.0, 480.0])
            .with_icon(eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png"))?),
        ..Default::default()
    };
    eframe::run_native(
        APP_NAME,
        options,
        Box::new(move |cc| Ok(Box::new(App::new(&cc.egui_ctx, core, handle, passwords)))),
    )?;
    Ok(())
}
