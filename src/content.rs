use gpui_kit::{
    component::dock::{BasePanel, Panel, PanelControl, PanelEvent},
    *,
};

pub(crate) struct ContentPanel {
    viewer: AnyView,
    focus: FocusHandle,
}

impl ContentPanel {
    pub(crate) fn new<V>(viewer: Entity<V>, cx: &App) -> Self
    where
        V: Render + Focusable + 'static,
    {
        Self {
            focus: viewer.read(cx).focus_handle(cx),
            viewer: viewer.into(),
        }
    }
}

impl Focusable for ContentPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl EventEmitter<PanelEvent> for ContentPanel {}

impl BasePanel for ContentPanel {
    fn panel_name(&self) -> &'static str {
        "Content"
    }

    fn closable(&self, _: &App) -> bool {
        false
    }

    fn zoomable(&self, _: &App) -> bool {
        false
    }
}

impl Panel for ContentPanel {
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        "Content"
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

impl Render for ContentPanel {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(self.viewer.clone())
    }
}
