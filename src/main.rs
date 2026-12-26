// No console window in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod cable;
mod config;
mod controller;
mod download;
mod hotkeys;
mod library;
mod theme;
mod ui;
mod update;

use std::fs::{self, File};

use anyhow::{Context, Result, anyhow, bail};
use eframe::egui;

fn main() {
    if let Err(e) = run() {
        rfd::MessageDialog::new()
            .set_level(rfd::MessageLevel::Error)
            .set_title("Whisperer")
            .set_description(format!("{e:#}"))
            .show();
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let data_dir = config::data_dir()?;
    fs::create_dir_all(config::sounds_dir(&data_dir))
        .with_context(|| format!("could not create {}", data_dir.display()))?;
    // Two copies would fight over the hotkeys and overwrite each other's
    // settings. Windows releases the lock when the app exits, even in a crash.
    let lock = File::create(data_dir.join("lock"))?;
    if lock.try_lock().is_err() {
        bail!("Whisperer is already running.");
    }
    let (config, warning) = config::Config::load(&data_dir)?;

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Whisperer")
            .with_icon(theme::window_icon())
            .with_inner_size([860.0, 640.0])
            .with_min_inner_size([600.0, 440.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Whisperer",
        options,
        Box::new(move |cc| Ok(Box::new(ui::App::new(cc, data_dir, config, warning)?))),
    )
    .map_err(|e| anyhow!("could not open the window: {e}"))
}
