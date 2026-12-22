use crate::keys::NewSession;
use gpui_kit::{
    base::StyledExt,
    component::{
        ActiveTheme, Icon, IconName, Sizable,
        button::{Button, ButtonVariants},
        dock::{BasePanel, Panel, PanelControl, PanelEvent},
    },
    prelude::FluentBuilder,
    *,
};

pub(crate) struct Sidebar {
    focus: FocusHandle,
}

impl Sidebar {
    pub(crate) fn new(cx: &mut Context<Self>) -> Self {
        Self {
            focus: cx.focus_handle(),
        }
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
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
                    .on_click(cx.listener(|_, _, window, cx| {
                        window.dispatch_action(Box::new(NewSession), cx);
                    })),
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

    fn render_body(&self, cx: &mut Context<Self>) -> impl IntoElement {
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

    fn render_footer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .p_2()
            .border_t_1()
            .border_color(cx.theme().tokens.sidebar_border)
            .child(sidebar_item("Settings", IconName::Settings, false, cx))
    }
}

impl Focusable for Sidebar {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl EventEmitter<PanelEvent> for Sidebar {}

impl BasePanel for Sidebar {
    fn panel_name(&self) -> &'static str {
        "Sidebar"
    }

    fn closable(&self, _: &App) -> bool {
        false
    }

    fn zoomable(&self, _: &App) -> bool {
        false
    }
}

impl Panel for Sidebar {
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        "Sidebar"
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        None
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }

    fn title_bar(&self, _: &App) -> bool {
        false
    }
}

impl Render for Sidebar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(cx.theme().tokens.sidebar)
            .text_color(cx.theme().sidebar_foreground)
            .child(self.render_header(cx))
            .child(div().flex_1().min_h_0().child(self.render_body(cx)))
            .child(self.render_footer(cx))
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
