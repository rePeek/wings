mod agent;
mod app;
mod view;

// Transitional presentation seam for the existing, tested views.
use agent as bridge;
use gpui_kit::*;

fn main() {
    let endpoint = agent::client::start();
    application().with_assets(assets::Assets).run(|cx| {
        init(cx);
        app::bind_keys(cx);
        open_window(WindowOptions::default(), cx, move |window, cx| {
            cx.new(|cx| app::WingsApp::with_endpoint(endpoint, window, cx))
        })
        .expect("Failed to open Wings window");
    });
}
