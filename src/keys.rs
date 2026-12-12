use gpui_kit::*;

actions!(
    wings,
    [
        NewSession,
        OpenSessions,
        OpenSettings,
        Dismiss,
        PickerUp,
        PickerDown,
        PickerOpen
    ]
);

pub(crate) fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("escape", Dismiss, Some("WingsApp")),
        KeyBinding::new("ctrl-n", NewSession, Some("WingsApp")),
        KeyBinding::new("ctrl-p", OpenSessions, Some("WingsApp")),
        KeyBinding::new("up", PickerUp, Some("SessionPicker")),
        KeyBinding::new("down", PickerDown, Some("SessionPicker")),
        KeyBinding::new("enter", PickerOpen, Some("SessionPicker")),
        KeyBinding::new(
            if cfg!(target_os = "macos") {
                "cmd-,"
            } else {
                "ctrl-,"
            },
            OpenSettings,
            Some("WingsApp"),
        ),
    ]);
}
