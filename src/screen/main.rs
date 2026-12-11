use super::chat::ChatScreen;
use gpui_kit::*;

/// Owns the main window's content layout.
pub(crate) struct MainScreen {
    chat: Entity<ChatScreen>,
}

impl MainScreen {
    pub(crate) fn new(chat: Entity<ChatScreen>) -> Self {
        Self { chat }
    }
}

impl Render for MainScreen {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .key_context("WingsApp")
            .size_full()
            .child(self.chat.clone())
    }
}
