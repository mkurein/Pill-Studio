//! Pill Studio — native desktop studio (egui) for the Blue Pill (STM32F103C8T)
//! and the Black Pill (STM32F411CEU6)
//! firmware in this repository: MCU reference, board, register browser with
//! live SWD reads, UART protocol console, FreeRTOS monitor, fault analysis.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod canvas;
mod core;
mod fmt;
mod firmware_pilot;
mod fwtrust;
mod shots;
mod theme;
mod trust_view;
mod views;
mod widgets;
mod worker;

const ICON_PNG: &[u8] = include_bytes!("../assets/icon.png");

fn main() -> eframe::Result {
    if let Some(code) = firmware_pilot::dispatch(std::env::args_os().skip(1)) {
        std::process::exit(code);
    }
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() == Some(std::ffi::OsStr::new("--preview-fw-package")) {
        let package = args.next().map(|p| p.to_string_lossy().into_owned());
        let key = args.next().map(|p| p.to_string_lossy().into_owned());
        if package.is_some() != key.is_some() || args.next().is_some() {
            eprintln!("usage: --preview-fw-package [PACKAGE_DIR TRUSTED_PUBLIC_KEY]");
            std::process::exit(1);
        }
        return views::firmware_pilot::preview(package, key);
    }
    let mut viewport = eframe::egui::ViewportBuilder::default();
    match eframe::icon_data::from_png_bytes(ICON_PNG) {
        Ok(icon) => viewport = viewport.with_icon(icon),
        Err(e) => eprintln!("app icon not loaded: {e}"),
    }
    let options = eframe::NativeOptions {
        viewport: viewport
            .with_title("Pill Studio")
            .with_inner_size([1440.0, 900.0])
            .with_min_inner_size([1100.0, 680.0]),
        ..Default::default()
    };
    eframe::run_native("Pill Studio", options, Box::new(|cc| Ok(Box::new(app::App::new(cc)))))
}
