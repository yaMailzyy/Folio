//! Folio — a fast, minimal e-book reader.
//!
//! The application is split into small layers: parsers produce a shared
//! [`folio::model::Document`], the store persists reading state in SQLite and
//! the egui views render everything on top of wgpu.

use std::path::PathBuf;

use eframe::Renderer;
use eframe::egui;
use folio::app::FolioApp;

fn main() -> eframe::Result {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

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
