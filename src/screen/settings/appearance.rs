//! Appearance page: theme and base font size.

use gpui_kit::{
    component::{
        ActiveTheme, ThemeMode,
        radio::RadioGroup,
        setting::{SettingField, SettingGroup, SettingItem, SettingPage},
    },
    *,
};

pub(crate) fn page() -> SettingPage {
    SettingPage::new("Appearance")
        .description("Changes apply immediately for this run.")
        .group(
            SettingGroup::new()
                .item(SettingItem::new(
                    "Theme",
                    SettingField::render(|_, _, cx| {
                        RadioGroup::horizontal("settings-theme")
                            .children(["Light", "Dark"])
                            .selected_index(Some(usize::from(cx.theme().mode == ThemeMode::Dark)))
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
        )
}
