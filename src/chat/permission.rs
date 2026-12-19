use crate::acp::PendingPermission;

use agent_client_protocol::v1::schema as acp;
use std::collections::VecDeque;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PermissionId(u64);

impl PermissionId {
    pub(crate) fn next() -> Self {
        static IDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        Self(IDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PermissionView {
    pub id: PermissionId,
    pub request: acp::RequestPermissionRequest,
}

#[derive(Default)]
pub(crate) struct PermissionQueue {
    pending: VecDeque<PendingPermission>,
    active: Option<PendingPermission>,
}

impl PermissionQueue {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    fn to_view(permission: &PendingPermission) -> PermissionView {
        PermissionView {
            id: permission.id(),
            request: permission.request(),
        }
    }

    pub(crate) fn view(&self) -> Option<PermissionView> {
        self.active.as_ref().map(Self::to_view)
    }

    pub(crate) fn request(&mut self, permission: PendingPermission) {
        if self.active.is_none() {
            self.active = Some(permission);
        } else {
            self.pending.push_back(permission);
        }
    }

    pub(crate) fn resolve(
        &mut self,
        id: PermissionId,
        selection: Option<acp::PermissionOptionId>,
    ) -> bool {
        if !self
            .active
            .as_ref()
            .is_some_and(|permission| permission.id() == id)
        {
            return false;
        }
        if let Some(permission) = self.active.take() {
            permission.select(selection);
        }
        self.active = self.pending.pop_front();
        true
    }

    pub(crate) fn cancel(&mut self) {
        for permission in self.pending.drain(..) {
            permission.select(None);
        }
        if let Some(permission) = self.active.take() {
            permission.select(None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::testing::fixtures;

    #[test]
    fn permissions_are_queued_and_resolved_in_order() {
        let (one, mut one_reply) = fixtures::permission("one");
        let (two, mut two_reply) = fixtures::permission("two");
        let mut queue = PermissionQueue::new();
        queue.request(one);
        queue.request(two);

        let first = queue.view().expect("first active");
        assert_eq!(
            first.request.options[0].kind,
            acp::PermissionOptionKind::AllowOnce
        );
        assert!(queue.resolve(first.id, Some("allow".into())));
        one_reply.assert_selected("allow");
        two_reply.assert_pending();
        assert!(queue.view().is_some());
        assert!(!queue.resolve(first.id, Some("allow".into())));
        let second = queue.view().unwrap();
        assert!(queue.resolve(second.id, Some("reject".into())));
        two_reply.assert_selected("reject");
        assert!(queue.view().is_none());
    }
}
