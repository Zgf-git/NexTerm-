#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod editor;
mod fonts;
mod highlight;
mod i18n;
mod icon;
mod keys;
mod layout;
mod monitor;
mod profiles;
mod search;
mod session;
mod settings;
mod sftp;
mod snippets;
mod theme;
mod transcript;
mod ui_style;
#[cfg(test)]
mod stress_tests;

use std::error::Error;

fn main() -> Result<(), Box<dyn Error + Send + Sync>> {
    let mut viewport = eframe::egui::ViewportBuilder::default()
        .with_inner_size([1180.0, 740.0])
        .with_min_inner_size([640.0, 400.0])
        .with_title("NexTerm")
        .with_icon(std::sync::Arc::new(icon::window_icon()));

    if cfg!(target_os = "macos") {
        viewport = viewport
            .with_fullsize_content_view(true)
            .with_title_shown(false)
            .with_titlebar_shown(false);
    } else {
        viewport = viewport.with_decorations(false);
    }

    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        "NexTerm",
        options,
        Box::new(|cc| Ok(Box::new(app::App::new(cc)?))),
    )
    .map_err(|e| Box::new(std::io::Error::other(e.to_string())) as Box<dyn Error + Send + Sync>)?;

    Ok(())
}