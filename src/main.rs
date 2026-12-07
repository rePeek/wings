mod runtime;
mod view;
mod wings_app;

use gpui_kit::*;
use wings_app::WingsApp;

fn main() {
    application().with_assets(assets::Assets).run(|cx| {
        init(cx);
        wings_app::bind_keys(cx);

        open_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| WingsApp::new(window, cx))
        })
        .expect("Failed to open Wings window");
    });
}
