use gpui_kit::*;

actions!(wings, [ToggleSidebar, FocusContent, NewSession, Dismiss]);

pub(crate) fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("ctrl-b", ToggleSidebar, Some("WingsApp")),
        KeyBinding::new("ctrl-1", FocusContent, Some("WingsApp")),
        KeyBinding::new("ctrl-n", NewSession, Some("WingsApp")),
        KeyBinding::new("escape", Dismiss, Some("WingsApp")),
    ]);
}
