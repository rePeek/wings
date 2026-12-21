#[cfg(test)]
mod tests;

use crate::content::Content;
use gpui_kit::{component::ActiveTheme, *};

pub(crate) struct Screen<C: Content> {
    content: Entity<C>,
    _quit: Subscription,
}

impl<C: Content> Screen<C> {
    pub(crate) fn new(content: Entity<C>, quit: Subscription) -> Self {
        Self {
            content,
            _quit: quit,
        }
    }
}

impl<C: Content> Render for Screen<C> {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .key_context("WingsApp")
            .size_full()
            .flex()
            .flex_col()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(self.content.clone())
    }
}
