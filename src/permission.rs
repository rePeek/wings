use agent_client_protocol::Responder;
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

enum PermissionReply {
    Responder(Box<Responder<acp::RequestPermissionResponse>>),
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

    pub(crate) fn select(self, id: Option<acp::PermissionOptionId>) {
        let outcome = permission_outcome(&self.request, id);
        let response = acp::RequestPermissionResponse::new(outcome);
        match self.reply {
            PermissionReply::Responder(responder) => {
                let _ = responder.respond(response);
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
