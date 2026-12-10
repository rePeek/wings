use gpui_kit::*;

actions!(
    wings,
    [NewSession, OpenSessions, OpenSettings, Dismiss, PickerNext, PickerPrev]
);

pub(crate) mod chat;
pub(crate) mod dialog;
pub(crate) mod main;
pub(crate) mod message;
pub(crate) mod picker;
pub(crate) mod settings;
