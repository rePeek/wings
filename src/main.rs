mod acp;
mod chat;
mod keys;
mod permission;
mod screen;
#[cfg(test)]
mod screen_tests;
mod sidebar;
mod theme;

use self::acp::Acp;
use self::chat::Chat;
use self::screen::Screen;
use self::sidebar::Sidebar;
use gpui_kit::component::TitleBar;
use gpui_kit::*;

fn main() {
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
                window_min_size: None,
                ..TitleBar::window_options()
            },
            cx,
            move |window, cx| {
                let acp = acp.clone();
                let working_dir = working_dir.clone();
                let quit = std::cell::RefCell::new(Some(quit));
                let chat = cx.new(|cx| Chat::new(acp, working_dir, window, cx));
                let sidebar = cx.new(|cx| Sidebar::new(cx));
                cx.new(|cx| {
                    let quit = quit.borrow_mut().take().expect("one window");
                    Screen::new(sidebar, chat, quit, window, cx)
                })
            },
        )
        .expect("Failed to open Wings window");
    });
}
