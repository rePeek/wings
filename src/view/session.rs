use super::message::MessageView;
use crate::runtime::Row;
use gpui_kit::{
    component::message_scroller::{MessageScroller, MessageScrollerState},
    *,
};
use std::{collections::HashMap, rc::Rc};
pub(crate) struct SessionView {
    rows: Rc<Vec<Entity<MessageView>>>,
    scroll: Entity<MessageScrollerState>,
}
impl SessionView {
    pub(crate) fn new(cx: &mut Context<Self>) -> Self {
        Self {
            rows: Rc::new(Vec::new()),
            scroll: cx.new(|cx| MessageScrollerState::new(0, cx)),
        }
    }
    pub(crate) fn sync(&mut self, rows: &[Row], cx: &mut Context<Self>) {
        let old: HashMap<_, _> = self
            .rows
            .iter()
            .map(|view| (view.read(cx).row.id.clone(), view.clone()))
            .collect();
        let mut changed = Vec::new();
        let next: Vec<_> = rows
            .iter()
            .enumerate()
            .map(|(ix, row)| {
                if let Some(view) = old.get(&row.id) {
                    if view.read(cx).row != *row {
                        view.update(cx, |view, cx| {
                            view.row = row.clone();
                            cx.notify();
                        });
                        changed.push(ix);
                    }
                    view.clone()
                } else {
                    let scroll = self.scroll.downgrade();
                    cx.new(|_| MessageView::new(row.clone(), scroll, ix))
                }
            })
            .collect();
        let prefix = next
            .iter()
            .zip(self.rows.iter())
            .take_while(|(a, b)| a == b)
            .count();
        let old_len = self.rows.len();
        self.rows = Rc::new(next);
        self.scroll.update(cx, |scroll, cx| {
            if prefix != old_len || rows.len() != old_len {
                scroll.splice(prefix..old_len, rows.len() - prefix, cx);
            }
            for ix in changed {
                scroll.remeasure_items(ix..ix + 1, cx);
            }
        });
        cx.notify();
    }
}
impl Render for SessionView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        if self.rows.is_empty() {
            return div()
                .p_4()
                .child("Send a message to start. Use /model to choose a model.")
                .into_any_element();
        }
        let rows = self.rows.clone();
        MessageScroller::new("transcript", self.scroll.clone(), move |ix, _, _| {
            rows[ix].clone()
        })
        .size_full()
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::SessionView;
    use crate::runtime::Row;
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{AppContext, TestAppContext, WindowOptions};

    #[gpui_kit::test]
    fn transcript_updates_keep_identity_and_switch_removes_old_rows(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |_, cx| {
                cx.new(SessionView::new)
            })
            .unwrap()
        });
        let mut rows: Vec<_> = (0..100)
            .map(|ix| Row {
                id: format!("session-a:{ix}"),
                kind: crate::runtime::RowKind::Answer,
                text: format!("Message {ix}"),
            })
            .collect();
        cx.update(|cx| view.update(cx, |view, cx| view.sync(&rows, cx)));
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        let first = cx.update(|cx| view.read(cx).rows[0].clone());
        rows[0].text.push_str(" streamed update");
        cx.update(|cx| view.update(cx, |view, cx| view.sync(&rows, cx)));
        cx.update(|cx| {
            assert_eq!(view.read(cx).rows[0], first);
            assert!(first.read(cx).row.text.ends_with("streamed update"));
            view.read(cx).scroll.clone().update(cx, |scroll, cx| {
                scroll.scroll_to_item(90, cx);
            });
        });
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        cx.update(|cx| assert!(view.read(cx).scroll.read(cx).logical_scroll_top().item_ix > 0));
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.sync(
                    &[Row {
                        id: "session-b:0".into(),
                        kind: crate::runtime::RowKind::User,
                        text: "New session".into(),
                    }],
                    cx,
                )
            })
        });
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        cx.update(|cx| {
            assert_eq!(view.read(cx).scroll.read(cx).item_count(), 1);
            assert_ne!(view.read(cx).rows[0], first);
        });
    }
}
