use gpui_kit::{
    component::{
        ActiveTheme, ThemeMode,
        button::{Button, ButtonVariants},
        setting::{SettingGroup, SettingItem, SettingPage, Settings},
    },
    *,
};

/// Settings content; the application owns the dialog lifecycle.
pub(crate) struct SettingsScreen;

impl SettingsScreen {
    pub(crate) fn new() -> Self {
        Self
    }
}

impl Render for SettingsScreen {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let models = SettingPage::new("Models").description("Configure model providers and authentication.")
            .group(SettingGroup::new().title("Login / API Key").item(SettingItem::render(|_, _, _| {
                "Model configuration is not available in Wings yet. Use an existing configured provider for now."
            })));
        let appearance = SettingPage::new("Appearance")
            .description("Changes apply immediately for this run.")
            .group(
                SettingGroup::new()
                    .title("Theme")
                    .item(SettingItem::render(|_, _, cx| {
                        let mode = cx.theme().mode;
                        div().flex().gap_2().children(
                            [
                                (ThemeMode::Light, "settings-light", "Light"),
                                (ThemeMode::Dark, "settings-dark", "Dark"),
                            ]
                            .into_iter()
                            .map(|(choice, id, label)| {
                                let button = Button::new(id).label(label);
                                let button = if mode == choice {
                                    button.primary()
                                } else {
                                    button.secondary()
                                };
                                button.on_click(move |_, window, cx| {
                                    crate::appearance::set_mode(choice, window, cx)
                                })
                            }),
                        )
                    })),
            )
            .group(
                SettingGroup::new()
                    .title("Font size")
                    .item(SettingItem::render(|_, _, cx| {
                        let font_size = cx.theme().font_size;
                        div().flex().gap_2().children(
                            [
                                (14., "settings-font-14", "14"),
                                (16., "settings-font-16", "16"),
                                (18., "settings-font-18", "18"),
                            ]
                            .into_iter()
                            .map(|(size, id, label)| {
                                let button = Button::new(id).label(label);
                                let button = if font_size == px(size) {
                                    button.primary()
                                } else {
                                    button.secondary()
                                };
                                button.on_click(move |_, _, cx| {
                                    crate::appearance::set_font_size(px(size), cx)
                                })
                            }),
                        )
                    })),
            );
        div().w_full().h(rems(30.)).child(
            Settings::new("wings-settings")
                .sidebar_width(px(160.))
                .page(models)
                .page(appearance),
        )
    }
}
