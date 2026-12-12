mod chat;
mod general;
mod screen;

use gpui_kit::*;

fn main() {
    let (backend, events) = general::acp::Backend::start();
    // Reads what the window remembered; an unreadable file falls back to defaults.
    let config = general::config::Config::load();
    application().with_assets(assets::Assets).run(|cx| {
        init(cx);
        general::theme::init(cx);
        general::keys::bind_keys(cx);
        open_window(
            WindowOptions {
                titlebar: Some(TitlebarOptions {
                    title: Some("Wings".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            cx,
            move |window, cx| {
                let config = cx.new(|_| config);
                cx.new(|cx| screen::main::MainScreen::new(backend, events, config, window, cx))
            },
        )
        .expect("Failed to open Wings window");
    });
}
