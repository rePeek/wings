mod appearance;
mod client;
mod controller;
mod conversation;
mod keys;
mod provider;
mod screen;
mod session;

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
            move |window, cx| cx.new(|cx| controller::Controller::new(client, window, cx)),
        )
        .expect("Failed to open Wings window");
    });
}
