//! Appearance page: theme and base font size, remembered between runs.

use crate::general::config::Config;
use gpui_kit::{
    component::{
        ActiveTheme, ThemeMode,
        radio::RadioGroup,
        setting::{SettingField, SettingGroup, SettingItem, SettingPage},
    },
    *,
};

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
