mod acp;
mod chat;
mod config;
mod keys;
mod model;
mod screen;
mod theme;

use self::chat::{AcpConnection, Launch};
use gpui_kit::*;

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
        // in background tasks and stops when the application quits.
        let executor = cx.background_executor().clone();
        let client = AcpConnection::start_with(
            executor,
            Launch {
                goose_root: std::env::var_os("GOOSE_PATH_ROOT").map(Into::into),
                working_dir: std::env::current_dir().ok(),
            },
        )
        .expect("start the agent client");
        // The first conversation is blank; its agent is created on first submit.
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
                let model = model.clone();
                let quit = std::cell::RefCell::new(Some(quit));
                cx.new(|cx| {
                    let quit = quit.borrow_mut().take().expect("one window");
                    screen::main::MainScreen::new(client, quit, config, model, window, cx)
                })
            },
        )
        .expect("Failed to open Wings window");
    });
}
