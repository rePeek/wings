use gpui_kit::component::{ActiveTheme, Disableable, button::Button};
use gpui_kit::*;

use wings_session::{Session, SessionConfig, SessionId};

actions!(
    wings,
    [NewSession, NextSession, PreviousSession, CloseSession]
);

pub(crate) fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("ctrl-n", NewSession, Some("WingsApp")),
        KeyBinding::new("ctrl-tab", NextSession, Some("WingsApp")),
        KeyBinding::new("ctrl-shift-tab", PreviousSession, Some("WingsApp")),
        KeyBinding::new("ctrl-w", CloseSession, Some("WingsApp")),
    ]);
}

pub(crate) struct WingsApp {
    sessions: Vec<Session>,
    // None exactly when sessions is empty; otherwise references a retained session.
    active: Option<SessionId>,
    next_sequence: u64,
    focus_handle: FocusHandle,
}

impl WingsApp {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);
        let session = Session::new(
            "Session 1",
            SessionConfig::new(std::env::current_dir().unwrap_or_else(|_| ".".into())),
        );
        let active = Some(session.id());
        Self {
            sessions: vec![session],
            active,
            next_sequence: 2,
            focus_handle,
        }
    }

    fn active_index(&self) -> Option<usize> {
        self.sessions
            .iter()
            .position(|session| Some(session.id()) == self.active)
    }

    fn new_session(&mut self, _: &NewSession, _: &mut Window, cx: &mut Context<Self>) {
        let session = Session::new(
            format!("Session {}", self.next_sequence),
            SessionConfig::new(std::env::current_dir().unwrap_or_else(|_| ".".into())),
        );
        self.next_sequence = self
            .next_sequence
            .checked_add(1)
            .expect("Session name sequence exhausted");
        self.active = Some(session.id());
        self.sessions.push(session);
        cx.notify();
    }

    fn next_session(&mut self, _: &NextSession, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.active_index() {
            self.activate((index + 1) % self.sessions.len(), cx);
        }
    }

    fn previous_session(&mut self, _: &PreviousSession, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.active_index() {
            self.activate((index + self.sessions.len() - 1) % self.sessions.len(), cx);
        }
    }

    fn activate(&mut self, index: usize, cx: &mut Context<Self>) {
        let id = self.sessions[index].id();
        if self.active != Some(id) {
            self.active = Some(id);
            cx.notify();
        }
    }

    fn close_session(&mut self, _: &CloseSession, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.active_index() else {
            return;
        };
        self.sessions.remove(index);
        self.active = self
            .sessions
            .get(index.min(self.sessions.len().saturating_sub(1)))
            .map(Session::id);
        // Closing a focused button must not leave shortcuts without a focus path.
        self.focus_handle.focus(window, cx);
        cx.notify();
    }
}

impl Render for WingsApp {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title = self
            .active_index()
            .map_or("No active session", |index| self.sessions[index].name());
        div()
            .key_context("WingsApp")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::new_session))
            .on_action(cx.listener(Self::next_session))
            .on_action(cx.listener(Self::previous_session))
            .on_action(cx.listener(Self::close_session))
            .flex()
            .flex_col()
            .size_full()
            .p_4()
            .gap_4()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(div().text_xl().child(title.to_owned()))
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(format!("{} sessions open", self.sessions.len())),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        Button::new("new-session").label("New session").on_click(
                            |_, window, cx| window.dispatch_action(Box::new(NewSession), cx),
                        ),
                    )
                    .child(
                        Button::new("previous-session")
                            .label("Previous session")
                            .disabled(self.sessions.len() < 2)
                            .on_click(|_, window, cx| {
                                window.dispatch_action(Box::new(PreviousSession), cx)
                            }),
                    )
                    .child(
                        Button::new("next-session")
                            .label("Next session")
                            .disabled(self.sessions.len() < 2)
                            .on_click(|_, window, cx| {
                                window.dispatch_action(Box::new(NextSession), cx)
                            }),
                    )
                    .child(
                        Button::new("close-session")
                            .label("Close session")
                            .disabled(self.active.is_none())
                            .on_click(|_, window, cx| {
                                window.dispatch_action(Box::new(CloseSession), cx)
                            }),
                    ),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(
                        "Ctrl+N: new · Ctrl+Tab: next · Ctrl+Shift+Tab: previous · Ctrl+W: close",
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{WingsApp, bind_keys};
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{AppContext, TestAppContext, WindowOptions};

    #[gpui_kit::test]
    fn keyboard_session_lifecycle(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_keys(cx);
        });
        let (handle, app) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| WingsApp::new(window, cx))
            })
            .unwrap()
        });
        let original = cx.update(|cx| app.read(cx).active.unwrap());
        for key in ["ctrl-n", "ctrl-n", "ctrl-tab"] {
            cx.update_window(handle, |_, window, cx| window.press(key, cx))
                .unwrap();
        }
        cx.update(|cx| {
            let app = app.read(cx);
            assert_eq!(app.sessions.len(), 3);
            assert_eq!(app.active, Some(original));
            assert_eq!(app.sessions[0].name(), "Session 1");
        });
        cx.update_window(handle, |_, window, cx| window.press("ctrl-shift-tab", cx))
            .unwrap();
        cx.update(|cx| assert_eq!(app.read(cx).active_index(), Some(2)));
        for expected in [Some(1), Some(0), None, None] {
            cx.update_window(handle, |_, window, cx| window.press("ctrl-w", cx))
                .unwrap();
            cx.update(|cx| assert_eq!(app.read(cx).active_index(), expected));
        }
        for key in ["ctrl-tab", "ctrl-shift-tab", "ctrl-n"] {
            cx.update_window(handle, |_, window, cx| window.press(key, cx))
                .unwrap();
        }
        cx.update(|cx| {
            let app = app.read(cx);
            assert_eq!(app.sessions.len(), 1);
            assert_eq!(app.sessions[0].name(), "Session 4");
            assert_ne!(app.active, Some(original));
        });
    }

    #[gpui_kit::test]
    fn buttons_dispatch_actions_and_close_selects_right_neighbor(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_keys(cx);
        });
        let (handle, app) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| WingsApp::new(window, cx))
            })
            .unwrap()
        });
        for button in [
            "new-session",
            "new-session",
            "previous-session",
            "close-session",
        ] {
            cx.update_window(handle, |_, window, cx| window.click(button, cx))
                .unwrap();
            cx.run_until_parked();
        }
        cx.update(|cx| {
            let app = app.read(cx);
            assert_eq!(app.sessions.len(), 2);
            assert_eq!(app.active_index(), Some(1));
            assert_eq!(app.sessions[1].name(), "Session 3");
        });
    }

    #[gpui_kit::test]
    fn empty_state_recovers_after_pointer_close(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_keys(cx);
        });
        let (handle, app) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| WingsApp::new(window, cx))
            })
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| {
            window.press("ctrl-tab", cx);
            window.press("ctrl-shift-tab", cx);
        })
        .unwrap();
        cx.update(|cx| assert_eq!(app.read(cx).active_index(), Some(0)));
        cx.update_window(handle, |_, window, cx| window.click("close-session", cx))
            .unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            for id in ["close-session", "next-session", "previous-session"] {
                assert_eq!(window.find(id).disabled(), Some(true));
                window.click(id, cx);
            }
        })
        .unwrap();
        cx.run_until_parked();
        cx.update(|cx| {
            assert!(app.read(cx).sessions.is_empty());
            assert_eq!(app.read(cx).active, None);
        });
        cx.update_window(handle, |_, window, cx| window.press("ctrl-n", cx))
            .unwrap();
        cx.update(|cx| {
            let app = app.read(cx);
            assert_eq!(app.active_index(), Some(0));
            assert_eq!(app.sessions[0].name(), "Session 2");
        });
    }
}
