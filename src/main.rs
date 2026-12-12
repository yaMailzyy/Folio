//! Folio — a fast, minimal e-book reader.
//!
//! The application is split into small layers: parsers produce a shared
//! [`folio::model::Document`], the store persists reading state in SQLite and
//! the egui views render everything on top of wgpu.

// Release builds are GUI applications: do not attach a console window on
// Windows. Debug builds keep the console so logs stay visible while developing.
#![cfg_attr(
    all(not(debug_assertions), target_os = "windows"),
    windows_subsystem = "windows"
)]

use std::path::PathBuf;

use eframe::Renderer;
use eframe::egui;
use folio::app::FolioApp;

fn main() -> eframe::Result {
    // Only warnings and errors by default; `RUST_LOG` still overrides this for
    // debugging a release build.
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();

    let initial: Vec<PathBuf> = std::env::args_os()
        .skip(1)
        .map(PathBuf::from)
        .filter(|path| path.is_file())
        .collect();

    let options = eframe::NativeOptions {
        renderer: Renderer::Wgpu,
        viewport: egui::ViewportBuilder::default()
            .with_title("Folio")
            .with_inner_size([1180.0, 800.0])
            .with_min_inner_size([560.0, 420.0])
            .with_app_id("folio"),
        centered: true,
        ..Default::default()
    };

    eframe::run_native(
        "Folio",
        options,
        Box::new(move |cc| Ok(Box::new(FolioApp::new(cc, initial)))),
    )
}
