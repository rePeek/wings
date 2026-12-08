pub mod bridge;
mod view;
mod wings_app;

pub use bridge::Endpoint;
pub use wings_app::WingsApp;

use gpui_kit::*;

pub fn run(endpoint: Endpoint) {
    #[cfg(target_os = "linux")]
    if std::env::var_os("WAYLAND_DISPLAY").is_none() && std::env::var_os("DISPLAY").is_none() {
        eprintln!(
            "wings: no Wayland or X11 display. Start it from a terminal in your desktop \
             session, or set WAYLAND_DISPLAY (or DISPLAY)."
        );
        std::process::exit(1);
    }

    application().with_assets(assets::Assets).run(|cx| {
        init(cx);
        wings_app::bind_keys(cx);

        open_window(WindowOptions::default(), cx, move |window, cx| {
            cx.new(|cx| WingsApp::with_endpoint(endpoint, window, cx))
        })
        .expect("Failed to open Wings window");
    });
}
