use gpui_kit::{
    component::{ActiveTheme, Theme, ThemeMode},
    *,
};

/// Starting typography: 16px prose, 14px interface text and code, 8px radii.
pub(crate) fn init(cx: &mut App) {
    Theme::update(cx, |theme| {
        theme.font_size = px(16.);
        theme.mono_font_size = px(14.);
        theme.radius = px(8.);
        theme.radius_lg = px(12.);
    });
}

pub(crate) fn set_mode(mode: ThemeMode, window: &mut Window, cx: &mut App) {
    // Loading a theme may replace typography; preserve the current sizes and radii.
    let size = cx.theme().font_size;
    let mono = cx.theme().mono_font_size;
    let radius = cx.theme().radius;
    let radius_lg = cx.theme().radius_lg;
    Theme::change(mode, Some(window), cx);
    Theme::update(cx, |theme| {
        theme.font_size = size;
        theme.mono_font_size = mono;
        theme.radius = radius;
        theme.radius_lg = radius_lg;
    });
}

pub(crate) fn set_font_size(size: Pixels, cx: &mut App) {
    Theme::update(cx, |theme| theme.font_size = size);
}
