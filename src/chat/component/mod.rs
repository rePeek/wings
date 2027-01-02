mod card;
mod composer;
mod conversation;
mod header;
pub(crate) mod permission;

pub(super) use card::{Card, CardEvent};
pub(super) use composer::{Composer, ComposerEvent, ComposerProps};
pub(super) use conversation::{ConversationView, ConversationViewEvent};
pub(super) use header::render as render_header;

use gpui_kit::{component::ActiveTheme, *};

const CONTENT_RADIUS: f32 = 4.;
const READING_COLUMNS: usize = 80;

pub(super) fn surface(cx: &App) -> Div {
    let theme = cx.theme();

    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .rounded(px(CONTENT_RADIUS))
        .border_1()
        .border_color(theme.border)
        .bg(theme.popover)
        .px_3()
        .py_2()
        .gap_1p5()
}

pub(super) fn content_width(cx: &App) -> Pixels {
    let theme = cx.theme();
    let text_system = cx.text_system();
    let font_id = text_system.resolve_font(&font(theme.font_family.clone()));
    let ch = text_system
        .ch_advance(font_id, theme.font_size)
        .unwrap_or(theme.font_size * 0.6);

    px(ch.as_f32() * READING_COLUMNS as f32)
}
