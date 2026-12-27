use gpui_kit::{
    component::{
        ActiveTheme,
        dock::{BasePanel, Panel, PanelControl, PanelEvent},
    },
    *,
};

pub(crate) trait PaneContent: Render + Focusable + 'static {
    fn title(&self, cx: &App) -> SharedString;

    fn can_close(&self, _: &App) -> bool {
        true
    }
}

pub(crate) struct Pane<V> {
    content: Entity<V>,
    _focus_in: Subscription,
    _focus_out: Subscription,
}

impl<V: PaneContent> Pane<V> {
    pub(crate) fn new(content: Entity<V>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = content.read(cx).focus_handle(cx);
        let focus_in = cx.on_focus_in(&focus, window, |_, _, cx| cx.notify());
        let focus_out = cx.on_focus_out(&focus, window, |_, _, _, cx| cx.notify());
        Self {
            content,
            _focus_in: focus_in,
            _focus_out: focus_out,
        }
    }
}

impl<V: PaneContent> Focusable for Pane<V> {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.content.read(cx).focus_handle(cx)
    }
}

impl<V: PaneContent> EventEmitter<PanelEvent> for Pane<V> {}

impl<V: PaneContent> BasePanel for Pane<V> {
    fn panel_name(&self) -> &'static str {
        "Pane"
    }

    fn closable(&self, cx: &App) -> bool {
        self.content.read(cx).can_close(cx)
    }

    fn zoomable(&self, _: &App) -> bool {
        true
    }
}

impl<V: PaneContent> Panel for Pane<V> {
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.content.read(cx).title(cx)
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        Some(PanelControl::Toolbar)
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }

    fn title_bar(&self, _: &App) -> bool {
        true
    }
}

impl<V: PaneContent> Render for Pane<V> {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.content.read(cx).focus_handle(cx).is_focused(window);
        div()
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .border_1()
            .border_color(if focused {
                cx.theme().ring
            } else {
                cx.theme().border
            })
            .child(self.content.clone())
    }
}

pub(crate) struct EmptyPane {
    focus: FocusHandle,
}

impl EmptyPane {
    pub(crate) fn new(cx: &mut Context<Self>) -> Self {
        Self {
            focus: cx.focus_handle(),
        }
    }
}

impl Focusable for EmptyPane {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl PaneContent for EmptyPane {
    fn title(&self, _: &App) -> SharedString {
        "Wings".into()
    }

    fn can_close(&self, _: &App) -> bool {
        false
    }
}

impl Render for EmptyPane {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .text_color(cx.theme().muted_foreground)
            .child("Select or create a workspace to start.")
    }
}
