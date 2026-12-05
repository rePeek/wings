use super::message::MessageView;
use gpui_kit::{
    component::message_scroller::{MessageScroller, MessageScrollerState},
    *,
};
use std::rc::Rc;
use wings_session::Session;

pub(crate) struct SessionView {
    rows: Rc<Vec<Entity<MessageView>>>,
    scroll: Entity<MessageScrollerState>,
}
impl SessionView {
    pub(crate) fn new(session: &Session, cx: &mut Context<Self>) -> Self {
        // Validated Session owns a valid head. Build only the current path, not other branches.
        let path = session.history_path().expect("validated session path");
        let scroll = cx.new(|cx| MessageScrollerState::new(path.len(), cx));
        let rows: Vec<_> = path
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                cx.new(|_| {
                    MessageView::new(entry.message()).with_scroller(scroll.downgrade(), index)
                })
            })
            .collect();
        scroll.update(cx, |state, cx| {
            state.scroll_to_item(0, cx);
        });
        Self {
            rows: Rc::new(rows),
            scroll,
        }
    }
}
impl Render for SessionView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        if self.rows.is_empty() {
            return div()
                .p_4()
                .child("No messages in this session")
                .into_any_element();
        }
        let rows = self.rows.clone();
        MessageScroller::new("history", self.scroll.clone(), move |index, _, _| {
            rows[index].clone()
        })
        .size_full()
        .min_h_0()
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::SessionView;
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{AppContext, TestAppContext, WindowOptions};
    use wings_session::{Message, Session, SessionConfig};

    #[gpui_kit::test]
    fn renders_only_head_path_and_can_scroll_long_history(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let mut session = Session::new("Long history", SessionConfig::new("/synthetic"));
        let payload = |text: &str| {
            Message::new(
                "user",
                serde_json::json!({"content":text})
                    .as_object()
                    .unwrap()
                    .clone(),
            )
            .unwrap()
        };
        let root = session.append(payload("Root")).unwrap();
        session.append(payload("Excluded branch")).unwrap();
        session.set_head(Some(root)).unwrap();
        for index in 0..100 {
            session
                .append(payload(&format!(
                    "Message {index}\n\nLong body with selectable text."
                )))
                .unwrap();
        }
        let (handle, view) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |_, cx| {
                cx.new(|cx| SessionView::new(&session, cx))
            })
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        cx.run_until_parked();
        cx.update(|cx| {
            let view = view.read(cx);
            assert_eq!(view.rows.len(), 101);
            assert_eq!(view.scroll.read(cx).item_count(), 101);
        });
        let text_ids = cx.update(|cx| view.read(cx).rows[0].read(cx).text_state_ids());
        assert!(text_ids.iter().any(Option::is_some));
        cx.update(|cx| {
            view.read(cx).scroll.clone().update(cx, |scroll, cx| {
                assert!(scroll.scroll_to_item(90, cx));
            })
        });
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        cx.update(|cx| assert!(view.read(cx).scroll.read(cx).logical_scroll_top().item_ix > 0));
        // Virtual rows can be unmounted; the owner must keep parsing/selection state.
        for row in [0, 90, 0] {
            cx.update(|cx| {
                view.read(cx).scroll.clone().update(cx, |scroll, cx| {
                    scroll.scroll_to_item(row, cx);
                })
            });
            cx.update_window(handle, |_, window, cx| window.render_frame(cx))
                .unwrap();
            cx.run_until_parked();
        }
        cx.update(|cx| assert_eq!(view.read(cx).rows[0].read(cx).text_state_ids(), text_ids));
    }

    #[gpui_kit::test]
    #[ignore = "requires WINGS_VIEWER_SESSION pointing to a private local Pi JSONL file"]
    fn real_session_viewer_smoke(cx: &mut TestAppContext) {
        let path = std::env::var_os("WINGS_VIEWER_SESSION").expect("WINGS_VIEWER_SESSION");
        let session =
            wings::session_import::import(path, wings::session_import::SessionFormat::Pi).unwrap();
        let count = session.history_path().unwrap().len();
        assert!(count > 0);
        cx.update(gpui_kit::init);
        let (handle, view) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |_, cx| {
                cx.new(|cx| SessionView::new(&session, cx))
            })
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        cx.run_until_parked();
        for row in [0, count / 2, count - 1] {
            cx.update(|cx| {
                view.read(cx).scroll.clone().update(cx, |scroll, cx| {
                    scroll.scroll_to_item(row, cx);
                })
            });
            cx.update_window(handle, |_, window, cx| window.render_frame(cx))
                .unwrap();
            cx.run_until_parked();
        }
        cx.update(|cx| assert_eq!(view.read(cx).rows.len(), count));
    }
}
