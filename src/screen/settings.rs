use gpui_kit::{
    component::{
        ActiveTheme, ThemeMode,
        radio::RadioGroup,
        setting::{SettingField, SettingGroup, SettingItem, SettingPage, Settings},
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
                    .item(SettingItem::new(
                        "Theme",
                        SettingField::render(|_, _, cx| {
                            RadioGroup::horizontal("settings-theme")
                                .children(["Light", "Dark"])
                                .selected_index(Some(usize::from(
                                    cx.theme().mode == ThemeMode::Dark,
                                )))
                                .on_change(|ix, window, cx| {
                                    crate::appearance::set_mode(
                                        [ThemeMode::Light, ThemeMode::Dark][*ix],
                                        window,
                                        cx,
                                    );
                                })
                        }),
                    ))
                    .item(SettingItem::new(
                        "Font size",
                        SettingField::render(|_, _, cx| {
                            let sizes = [14., 16., 18.];
                            RadioGroup::horizontal("settings-font")
                                .children(["14", "16", "18"])
                                .selected_index(
                                    sizes
                                        .iter()
                                        .position(|size| cx.theme().font_size == px(*size)),
                                )
                                .on_change(move |ix, _, cx| {
                                    crate::appearance::set_font_size(px(sizes[*ix]), cx)
                                })
                        }),
                    )),
            );
        div().w_full().h(rems(30.)).child(
            Settings::new("wings-settings")
                .sidebar_width(px(160.))
                .page(models)
                .page(appearance),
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
        window.open_dialog(cx, move |dialog, _, _| {
            let body = body.clone();
            let on_cancel = on_cancel.clone();
            dialog
                .title("Settings")
                .width(px(640.))
                .centered()
                .content(move |content, _, _| content.child(body.clone()))
                .on_cancel(move |_, window, cx| {
                    on_cancel(window, cx);
                    true
                })
        });
    }
}
