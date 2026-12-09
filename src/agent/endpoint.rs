use std::sync::Arc;

use super::presentation::{Presentation, Request};

pub struct Endpoint {
    updates: async_channel::Receiver<Presentation>,
    closed: async_channel::Receiver<()>,
    send: Arc<dyn Fn(Request) -> bool + Send + Sync>,
}

impl Endpoint {
    pub fn new(
        updates: async_channel::Receiver<Presentation>,
        closed: async_channel::Receiver<()>,
        send: impl Fn(Request) -> bool + Send + Sync + 'static,
    ) -> Self {
        Self {
            updates,
            closed,
            send: Arc::new(send),
        }
    }
    pub fn request(&self, request: Request) -> bool {
        (self.send)(request)
    }
    pub fn updates(&self) -> &async_channel::Receiver<Presentation> {
        &self.updates
    }
    pub fn closed(&self) -> &async_channel::Receiver<()> {
        &self.closed
    }
}
