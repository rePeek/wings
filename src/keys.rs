use gpui_kit::*;

actions!(
    wings,
    [
        ToggleSidebar,
        FocusChat,
        NewSession,
        DismissPermissionOrCancelTurn
    ]
);

pub(crate) const APP_CONTEXT: &str = "WingsApp";

pub(crate) fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("ctrl-b", ToggleSidebar, Some(APP_CONTEXT)),
        KeyBinding::new("ctrl-1", FocusChat, Some(APP_CONTEXT)),
        KeyBinding::new("ctrl-n", NewSession, Some(APP_CONTEXT)),
        KeyBinding::new("escape", DismissPermissionOrCancelTurn, Some(APP_CONTEXT)),
    ]);
}
