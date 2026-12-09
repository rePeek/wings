mod app;
mod client;
mod conversation;
mod screen;

use gpui_kit::*;

fn main() {
    let client = client::AgentClient::start();
    application().with_assets(assets::Assets).run(|cx| {
        init(cx);
        app::bind_keys(cx);
        open_window(WindowOptions::default(), cx, move |window, cx| {
            cx.new(|cx| app::WingsApp::new(client, window, cx))
        })
        .expect("Failed to open Wings window");
    });
}
