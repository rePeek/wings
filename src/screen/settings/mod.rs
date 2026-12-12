mod appearance;
mod models;

use crate::config::Config;
use gpui_kit::{component::setting::Settings, *};
use models::ModelsScreen;
use wings_agent::Providers;

/// Settings content; the application owns the dialog lifecycle.
pub(crate) struct SettingsScreen {
    models: Entity<ModelsScreen>,
    config: Entity<Config>,
    focus: FocusHandle,
    initial_focus_pending: bool,
}

impl SettingsScreen {
    pub(crate) fn new(
        providers: Providers,
        config: Entity<Config>,
        cx: &mut Context<Self>,
    ) -> Self {
        let models = cx.new(|cx| ModelsScreen::new(providers, cx));
        cx.observe(&models, |_, _, cx| cx.notify()).detach();
        Self {
            models,
            config,
            focus: cx.focus_handle(),
            initial_focus_pending: true,
        }
    }
}

impl Render for SettingsScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // A newly mounted dialog otherwise focuses its first input (Search).
        // Claim focus once, without taking it back during provider updates.
        if std::mem::take(&mut self.initial_focus_pending) {
            self.focus.focus(window, cx);
        }
        let models = self.models.update(cx, |models, cx| models.page(cx));
        div().track_focus(&self.focus).size_full().min_h_0().child(
            Settings::new("wings-settings")
                .sidebar_width(window.rem_size() * 12.)
                .page(models)
                .page(appearance::page(self.config.clone())),
        )
    }
}

impl SettingsScreen {
    pub(crate) fn open(
        body: Entity<Self>,
        window: &mut Window,
        cx: &mut App,
        on_cancel: impl Fn(&mut Window, &mut App) + Clone + 'static,
    ) {
        use gpui_kit::component::WindowExt;
        window.open_dialog(cx, move |dialog, window, _| {
            let body = body.clone();
            let on_cancel = on_cancel.clone();
            dialog
                .title("Settings")
                .width(window.viewport_size().width * 0.8)
                .h(window.viewport_size().height * 0.8)
                .centered()
                .content(move |content, _, _| content.min_h_0().child(body.clone()))
                .on_cancel(move |_, window, cx| {
                    on_cancel(window, cx);
                    true
                })
        });
    }
}

#[cfg(test)]
mod tests {
    use super::SettingsScreen;
    use crate::config::Config;
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{AppContext, Empty, TestAppContext, WindowOptions};
    use wings_agent::testing::TestClient;

    #[gpui_kit::test]
    fn opening_settings_does_not_focus_search(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            // The provider catalog is published from the agent runtime.s thread;
            // the window follows it through a background task.
            cx.background_executor().allow_parking();
        });
        let (handle, _) = cx
            .update(|cx| {
                gpui_kit::open_window(WindowOptions::default(), cx, |_, cx| cx.new(|_| Empty))
            })
            .unwrap();
        let agents = TestClient::start();
        let providers = agents.client().providers();
        let config =
            cx.new(|_| Config::with_path(std::env::temp_dir().join("wings-settings-test.json")));
        let screen = cx.new(|cx| SettingsScreen::new(providers, config, cx));
        cx.update_window(handle, |_, window, cx| {
            SettingsScreen::open(screen.clone(), window, cx, |_, _| {});
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(screen.read(cx).focus.is_focused(window));
            window.press("tab", cx);
            assert!(!screen.read(cx).focus.is_focused(window));
            let focused = window.focused(cx);
            screen.update(cx, |_, cx| cx.notify());
            window.render_frame(cx);
            assert_eq!(window.focused(cx), focused, "rerender must not steal focus");
        })
        .unwrap();
    }
}
