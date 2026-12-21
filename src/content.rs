use gpui_kit::*;

pub(crate) trait Content: Render + Focusable {
    fn title(&self, cx: &App) -> SharedString;
}
