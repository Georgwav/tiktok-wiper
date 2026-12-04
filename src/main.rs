#![cfg_attr(windows, windows_subsystem = "windows")]

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("TikTok Wiper")
            .with_inner_size([1000.0, 860.0])
            .with_min_inner_size([720.0, 520.0]),
        ..Default::default()
    };
    eframe::run_native(
        "TikTok Wiper",
        options,
        Box::new(|cc| Ok(Box::new(tiktok_wiper::gui::App::new(cc)))),
    )
}
