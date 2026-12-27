use crate::chat::Chat;
use gpui_kit::{
    component::{
        ActiveTheme,
        dock::{BasePanel, Panel, PanelControl, PanelEvent},
    },
    *,
};

pub(crate) struct ContentPanel {
    viewer: Option<AnyView>,
    focus: FocusHandle,
}

impl ContentPanel {
    pub(crate) fn new(cx: &mut Context<Self>) -> Self {
        Self {
            viewer: None,
            focus: cx.focus_handle(),
        }
    }

    pub(crate) fn set_chat(&mut self, chat: Entity<Chat>, cx: &mut Context<Self>) {
        self.focus = chat.read(cx).focus_handle(cx);
        self.viewer = Some(chat.into());
        cx.notify();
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
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(viewer) = &self.viewer {
            return div()
                .size_full()
                .flex()
                .flex_col()
                .child(viewer.clone())
                .into_any_element();
        }
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .text_color(cx.theme().muted_foreground)
            .child("Select or create a workspace to start.")
            .into_any_element()
    }
}
