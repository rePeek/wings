use super::chat::ChatScreen;
use gpui_kit::*;

/// Window container. It holds one viewer; the chat is the only viewer today.
pub(crate) fn render(chat: Entity<ChatScreen>) -> impl IntoElement {
    div().key_context("WingsApp").size_full().child(chat)
}
