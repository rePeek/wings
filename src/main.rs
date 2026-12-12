mod agent;
mod chat;
mod config;
mod keys;
mod screen;
mod theme;

use gpui_kit::*;

fn main() {
    // Reads what the window remembered; an unreadable file falls back to defaults.
    let config = config::Config::load();
    // Which provider, model and effort an agent starts on; absent means Goose decides.
    let model = agent::ModelConfig::load();
    application().with_assets(assets::Assets).run(move |cx| {
        init(cx);
        theme::init(cx);
        keys::bind_keys(cx);
        // The agent service belongs to the application, not to a window: it
        // starts and stops once, however many windows show an agent.
        let (backend, events) = agent::Backend::start();
        let client = agent::AgentClient::start(backend, events, cx);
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
                cx.new(|cx| {
                    screen::main::MainScreen::new(client.clone(), config, model.clone(), window, cx)
                })
            },
        )
        .expect("Failed to open Wings window");
    });
}
