mod sidebar;
mod titlebar;

#[cfg(test)]
mod tests;

use crate::content::Content;
use crate::keys::{FocusContent, NewSession, ToggleSidebar};
use gpui_kit::{component::ActiveTheme, prelude::FluentBuilder, *};

pub(crate) struct Screen<C: Content> {
    content: Entity<C>,
    sidebar_visible: bool,
    title: SharedString,
    _content: Subscription,
    _quit: Subscription,
}

impl<C: Content> Screen<C> {
    pub(crate) fn new(content: Entity<C>, quit: Subscription, cx: &mut Context<Self>) -> Self {
        let title = content.read(cx).title(cx);
        let _content = cx.observe(&content, |screen, _, cx| {
            let title = screen.content.read(cx).title(cx);
            if title != screen.title {
                screen.title = title;
                cx.notify();
            }
        });
        Self {
            content,
            sidebar_visible: true,
            title,
            _content,
            _quit: quit,
        }
    }

    fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.sidebar_visible = !self.sidebar_visible;
        cx.notify();
    }

    fn toggle_sidebar_action(&mut self, _: &ToggleSidebar, _: &mut Window, cx: &mut Context<Self>) {
        self.toggle_sidebar(cx);
    }

    fn focus_content(&mut self, _: &FocusContent, window: &mut Window, cx: &mut Context<Self>) {
        self.content.read(cx).focus_handle(cx).focus(window, cx);
    }

    fn new_session_action(&mut self, _: &NewSession, window: &mut Window, cx: &mut Context<Self>) {
        self.new_session(window, cx);
    }
}

impl<C: Content> Render for Screen<C> {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .key_context("WingsApp")
            .size_full()
            .flex()
            .flex_col()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .on_action(cx.listener(Self::toggle_sidebar_action))
            .on_action(cx.listener(Self::focus_content))
            .on_action(cx.listener(Self::new_session_action))
            .child(self.render_titlebar(window, cx))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .when(self.sidebar_visible, |this| {
                        this.child(self.render_sidebar(cx))
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .child(self.content.clone()),
                    ),
            )
    }
}
