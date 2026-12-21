use gpui_kit::{component::Theme, *};

/// Starting typography: 16px prose, 14px interface text and code, 8px radii.
pub(crate) fn init(cx: &mut App) {
    Theme::update(cx, |theme| {
        theme.font_size = px(16.);
        theme.mono_font_size = px(14.);
        theme.radius = px(8.);
        theme.radius_lg = px(12.);
    });
}
