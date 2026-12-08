mod models;
mod runtime;
mod view;
mod wings_app;

use gpui_kit::*;
use wings_app::WingsApp;

fn main() {
    // GPUI on Linux opens its window through Wayland or X11. Without
    // either, its loop runs with nothing to show, which reads as a hang;
    // say why and stop instead.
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

        open_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| WingsApp::new(window, cx))
        })
        .expect("Failed to open Wings window");
    });
}
