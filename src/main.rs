mod app;
mod appearance;
mod client;
mod conversation;
mod keys;
mod screen;

use gpui_kit::*;

fn main() {
    let client = client::AgentClient::start();
    application().with_assets(assets::Assets).run(|cx| {
        init(cx);
        appearance::init(cx);
        keys::bind_keys(cx);
        open_window(
            WindowOptions {
                titlebar: Some(TitlebarOptions {
                    title: Some("Wings".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            cx,
            move |window, cx| cx.new(|cx| app::WingsApp::new(client, window, cx)),
        )
        .expect("Failed to open Wings window");
    });
}
