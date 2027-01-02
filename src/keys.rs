use gpui_kit::*;

actions!(
    wings,
    [
        ToggleSidebar,
        FocusChat,
        GoBack,
        NewWorkspace,
        DismissPermissionOrCancelTurn
    ]
);

pub(crate) const APP_CONTEXT: &str = "WingsApp";

pub(crate) fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("ctrl-b", ToggleSidebar, Some(APP_CONTEXT)),
        KeyBinding::new("ctrl-1", FocusChat, Some(APP_CONTEXT)),
        KeyBinding::new("alt-left", GoBack, Some(APP_CONTEXT)),
        KeyBinding::new("ctrl-n", NewWorkspace, Some(APP_CONTEXT)),
        KeyBinding::new("escape", DismissPermissionOrCancelTurn, Some(APP_CONTEXT)),
    ]);
}
