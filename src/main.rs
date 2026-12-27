mod acp;
mod chat;
mod content;
mod dock;
mod keys;
mod permission;
mod screen;
mod sidebar;
mod theme;
mod titlebar;
mod workspace;

use self::acp::Acp;
use self::chat::Chat;
use self::screen::Screen;
use self::workspace::Workspace;
use gpui_kit::component::TitleBar;
use gpui_kit::*;

fn main() {
    application().with_assets(assets::Assets).run(move |cx| {
        init(cx);
        theme::init(cx);
        keys::bind_keys(cx);
        let executor = cx.background_executor().clone();
        let acp = Acp::new(
            executor,
            std::env::var_os("GOOSE_PATH_ROOT").map(Into::into),
        );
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
                let workspace = cx.new(|cx| Workspace::new(acp, window, cx));
                let chat = cx.new(|cx| Chat::new(workspace, window, cx));
                cx.new(|cx| Screen::new(chat, quit, window, cx))
            },
        )
        .detach_and_log_err(cx);
    });
}
