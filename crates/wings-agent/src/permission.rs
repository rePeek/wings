use crate::acp::PendingPermission;
use crate::session::SessionId;
use agent_client_protocol::schema::v1 as acp;
use std::collections::VecDeque;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PermissionId(u64);

impl PermissionId {
    pub(crate) fn next() -> Self {
        static IDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        Self(IDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PermissionSnapshot {
    pub active: Option<PermissionView>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PermissionView {
    pub id: PermissionId,
    pub session: SessionId,
    pub description: String,
    pub options: Vec<(String, String)>,
}

pub(crate) struct PermissionQueue {
    pending: VecDeque<PendingPermission>,
    active: Option<PendingPermission>,
}

impl PermissionQueue {
    fn view(permission: &PendingPermission) -> PermissionView {
        PermissionView {
            id: permission.id(),
            session: SessionId::from_acp(permission.session()),
            description: permission.description(),
            options: permission.options(),
        }
    }

    pub(crate) fn view_for_session(&self, session: &acp::SessionId) -> Option<PermissionView> {
        self.active
            .as_ref()
            .filter(|permission| permission.session() == session)
            .map(Self::view)
    }

    pub(crate) fn new() -> Self {
        Self {
            pending: VecDeque::new(),
            active: None,
        }
    }

    pub(crate) fn request(&mut self, permission: PendingPermission) {
        self.pending.push_back(permission);
        if self.active.is_none() {
            self.promote();
        }
    }

    pub(crate) fn resolve_for_session(
        &mut self,
        session: &acp::SessionId,
        id: PermissionId,
        selection: Option<String>,
    ) -> bool {
        if !self
            .active
            .as_ref()
            .is_some_and(|permission| permission.id() == id && permission.session() == session)
        {
            return false;
        }
        let Some(permission) = self.active.take() else {
            return false;
        };
        permission.select(selection.as_deref());
        self.promote();
        true
    }

    pub(crate) fn cancel_for_session(&mut self, session: &acp::SessionId) {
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
    }

    pub(crate) fn clear(&mut self) {
        for permission in self.pending.drain(..) {
            permission.select(None);
        }
        if let Some(permission) = self.active.take() {
            permission.select(None);
        }
    }

    fn promote(&mut self) {
        self.active = self.pending.pop_front();
    }
}
