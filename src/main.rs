mod acp;
mod chat;
mod dock;
mod icons;
mod keys;
mod pane;
mod screen;
mod sidebar;
mod theme;
mod titlebar;
mod workspace;

use self::acp::Acp;
use self::screen::Screen;
use self::workspace::Workspace;
use gpui_kit::component::TitleBar;
use gpui_kit::*;

fn main() {
    application().with_assets(icons::Assets).run(move |cx| {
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
                cx.new(|cx| Screen::new(workspace, quit, window, cx))
            },
        )
        .detach_and_log_err(cx);
    });
}
