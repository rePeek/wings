//! Permission requests, independent of the session that produced them.
//!
//! The ACP request carries the session id, the tool call id and the one-shot
//! reply channel; [`PermissionId`] adds the one thing the payload cannot say:
//! which *queue entry* a dialog belongs to. Answering therefore names the
//! request, and a dialog left over from an earlier request does nothing.

use crate::general::acp::{PendingPermission, PermissionId};
use gpui_kit::*;
use std::collections::VecDeque;

pub(crate) struct Permissions {
    pending: VecDeque<PendingPermission>,
    active: Option<PendingPermission>,
}

impl Permissions {
    pub(crate) fn new() -> Self {
        Self {
            pending: VecDeque::new(),
            active: None,
        }
    }

    /// Queues one request. Requests are shown one at a time.
    pub(crate) fn request(&mut self, permission: PendingPermission, cx: &mut Context<Self>) {
        self.pending.push_back(permission);
        if self.active.is_none() {
            self.promote();
        }
        cx.notify();
    }

    pub(crate) fn active(&self) -> Option<&PendingPermission> {
        self.active.as_ref()
    }

    /// Puts the next queued request on screen.
    fn promote(&mut self) {
        self.active = self.pending.pop_front();
    }

    /// Answers the request with this id, and only that one. A dialog whose
    /// request is already gone changes nothing.
    pub(crate) fn resolve(
        &mut self,
        id: PermissionId,
        selection: Option<String>,
        cx: &mut Context<Self>,
    ) {
        // Not the request on screen: leave it alone and ignore the answer.
        if self.active.as_ref().map(PendingPermission::id) != Some(id) {
            return;
        }
        let Some(permission) = self.active.take() else {
            return;
        };
        permission.select(selection.as_deref());
        self.promote();
        cx.notify();
    }

    /// Drops the requests belonging to one session, answering them as cancelled.
    /// Another session's queued request is left alone.
    pub(crate) fn cancel_for_session(&mut self, session: &str, cx: &mut Context<Self>) {
        let mut kept = VecDeque::new();
        while let Some(permission) = self.pending.pop_front() {
            if permission.session() == session {
                permission.select(None);
            } else {
                kept.push_back(permission);
            }
        }
        self.pending = kept;
        match self.active.take() {
            Some(permission) if permission.session() == session => {
                permission.select(None);
                self.promote();
            }
            Some(permission) => self.active = Some(permission),
            None => self.promote(),
        }
        cx.notify();
    }

    /// Drops every outstanding request, answering them as cancelled.
    pub(crate) fn clear(&mut self, cx: &mut Context<Self>) {
        for permission in self.pending.drain(..) {
            permission.select(None);
        }
        if let Some(permission) = self.active.take() {
            permission.select(None);
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use crate::general::acp::{BackendEvent, PendingPermission, fixtures};
    use crate::general::permission::Permissions;
    use gpui_kit::AppContext;

    fn pending(permission: BackendEvent) -> PendingPermission {
        match permission {
            BackendEvent::Permission(permission) => *permission,
            _ => panic!("expected a permission event"),
        }
    }

    #[gpui_kit::test]
    fn requests_are_answered_one_at_a_time(cx: &mut gpui_kit::TestAppContext) {
        let permissions = cx.new(|_| Permissions::new());
        let (first, mut first_reply) = fixtures::permission("session");
        let (second, mut second_reply) = fixtures::permission("session");
        let (first, second) = (pending(first), pending(second));
        let (first_id, second_id) = (first.id(), second.id());
        permissions.update(cx, |permissions, cx| {
            permissions.request(first, cx);
            permissions.request(second, cx);
        });
        second_reply.assert_pending();

        permissions.update(cx, |permissions, cx| {
            permissions.resolve(first_id, Some("allow".into()), cx)
        });
        first_reply.assert_selected("allow");

        permissions.update(cx, |permissions, cx| {
            permissions.resolve(second_id, Some("reject".into()), cx)
        });
        second_reply.assert_selected("reject");
        assert!(permissions.read_with(cx, |permissions, _| permissions.active().is_none()));
    }

    #[gpui_kit::test]
    fn an_answer_from_a_stale_dialog_is_ignored(cx: &mut gpui_kit::TestAppContext) {
        let permissions = cx.new(|_| Permissions::new());
        let (first, mut first_reply) = fixtures::permission("session");
        let (second, mut second_reply) = fixtures::permission("session");
        let (first, second) = (pending(first), pending(second));
        let first_id = first.id();
        permissions.update(cx, |permissions, cx| permissions.request(first, cx));
        permissions.update(cx, |permissions, cx| {
            permissions.resolve(first_id, Some("allow".into()), cx);
            permissions.request(second, cx);
        });
        first_reply.assert_selected("allow");

        // The old dialog answers again, naming the request it belonged to.
        permissions.update(cx, |permissions, cx| {
            permissions.resolve(first_id, Some("reject".into()), cx)
        });
        second_reply.assert_pending();
    }

    #[gpui_kit::test]
    fn cancelling_one_session_leaves_another_queued(cx: &mut gpui_kit::TestAppContext) {
        let permissions = cx.new(|_| Permissions::new());
        let (first, mut first_reply) = fixtures::permission("first");
        let (second, mut second_reply) = fixtures::permission("second");
        permissions.update(cx, |permissions, cx| {
            permissions.request(pending(first), cx);
            permissions.request(pending(second), cx);
        });
        permissions.update(cx, |permissions, cx| {
            permissions.cancel_for_session("first", cx)
        });
        first_reply.assert_cancelled();
        second_reply.assert_pending();
        assert!(
            permissions.read_with(cx, |permissions, _| permissions
                .active()
                .map(|p| p.session().to_owned()))
                == Some("second".to_owned())
        );
    }

    #[gpui_kit::test]
    fn clearing_cancels_every_outstanding_request(cx: &mut gpui_kit::TestAppContext) {
        let permissions = cx.new(|_| Permissions::new());
        let (first, mut first_reply) = fixtures::permission("session");
        let (second, mut second_reply) = fixtures::permission("session");
        permissions.update(cx, |permissions, cx| {
            permissions.request(pending(first), cx);
            permissions.request(pending(second), cx);
            permissions.clear(cx);
        });
        first_reply.assert_cancelled();
        second_reply.assert_cancelled();
        assert!(permissions.read_with(cx, |permissions, _| permissions.active().is_none()));
    }
}
