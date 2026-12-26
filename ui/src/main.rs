// no console window next to the UI on Windows
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod builds;
mod catalog;
mod command;
mod icons;
mod jobs;
mod media;
mod places;
mod recipes;
mod store;
mod term;
mod verify;

use eframe::egui;

fn main() -> eframe::Result {
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png")).unwrap_or_default();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Kazeta Creator")
            .with_app_id("org.kazeta.creator")
            .with_icon(icon)
            .with_inner_size([1100.0, 740.0])
            .with_min_inner_size([760.0, 480.0]),
        ..Default::default()
    };
    eframe::run_native("Kazeta Creator", options, Box::new(|cc| {
        app::style(&cc.egui_ctx);
        Ok(match command::find_creator_dir().ok_or_else(|| NOT_FOUND.to_string()).and_then(|dir| app::App::new(&cc.egui_ctx, dir)) {
            Ok(app) => Box::new(app) as Box<dyn eframe::App>,
            Err(e) => Box::new(app::Broken(e)),
        })
    }))
}

const NOT_FOUND: &str = "Kazeta Creator's directory wasn't found. Start this program from a copy of the kazeta-creator \
    repository, or set KAZETA_CREATOR_DIR to its path.";
