// no console window next to the UI on Windows
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod archives;
mod build;
mod builds;
mod burn;
mod catalog;
mod checksums;
mod cli;
mod collection;
mod command;
mod contents;
mod discs;
mod host;
mod icons;
mod jobs;
mod local;
mod media;
mod places;
mod play;
mod recipes;
mod sources;
mod store;
mod term;
mod verify;

use eframe::egui;

fn main() -> eframe::Result {
    #[cfg(windows)]
    attach_console();
    host::use_packaged_tools();
    let args: Vec<String> = std::env::args_os().skip(1).map(|a| a.to_string_lossy().into_owned()).collect();
    if !args.is_empty() {
        std::process::exit(cli::run(&args));
    }
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png")).unwrap_or_default();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Kazeta Creator")
            .with_app_id("org.kazeta.creator")
            .with_icon(icon)
            .with_inner_size([1280.0, 840.0])
            .with_min_inner_size([860.0, 540.0]),
        ..Default::default()
    };
    eframe::run_native("Kazeta Creator", options, Box::new(|cc| {
        app::style(&cc.egui_ctx);
        Ok(match command::find_creator_dir() {
            Some(dir) => Box::new(app::Start::new(&cc.egui_ctx, dir)) as Box<dyn eframe::App>,
            None => Box::new(app::Broken(NOT_FOUND.into())),
        })
    }))
}

/// Shows the output on the console it was started from: programs with a window have none of their own
#[cfg(windows)]
fn attach_console() {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn AttachConsole(process: u32) -> i32;
    }
    const PARENT: u32 = u32::MAX;
    unsafe { AttachConsole(PARENT) };
}

const NOT_FOUND: &str = "Kazeta Creator's directory wasn't found. Start this program from a copy of the kazeta-creator \
    repository, or set KAZETA_CREATOR_DIR to its path.";
