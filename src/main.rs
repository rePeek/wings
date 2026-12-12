mod chat;
mod config;
mod follow;
mod keys;
mod model;
mod screen;
mod theme;

use gpui_kit::*;
use wings_agent::{AgentClient, Launch};

fn main() {
    // Reads what the window remembered; an unreadable file falls back to defaults.
    let config = config::Config::load();
    // Which provider, model and effort an agent starts on; absent means Goose decides.
    let model = model::load();
    application().with_assets(assets::Assets).run(move |cx| {
        init(cx);
        theme::init(cx);
        keys::bind_keys(cx);
        // The agent service belongs to the application, not to a window: it runs
        // on its own thread and stops when the application quits.
        let client = AgentClient::start_with(Launch {
            goose_root: Some(goose_root()),
            working_dir: std::env::current_dir().ok(),
        })
        .expect("start the agent client");
        // The first agent belongs to the application, like the client: it is
        // created once, before any frame draws, and handed to the window.
        let model = screen::main::initial_model(&client, model);
        let agent = client
            .block_on(client.create(model.clone()))
            .expect("the agent runtime is available at start-up");
        let quit = cx.on_app_quit({
            let client = client.clone();
            move |_| {
                let client = client.clone();
                async move {
                    let _ = client.shutdown().await;
                }
            }
        });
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
                let client = client.clone();
                let agent = agent.clone();
                let model = model.clone();
                let quit = std::cell::RefCell::new(Some(quit));
                cx.new(|cx| {
                    let quit = quit.borrow_mut().take().expect("one window");
                    screen::main::MainScreen::new(client, agent, quit, config, model, window, cx)
                })
            },
        )
        .expect("Failed to open Wings window");
    });
}

/// Where Goose keeps its state for this application.
///
/// A checkout that already has `.wings/goose` keeps using it, so an existing
/// development setup does not move; everything else uses the data directory.
fn goose_root() -> std::path::PathBuf {
    let legacy = std::env::current_dir()
        .ok()
        .map(|dir| dir.join(".wings/goose"));
    config::goose_root(legacy, config::data_dir().join("goose"))
}
