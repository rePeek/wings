use crate::acp::PendingPermission;
use crate::agent::AgentError;
use crate::client::ClientCommand;
use agent_client_protocol::schema::v1 as acp;
use crate::session::SessionId;
use std::collections::VecDeque;
use tokio::sync::watch;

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

#[derive(Clone)]
pub(crate) struct Permissions {
    commands: async_channel::Sender<ClientCommand>,
    snapshot: watch::Receiver<PermissionSnapshot>,
}

impl Permissions {
    pub(crate) fn new(
        commands: async_channel::Sender<ClientCommand>,
        snapshot: watch::Receiver<PermissionSnapshot>,
    ) -> Self {
        Self { commands, snapshot }
    }

    pub fn snapshot(&self) -> PermissionSnapshot {
        self.snapshot.borrow().clone()
    }

    pub fn active(&self) -> Option<PermissionView> {
        self.snapshot.borrow().active.clone()
    }

    pub fn subscribe(&self) -> watch::Receiver<PermissionSnapshot> {
        self.snapshot.clone()
    }
}

pub(crate) struct PermissionQueue {
    pending: VecDeque<PendingPermission>,
    active: Option<PendingPermission>,
    snapshot: watch::Sender<PermissionSnapshot>,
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
        let view = |permission: &PendingPermission| permission.session() == session;
        self.active
            .as_ref()
            .filter(|permission| view(permission))
            .or_else(|| self.pending.iter().find(|permission| view(permission)))
            .map(Self::view)
    }
    pub(crate) fn new() -> Self {
        let (snapshot, _) = watch::channel(PermissionSnapshot::default());
        Self {
            pending: VecDeque::new(),
            active: None,
            snapshot,
        }
    }

    pub(crate) fn handle(&self, commands: async_channel::Sender<ClientCommand>) -> Permissions {
        Permissions::new(commands, self.snapshot.subscribe())
    }

    pub(crate) fn request(&mut self, permission: PendingPermission) {
        self.pending.push_back(permission);
        if self.active.is_none() {
            self.promote();
        }
        self.publish();
    }

    pub(crate) fn resolve(&mut self, id: PermissionId, selection: Option<String>) {
        if self.active.as_ref().map(PendingPermission::id) != Some(id) {
            return;
        }
        let Some(permission) = self.active.take() else {
            return;
        };
        permission.select(selection.as_deref());
        self.promote();
        self.publish();
    }

    pub(crate) fn resolve_for_session(
        &mut self,
        session: &acp::SessionId,
        id: PermissionId,
        selection: Option<String>,
    ) {
        if self.active.as_ref().map(PendingPermission::id) != Some(id)
            || self.active.as_ref().is_some_and(|p| p.session() != session)
        {
            return;
        }
        let Some(permission) = self.active.take() else {
            return;
        };
        permission.select(selection.as_deref());
        self.promote();
        self.publish();
    }

    pub(crate) fn cancel_for_session(
        &mut self,
        session: &acp::SessionId,
    ) {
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
        self.publish();
    }

    pub(crate) fn clear(&mut self) {
        for permission in self.pending.drain(..) {
            permission.select(None);
        }
        if let Some(permission) = self.active.take() {
            permission.select(None);
        }
        self.publish();
    }

    fn promote(&mut self) {
        self.active = self.pending.pop_front();
    }

    fn publish(&self) {
        let active = self.active.as_ref().map(|permission| PermissionView {
            id: permission.id(),
            session: SessionId::from_acp(permission.session()),
            description: permission.description(),
            options: permission.options(),
        });
        self.snapshot.send_replace(PermissionSnapshot { active });
    }
}
