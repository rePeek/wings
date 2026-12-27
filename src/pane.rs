use gpui_kit::{
    component::{
        ActiveTheme,
        dock::{BasePanel, Panel, PanelControl, PanelEvent},
    },
    *,
};

pub(crate) trait PaneContent: Render + Focusable + 'static {
    const NAME: &'static str;

    fn title(&self, cx: &App) -> SharedString;

    fn can_close(&self, _: &App) -> bool {
        true
    }
}

#[derive(Clone, Copy)]
pub(crate) struct PaneOptions {
    title_bar: bool,
    zoomable: bool,
    border: bool,
}

impl PaneOptions {
    pub(crate) fn new() -> Self {
        Self {
            title_bar: true,
            zoomable: true,
            border: true,
        }
    }

    pub(crate) fn title_bar(mut self, title_bar: bool) -> Self {
        self.title_bar = title_bar;
        self
    }

    pub(crate) fn zoomable(mut self, zoomable: bool) -> Self {
        self.zoomable = zoomable;
        self
    }

    pub(crate) fn border(mut self, border: bool) -> Self {
        self.border = border;
        self
    }
}

impl Default for PaneOptions {
    fn default() -> Self {
        Self::new()
    }
}

pub(crate) struct Pane<V> {
    content: Entity<V>,
    options: PaneOptions,
    focus: FocusHandle,
    _focus_in: Subscription,
    _focus_out: Subscription,
}

impl<V: PaneContent> Pane<V> {
    pub(crate) fn new(content: Entity<V>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::with_options(content, PaneOptions::default(), window, cx)
    }

    pub(crate) fn with_options(
        content: Entity<V>,
        options: PaneOptions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        let focus_in = cx.on_focus_in(&focus, window, |_, _, cx| cx.notify());
        let focus_out = cx.on_focus_out(&focus, window, |_, _, _, cx| cx.notify());
        Self {
            content,
            options,
            focus,
            _focus_in: focus_in,
            _focus_out: focus_out,
        }
    }
}

impl<V: PaneContent> Focusable for Pane<V> {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

pub(crate) enum PaneEvent {
    Removed,
}

impl<V: PaneContent> EventEmitter<PanelEvent> for Pane<V> {}
impl<V: PaneContent> EventEmitter<PaneEvent> for Pane<V> {}

impl<V: PaneContent> BasePanel for Pane<V> {
    fn panel_name(&self) -> &'static str {
        V::NAME
    }

    fn closable(&self, cx: &App) -> bool {
        self.content.read(cx).can_close(cx)
    }

    fn zoomable(&self, _: &App) -> bool {
        self.options.zoomable
    }

    fn on_removed(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(PaneEvent::Removed);
    }
}

impl<V: PaneContent> Panel for Pane<V> {
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.content.read(cx).title(cx)
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        self.options.zoomable.then_some(PanelControl::Toolbar)
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }

    fn title_bar(&self, _: &App) -> bool {
        self.options.title_bar
    }
}

impl<V: PaneContent> Render for Pane<V> {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.focus.contains_focused(window, cx);
        let mut root = div()
            .size_full()
            .min_w_0()
            .min_h_0()
            .track_focus(&self.focus)
            .overflow_hidden();
        if self.options.border {
            root = root.border_1().border_color(if focused {
                cx.theme().ring
            } else {
                cx.theme().border
            });
        }
        root.child(self.content.clone())
    }
}
