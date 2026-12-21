use super::Screen;
use crate::content::Content;
use crate::keys::NewSession;
use gpui_kit::base::StyledExt;
use gpui_kit::{
    component::{
        ActiveTheme, Icon, IconName, Sizable,
        button::{Button, ButtonVariants},
    },
    prelude::FluentBuilder,
    *,
};

impl<C: Content> Screen<C> {
    pub(super) fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .w(px(260.))
            .h_full()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .bg(cx.theme().tokens.sidebar)
            .text_color(cx.theme().sidebar_foreground)
            .border_r_1()
            .border_color(cx.theme().tokens.sidebar_border)
            .child(self.render_sidebar_header(cx))
            .child(div().flex_1().min_h_0().child(self.render_sidebar_body(cx)))
            .child(self.render_sidebar_footer(cx))
    }

    fn render_sidebar_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .gap_2()
            .p_2()
            .border_b_1()
            .border_color(cx.theme().tokens.sidebar_border)
            .child(
                Button::new("sidebar-new-session")
                    .ghost()
                    .small()
                    .w_full()
                    .icon(IconName::Plus)
                    .label("New Session")
                    .on_click(cx.listener(|this, _, window, cx| this.new_session(window, cx))),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .rounded(cx.theme().radius)
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(Icon::new(IconName::Search).small())
                    .child("Search"),
            )
    }

    fn render_sidebar_body(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .gap_0p5()
            .px_2()
            .py_2()
            .child(section_label("Workspace", cx))
            .child(sidebar_item("Chat", IconName::Bot, true, cx))
            .child(sidebar_item("Documents", IconName::FileText, false, cx))
            .child(sidebar_item("Knowledge", IconName::Network, false, cx))
            .child(div().mt_4().child(section_label("Sessions", cx)))
            .child(
                div()
                    .px_2()
                    .py_1()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child("No sessions yet"),
            )
    }

    fn render_sidebar_footer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .p_2()
            .border_t_1()
            .border_color(cx.theme().tokens.sidebar_border)
            .child(sidebar_item("Settings", IconName::Settings, false, cx))
    }

    pub(super) fn new_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focus = self.content.read(cx).focus_handle(cx);
        focus.dispatch_action(&NewSession, window, cx);
    }
}

fn section_label(label: &'static str, cx: &App) -> impl IntoElement {
    div()
        .px_2()
        .pt_2()
        .pb_1()
        .text_xs()
        .font_semibold()
        .text_color(cx.theme().muted_foreground)
        .child(label)
}

fn sidebar_item(label: &'static str, icon: IconName, active: bool, cx: &App) -> impl IntoElement {
    let accent = cx.theme().tokens.sidebar_accent;
    let accent_foreground = cx.theme().sidebar_accent_foreground;
    let muted_foreground = cx.theme().muted_foreground;

    div()
        .flex()
        .items_center()
        .gap_2()
        .px_2()
        .py_1()
        .rounded(cx.theme().radius)
        .text_sm()
        .when(active, |this| this.bg(accent).text_color(accent_foreground))
        .when(!active, |this| this.text_color(muted_foreground))
        .child(Icon::new(icon).small())
        .child(label)
}
