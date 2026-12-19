mod acp;
mod chat;
mod config;
mod keys;
mod model;
mod permission;
mod screen;
mod theme;

use self::acp::Acp;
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
        let acp = Acp::new(
            executor,
            std::env::var_os("GOOSE_PATH_ROOT").map(Into::into),
        );
        let working_dir = std::env::current_dir().unwrap_or_else(|_| ".".into());
        // The first conversation is blank; its agent is created on first submit.
        let quit = cx.on_app_quit({
            let acp = acp.clone();
            move |_| {
                let acp = acp.clone();
                async move {
                    acp.shutdown().await;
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
                let acp = acp.clone();
                let working_dir = working_dir.clone();
                let model = model.clone();
                let quit = std::cell::RefCell::new(Some(quit));
                cx.new(|cx| {
                    let quit = quit.borrow_mut().take().expect("one window");
                    screen::main::MainScreen::new(acp, working_dir, quit, config, model, window, cx)
                })
            },
        )
        .expect("Failed to open Wings window");
    });
}
