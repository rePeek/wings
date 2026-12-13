use crate::acp::{PendingPermission, PermissionId};
use crate::agent::AgentError;
use crate::client::ClientCommand;
use std::collections::VecDeque;
use tokio::sync::watch;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PermissionSnapshot {
    pub active: Option<PermissionView>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PermissionView {
    pub id: PermissionId,
    pub session: agent_client_protocol::schema::v1::SessionId,
    pub description: String,
    pub options: Vec<(String, String)>,
}

#[derive(Clone)]
pub struct Permissions {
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

    pub async fn resolve(
        &self,
        id: PermissionId,
        selection: Option<String>,
    ) -> Result<(), AgentError> {
        crate::client::ask(&self.commands, move |reply| {
            ClientCommand::ResolvePermission {
                id,
                selection,
                reply,
            }
        })
        .await
    }
}

pub(crate) struct PermissionQueue {
    pending: VecDeque<PendingPermission>,
    active: Option<PendingPermission>,
    snapshot: watch::Sender<PermissionSnapshot>,
}

impl PermissionQueue {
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

    pub(crate) fn cancel_for_session(
        &mut self,
        session: &agent_client_protocol::schema::v1::SessionId,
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
            session: permission.session().clone(),
            description: permission.description(),
            options: permission.options(),
        });
        self.snapshot.send_replace(PermissionSnapshot { active });
    }
}
