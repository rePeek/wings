mod app;
mod client;
mod conversation;
mod screen;

use gpui_kit::{component::Theme, *};

fn main() {
    let client = client::AgentClient::start();
    application().with_assets(assets::Assets).run(|cx| {
        init(cx);
        apply_typography(cx);
        app::bind_keys(cx);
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

/// Starting typography: 16px prose, 14px interface text and code, 8px radii.
/// These become settings once the default window has settled.
fn apply_typography(cx: &mut App) {
    Theme::update(cx, |theme| {
        theme.font_size = px(16.);
        theme.mono_font_size = px(14.);
        theme.radius = px(8.);
        theme.radius_lg = px(12.);
    });
}
