//! Permission requests, independent of the session that produced them.
//!
//! The ACP request itself carries the identity we answer with: the session id,
//! the tool call id and the one-shot reply channel all live in
//! [`PendingPermission`], so a stale dialog can never answer a newer request.
//! How the request is shown is up to the screen; this only decides order.

use crate::general::acp::PendingPermission;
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
            self.active = self.pending.pop_front();
        }
        cx.notify();
    }

    pub(crate) fn active(&self) -> Option<&PendingPermission> {
        self.active.as_ref()
    }

    /// Answers the request on screen with an offered option, or cancels it, then
    /// promotes the next one.
    pub(crate) fn resolve(&mut self, selection: Option<String>, cx: &mut Context<Self>) {
        if let Some(permission) = self.active.take() {
            permission.select(selection.as_deref());
        }
        self.active = self.pending.pop_front();
        cx.notify();
    }

    /// Drops every outstanding request, answering them as cancelled. Used when
    /// the turn is cancelled or the connection ends.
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
        permissions.update(cx, |permissions, cx| {
            permissions.request(pending(first), cx);
            permissions.request(pending(second), cx);
        });
        second_reply.assert_pending();

        permissions.update(cx, |permissions, cx| {
            permissions.resolve(Some("allow".into()), cx)
        });
        first_reply.assert_selected("allow");

        permissions.update(cx, |permissions, cx| {
            permissions.resolve(Some("reject".into()), cx)
        });
        second_reply.assert_selected("reject");
        assert!(permissions.read_with(cx, |permissions, _| permissions.active().is_none()));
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
