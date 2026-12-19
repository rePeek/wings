use crate::agent::acp::PendingPermission;

use agent_client_protocol::v1::schema as acp;
use std::collections::{HashMap, VecDeque};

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
struct SessionPermissions {
    pending: VecDeque<PendingPermission>,
    active: Option<PendingPermission>,
}

impl SessionPermissions {
    fn promote(&mut self) {
        self.active = self.pending.pop_front();
    }
}

pub(crate) struct PermissionQueue {
    sessions: HashMap<acp::SessionId, SessionPermissions>,
}

impl PermissionQueue {
    fn view(permission: &PendingPermission) -> PermissionView {
        PermissionView {
            id: permission.id(),
            request: permission.request(),
        }
    }

    pub(crate) fn view_for_session(&self, session: &acp::SessionId) -> Option<PermissionView> {
        self.sessions
            .get(session)
            .and_then(|queue| queue.active.as_ref())
            .map(Self::view)
    }

    pub(crate) fn new() -> Self {
        Self {
            sessions: HashMap::new(),
        }
    }

    pub(crate) fn request(&mut self, permission: PendingPermission) {
        let queue = self
            .sessions
            .entry(permission.session().clone())
            .or_default();
        queue.pending.push_back(permission);
        if queue.active.is_none() {
            queue.promote();
        }
    }

    pub(crate) fn resolve_for_session(
        &mut self,
        session: &acp::SessionId,
        id: PermissionId,
        selection: Option<acp::PermissionOptionId>,
    ) -> bool {
        let Some(queue) = self.sessions.get_mut(session) else {
            return false;
        };
        if !queue
            .active
            .as_ref()
            .is_some_and(|permission| permission.id() == id)
        {
            return false;
        }
        let Some(permission) = queue.active.take() else {
            return false;
        };
        permission.select(selection);
        queue.promote();
        if queue.active.is_none() {
            self.sessions.remove(session);
        }
        true
    }

    pub(crate) fn cancel_for_session(&mut self, session: &acp::SessionId) {
        let Some(queue) = self.sessions.remove(session) else {
            return;
        };
        for permission in queue.pending {
            permission.select(None);
        }
        if let Some(permission) = queue.active {
            permission.select(None);
        }
    }

    pub(crate) fn clear(&mut self) {
        for (_, queue) in self.sessions.drain() {
            for permission in queue.pending {
                permission.select(None);
            }
            if let Some(permission) = queue.active {
                permission.select(None);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::testing::fixtures;

    #[test]
    fn permissions_are_queued_independently_per_session() {
        let (one, mut one_reply) = fixtures::permission("one");
        let (one_next, mut one_next_reply) = fixtures::permission("one");
        let (two, mut two_reply) = fixtures::permission("two");
        let mut queue = PermissionQueue::new();
        queue.request(one);
        queue.request(one_next);
        queue.request(two);

        let one = queue
            .view_for_session(&"one".into())
            .expect("session one active");
        let two = queue
            .view_for_session(&"two".into())
            .expect("session two active");
        assert_ne!(one.id, two.id);
        assert_eq!(
            two.request.options[0].kind,
            acp::PermissionOptionKind::AllowOnce
        );
        assert!(queue.resolve_for_session(&"one".into(), one.id, Some("allow".into())));
        one_reply.assert_selected("allow");
        one_next_reply.assert_pending();
        assert!(queue.view_for_session(&"one".into()).is_some());
        let two_id = queue.view_for_session(&"two".into()).unwrap().id;
        assert!(queue.resolve_for_session(&"two".into(), two_id, Some("reject".into())));
        two_reply.assert_selected("reject");

        let next = queue
            .view_for_session(&"one".into())
            .expect("queued request");
        assert!(queue.resolve_for_session(&"one".into(), next.id, Some("allow".into())));
        one_next_reply.assert_selected("allow");
        assert!(queue.view_for_session(&"one".into()).is_none());
    }
}
