//! Waiting on the agent runtime without waking the window from its thread.
//!
//! Agent state lives on the runtime's own thread, so a window must not await its
//! channels directly: GPUI expects a task's waker to be signalled on the window
//! thread. These helpers do the waiting on a background task instead, and GPUI
//! marshals the wake back where it belongs.

use tokio::sync::watch;
use wings_agent::{AgentEvent, AgentEventReceiver, ClientEvent, ClientEventReceiver};

/// The next value of a watched state.
pub(crate) async fn next_value<T: Clone + Send + 'static>(
    mut receiver: watch::Receiver<T>,
) -> Option<(watch::Receiver<T>, T)> {
    receiver.changed().await.ok()?;
    let value = receiver.borrow_and_update().clone();
    Some((receiver, value))
}

pub(crate) async fn next_agent_event(
    mut receiver: AgentEventReceiver,
) -> Option<(AgentEventReceiver, AgentEvent)> {
    let event = receiver.recv().await?;
    Some((receiver, event))
}

pub(crate) async fn next_client_event(
    mut receiver: ClientEventReceiver,
) -> Option<(ClientEventReceiver, ClientEvent)> {
    let event = receiver.recv().await?;
    Some((receiver, event))
}
