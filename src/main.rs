#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod catalog;
mod config;
mod drives;
mod errorlog;
mod transfer;
mod update;

fn main() -> eframe::Result {
    errorlog::install_panic_hook();
    drives::suppress_no_disk_dialogs();
    update::cleanup_old();
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("Handwritten File Loader")
            .with_inner_size([1100.0, 760.0])
            .with_min_inner_size([800.0, 560.0])
            .with_icon(
                eframe::icon_data::from_png_bytes(include_bytes!("../assets/scribe-logo-square.png"))
                    .expect("app icon is a valid PNG"),
            ),
        ..Default::default()
    };
    eframe::run_native("Handwritten File Loader", options, Box::new(|cc| Ok(Box::new(app::LoaderApp::new(cc)))))
}
