//! Permission requests, independent of the session that produced them.
//!
//! The ACP request carries the session id, the tool call id and the one-shot
//! reply channel; [`PermissionId`] adds the one thing the payload cannot say:
//! which *queue entry* a dialog belongs to. Answering therefore names the
//! request, and a dialog left over from an earlier request does nothing.
//!
//! The queue itself belongs to the agent runtime; [`Permissions`] is the handle
//! a caller holds to watch it and to answer it.

use crate::acp::{PendingPermission, PermissionId};
use crate::agent::AgentError;
use crate::client::ClientCommand;
use std::collections::VecDeque;
use tokio::sync::watch;

/// What the permission queue looks like right now.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PermissionSnapshot {
    pub active: Option<PermissionView>,
}

/// One request as a dialog shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PermissionView {
    pub id: PermissionId,
    pub session: agent_client_protocol::schema::v1::SessionId,
    pub description: String,
    /// Option id and label pairs, in the order the agent offered them.
    pub options: Vec<(String, String)>,
}

/// The caller's side of the queue: watch it, answer it.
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

    /// The request a dialog should show, if any. Requests are shown one at a time.
    pub fn active(&self) -> Option<PermissionView> {
        self.snapshot.borrow().active.clone()
    }

    pub fn subscribe(&self) -> watch::Receiver<PermissionSnapshot> {
        self.snapshot.clone()
    }

    /// Answers the request with this id, and only that one. An answer naming a
    /// request that is already gone changes nothing.
    pub async fn resolve(
        &self,
        id: PermissionId,
        selection: Option<String>,
    ) -> Result<(), AgentError> {
        let (reply, answer) = tokio::sync::oneshot::channel();
        self.commands
            .send(ClientCommand::ResolvePermission {
                id,
                selection,
                reply,
            })
            .await
            .map_err(|_| AgentError::new("the agent runtime is gone"))?;
        answer
            .await
            .map_err(|_| AgentError::new("the agent runtime is gone"))?
    }
}

/// The runtime's queue: the entries and the reply channels they hold.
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

    /// The handle a caller holds; the client passes the channel it owns.
    pub(crate) fn handle(&self, commands: async_channel::Sender<ClientCommand>) -> Permissions {
        Permissions::new(commands, self.snapshot.subscribe())
    }

    /// Queues one request. Requests are shown one at a time.
    pub(crate) fn request(&mut self, permission: PendingPermission) {
        self.pending.push_back(permission);
        if self.active.is_none() {
            self.promote();
        }
        self.publish();
    }

    /// Answers the request with this id, and only that one.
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

    /// Drops the requests belonging to one session, answering them as cancelled.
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

    /// Drops every outstanding request, answering them as cancelled.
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
        // `send_replace`, not `send`: with no subscriber a `send` would drop the
        // value and the next reader would not see this request at all.
        self.snapshot.send_replace(PermissionSnapshot { active });
    }
}
