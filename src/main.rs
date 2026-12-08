#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod api;
mod auth;
mod capture;
mod config;
mod playback;
mod realtime;
mod room;
mod rtc;
mod ui;

fn main() -> eframe::Result<()> {
    env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or("tsuushare=info,warn"),
    )
    .init();
    // um único provedor TLS para reqwest/tungstenite/webrtc
    let _ = rustls::crypto::ring::default_provider().install_default();
    capture::platform_init();

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("TsuuShare")
            .with_inner_size([1280.0, 780.0])
            .with_min_inner_size([960.0, 600.0]),
        vsync: true,
        ..Default::default()
    };
    eframe::run_native(
        "TsuuShare",
        options,
        Box::new(|cc| Ok(Box::new(ui::App::new(cc)))),
    )
}
