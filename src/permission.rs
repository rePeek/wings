use agent_client_protocol::Responder;
use agent_client_protocol::v1::schema as acp;
#[cfg(test)]
use futures::channel::oneshot;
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

enum PermissionReply {
    Responder(Box<Responder<acp::RequestPermissionResponse>>),
    #[cfg(test)]
    Test(oneshot::Sender<acp::RequestPermissionResponse>),
}

pub(crate) struct PendingPermission {
    id: PermissionId,
    request: acp::RequestPermissionRequest,
    reply: PermissionReply,
}

impl PendingPermission {
    pub(crate) fn id(&self) -> PermissionId {
        self.id
    }

    pub(crate) fn session(&self) -> &acp::SessionId {
        &self.request.session_id
    }

    pub(crate) fn request(&self) -> acp::RequestPermissionRequest {
        self.request.clone()
    }

    pub(crate) fn new(
        request: acp::RequestPermissionRequest,
        responder: Responder<acp::RequestPermissionResponse>,
    ) -> Self {
        Self {
            id: PermissionId::next(),
            request,
            reply: PermissionReply::Responder(Box::new(responder)),
        }
    }

    #[cfg(test)]
    pub(crate) fn into_test_parts(
        self,
    ) -> (
        acp::RequestPermissionRequest,
        oneshot::Sender<acp::RequestPermissionResponse>,
    ) {
        let PermissionReply::Test(reply) = self.reply else {
            panic!("test permission must use a test reply");
        };
        (self.request, reply)
    }

    #[cfg(test)]
    pub(crate) fn for_testing(
        request: acp::RequestPermissionRequest,
        reply: oneshot::Sender<acp::RequestPermissionResponse>,
    ) -> Self {
        Self {
            id: PermissionId::next(),
            request,
            reply: PermissionReply::Test(reply),
        }
    }

    pub(crate) fn select(self, id: Option<acp::PermissionOptionId>) {
        let outcome = permission_outcome(&self.request, id);
        let response = acp::RequestPermissionResponse::new(outcome);
        match self.reply {
            PermissionReply::Responder(responder) => {
                let _ = responder.respond(response);
            }
            #[cfg(test)]
            PermissionReply::Test(reply) => {
                let _ = reply.send(response);
            }
        }
    }
}

fn permission_outcome(
    request: &acp::RequestPermissionRequest,
    id: Option<acp::PermissionOptionId>,
) -> acp::RequestPermissionOutcome {
    id.and_then(|id| request.options.iter().find(|option| option.option_id == id))
        .map(|option| {
            acp::RequestPermissionOutcome::Selected(acp::SelectedPermissionOutcome::new(
                option.option_id.clone(),
            ))
        })
        .unwrap_or(acp::RequestPermissionOutcome::Cancelled)
}

#[derive(Default)]
pub(crate) struct PermissionQueue {
    pending: VecDeque<PendingPermission>,
}

impl PermissionQueue {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn view(&self) -> Option<PermissionView> {
        self.pending.front().map(|permission| PermissionView {
            id: permission.id(),
            request: permission.request(),
        })
    }

    pub(crate) fn request(&mut self, permission: PendingPermission) {
        self.pending.push_back(permission);
    }

    pub(crate) fn resolve(
        &mut self,
        id: PermissionId,
        selection: Option<acp::PermissionOptionId>,
    ) -> bool {
        if !self
            .pending
            .front()
            .is_some_and(|permission| permission.id() == id)
        {
            return false;
        }
        if let Some(permission) = self.pending.pop_front() {
            permission.select(selection);
        }
        true
    }

    pub(crate) fn cancel(&mut self) {
        for permission in self.pending.drain(..) {
            permission.select(None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::tests::testing::fixtures;

    #[test]
    fn permission_selection_maps_only_offered_option_ids() {
        let (permission, mut reply) = fixtures::permission("one");
        let request = permission.request();
        assert_eq!(
            request.options[0].kind,
            acp::PermissionOptionKind::AllowOnce
        );
        assert_eq!(
            request.options[1].kind,
            acp::PermissionOptionKind::RejectOnce
        );
        permission.select(Some("allow".into()));
        reply.assert_selected("allow");
    }

    #[test]
    fn unknown_permission_option_cancels_the_request() {
        let (permission, mut reply) = fixtures::permission("one");
        permission.select(Some("not-offered".into()));
        reply.assert_cancelled();
    }

    #[test]
    fn a_permission_request_belongs_to_its_session() {
        let (permission, _reply) = fixtures::permission("one");
        assert_eq!(permission.session(), &acp::SessionId::new("one"));
        let _ = PermissionId::next();
    }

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
