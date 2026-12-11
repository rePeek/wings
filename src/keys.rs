use gpui_kit::*;

actions!(
    wings,
    [
        NewSession,
        OpenSessions,
        OpenSettings,
        Dismiss,
        PickerNext,
        PickerPrev
    ]
);

pub(crate) fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("escape", Dismiss, Some("WingsApp")),
        KeyBinding::new("ctrl-n", NewSession, Some("WingsApp")),
        KeyBinding::new("ctrl-p", OpenSessions, Some("WingsApp")),
        KeyBinding::new(
            if cfg!(target_os = "macos") {
                "cmd-,"
            } else {
                "ctrl-,"
            },
            OpenSettings,
            Some("WingsApp"),
        ),
        KeyBinding::new("down", PickerNext, Some("SessionPicker")),
        KeyBinding::new("up", PickerPrev, Some("SessionPicker")),
    ]);
}
