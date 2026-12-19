use crate::config::Config;
use gpui_kit::{
    component::{
        ActiveTheme, ThemeMode,
        radio::RadioGroup,
        setting::{SettingField, SettingGroup, SettingItem, SettingPage, Settings},
    },
    *,
};

/// Settings content; the application owns the dialog lifecycle.
pub(crate) struct SettingsScreen {
    config: Entity<Config>,
    focus: FocusHandle,
    initial_focus_pending: bool,
}

impl SettingsScreen {
    pub(crate) fn new(config: Entity<Config>, cx: &mut Context<Self>) -> Self {
        let _ = cx;
        Self {
            config,
            focus: cx.focus_handle(),
            initial_focus_pending: true,
        }
    }
}

impl Render for SettingsScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // A newly mounted dialog otherwise focuses its first input. Claim focus
        // once, without taking it back on later renders.
        if std::mem::take(&mut self.initial_focus_pending) {
            self.focus.focus(window, cx);
        }
        div().track_focus(&self.focus).size_full().min_h_0().child(
            Settings::new("wings-settings")
                .sidebar_width(window.rem_size() * 12.)
                .page(page(self.config.clone())),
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

pub(crate) fn page(config: Entity<Config>) -> SettingPage {
    let theme_config = config.clone();
    let font_config = config;
    SettingPage::new("Appearance")
        .description("Changes are remembered for the next run.")
        .group(
            SettingGroup::new()
                .item(SettingItem::new(
                    "Theme",
                    SettingField::render(move |_, _, cx| {
                        let config = theme_config.clone();
                        RadioGroup::horizontal("settings-theme")
                            .children(["Light", "Dark"])
                            .selected_index(Some(usize::from(cx.theme().mode == ThemeMode::Dark)))
                            .on_change(move |ix, window, cx| {
                                let dark = *ix == 1;
                                config.update(cx, |config, cx| config.set_dark(dark, window, cx));
                            })
                    }),
                ))
                .item(SettingItem::new(
                    "Font size",
                    SettingField::render(move |_, _, cx| {
                        let config = font_config.clone();
                        let sizes = [14., 16., 18.];
                        RadioGroup::horizontal("settings-font")
                            .children(["14", "16", "18"])
                            .selected_index(
                                sizes
                                    .iter()
                                    .position(|size| cx.theme().font_size == px(*size)),
                            )
                            .on_change(move |ix, _, cx| {
                                config
                                    .update(cx, |config, cx| config.set_font_size(sizes[*ix], cx));
                            })
                    }),
                )),
        )
}

#[cfg(test)]
mod tests {
    use super::SettingsScreen;
    use crate::config::Config;
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{AppContext, Empty, TestAppContext, WindowOptions};

    #[gpui_kit::test]
    fn opening_settings_does_not_focus_search(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, _) = cx
            .update(|cx| {
                gpui_kit::open_window(WindowOptions::default(), cx, |_, cx| cx.new(|_| Empty))
            })
            .unwrap();
        let config =
            cx.new(|_| Config::with_path(std::env::temp_dir().join("wings-settings-test.json")));
        let screen = cx.new(|cx| SettingsScreen::new(config, cx));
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
