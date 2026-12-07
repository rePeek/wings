//! Thread boundary: Rig owns all execution and persisted state; GPUI receives projections.
use rig_harness::harness_protocol::SessionId;
use rig_harness::prelude::*;
use rig_harness::rig_ecs::{
    agent::{ActiveTurn, CallOf, Conversation, Notice, Partial, StopTurn},
    inbox::{Deliver, DeliveryMode},
    tasks::Wake,
};
use std::sync::{Arc, Mutex, mpsc};

pub(crate) enum Request {
    Send(String),
    Stop,
    Pick(Entity, Option<Chosen>),
    Switch(SessionId),
    Quit,
}
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Row {
    pub(crate) id: String,
    pub(crate) role: String,
    pub(crate) body: String,
}
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Question {
    pub(crate) entity: Entity,
    pub(crate) title: String,
    pub(crate) body: String,
    pub(crate) choices: Vec<String>,
    pub(crate) free_text: bool,
    pub(crate) multiple: bool,
    pub(crate) secret: bool,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Presentation {
    pub(crate) rows: Vec<Row>,
    pub(crate) busy: bool,
    pub(crate) ready: bool,
    pub(crate) session: String,
    pub(crate) notices: Vec<String>,
    pub(crate) question: Option<Question>,
}
pub(crate) struct Runtime {
    commands: mpsc::Sender<Request>,
    wake: Arc<Mutex<Option<Wake>>>,
    pub(crate) done: async_channel::Receiver<()>,
}
impl Runtime {
    pub(crate) fn start() -> (Self, async_channel::Receiver<Presentation>) {
        Self::start_in(Home::from_env())
    }
    fn start_in(home: Home) -> (Self, async_channel::Receiver<Presentation>) {
        let (finished, done) = async_channel::bounded(1);
        let (commands, receiver) = mpsc::channel();
        let receiver = Arc::new(Mutex::new(receiver));
        let (updates, snapshots) = async_channel::bounded(1);
        let wake = Arc::new(Mutex::new(None));
        let thread_wake = wake.clone();
        std::thread::Builder::new()
            .name("wings-harness".into())
            .spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let mut session = SessionId::from_env()
                        .ok()
                        .flatten()
                        .unwrap_or_else(SessionId::generate);
                    loop {
                        let next = Arc::new(Mutex::new(None));
                        let dir = home.session(&session);
                        if let Err(error) = std::fs::create_dir_all(dir.path()) {
                            let _ = updates.send_blocking(Presentation {
                                notices: vec![error.to_string()],
                                ..Default::default()
                            });
                            break;
                        }
                        let mut app = rig_harness::App::new();
                        app.set_error_handler(rig_harness::error::warn)
                            .insert_resource(Invoked::from_env())
                            .insert_resource(SessionPaths(dir))
                            .insert_resource(RigHome(home.clone()))
                            .add_plugins((HeadlessPlugins, RigHarnessPlugins));
                        app.add_front(Front::new("wings").headless().on_terminal().shows_pickers());
                        app.add_plugins((
                            rig_basics::models::ModelsPlugin,
                            rig_basics::prompt::DefaultPromptPlugin,
                            rig_basics::coding_tools::ReadTool,
                            rig_basics::coding_tools::EditTool,
                            rig_basics::coding_tools::WriteTool,
                            rig_basics::coding_tools::ShellTool,
                            rig_basics::approval::ApprovalPlugin,
                        ));
                        app.world_mut().spawn(Answerer::default());
                        app.insert_resource(Bridge {
                            receiver: receiver.clone(),
                            updates: updates.clone(),
                            last: None,
                            notices: Vec::new(),
                            next: next.clone(),
                            session: session.to_string(),
                        })
                        .add_systems(PreUpdate, receive)
                        .add_systems(PostUpdate, publish)
                        .add_systems(AgentPass, guard_mutations.in_set(Stage::Gate));
                        *thread_wake.lock().unwrap() = Some(app.world().resource::<Wake>().clone());
                        app.run();
                        *thread_wake.lock().unwrap() = None;
                        let chosen = next.lock().unwrap().take();
                        match chosen {
                            Some(id) => session = id,
                            None => break,
                        }
                    }
                }));
                if result.is_err() {
                    let _ = updates.send_blocking(Presentation {
                        notices: vec!["Harness failed. Check the session log.".into()],
                        ..Default::default()
                    });
                }
                let _ = finished.try_send(());
            })
            .expect("start harness thread");
        (
            Self {
                commands,
                wake,
                done,
            },
            snapshots,
        )
    }
    pub(crate) fn request(&self, request: Request) -> bool {
        if self.commands.send(request).is_err() {
            return false;
        }
        if let Some(wake) = self.wake.lock().unwrap().as_ref() {
            wake.wake();
        }
        true
    }
}
impl Drop for Runtime {
    fn drop(&mut self) {
        self.request(Request::Quit);
    }
}
#[derive(Resource)]
struct Bridge {
    receiver: Arc<Mutex<mpsc::Receiver<Request>>>,
    updates: async_channel::Sender<Presentation>,
    last: Option<Presentation>,
    notices: Vec<String>,
    next: Arc<Mutex<Option<SessionId>>>,
    session: String,
}
fn receive(mut bridge: ResMut<Bridge>, agents: MainAgentQuery, mut commands: Commands) {
    let requests: Vec<_> = bridge.receiver.lock().unwrap().try_iter().collect();
    for request in requests {
        match request {
            Request::Send(text) => {
                if let Some(agent) = main_agent(&agents) {
                    commands.trigger(Deliver::new(agent, text, DeliveryMode::Steer));
                } else {
                    bridge.notices.push("Agent is not ready; try again.".into());
                }
            }
            Request::Stop => {
                if let Some(agent) = main_agent(&agents) {
                    commands.trigger(StopTurn::new(agent));
                }
            }
            Request::Pick(entity, chosen) => {
                commands.trigger(Pick::person(entity, chosen));
            }
            Request::Switch(id) => {
                *bridge.next.lock().unwrap() = Some(id);
                commands.trigger(Exit(ExitReason::Quit));
            }
            Request::Quit => {
                *bridge.next.lock().unwrap() = None;
                commands.trigger(Exit(ExitReason::Quit));
            }
        }
    }
}
type Unsettled = (Without<Outcome>, Without<Settled>);
fn publish(
    mut bridge: ResMut<Bridge>,
    agents: MainAgentQuery,
    conversations: Query<(&Conversation, Option<&ActiveTurn>)>,
    partials: Query<(Entity, &Partial, &CallOf), Unsettled>,
    pickers: Query<(Entity, &Picker)>,
    asks: Query<(Entity, &Ask), Unsettled>,
    mut feedback: (
        MessageReader<Notice>,
        MessageReader<rig_harness::rig_ecs::inbox::Recalled>,
    ),
) {
    for notice in feedback.0.read() {
        bridge.notices.push(notice.text.clone());
    }
    for message in feedback.1.read() {
        bridge.notices.push(format!(
            "{}: {}",
            message.why.as_deref().unwrap_or("Message returned"),
            message.text
        ));
    }
    if bridge.notices.len() > 50 {
        let excess = bridge.notices.len() - 50;
        bridge.notices.drain(..excess);
    }
    let mut snapshot = Presentation {
        session: bridge.session.clone(),
        notices: bridge.notices.clone(),
        ..Default::default()
    };
    if let Some(agent) = main_agent(&agents)
        && let Ok((conversation, active)) = conversations.get(agent)
    {
        snapshot.ready = true;
        snapshot.busy = active.is_some();
        snapshot.rows = conversation
            .entries()
            .map(|entry| project(format!("{}:{:?}", bridge.session, entry.id), entry.message))
            .collect();
        for (entity, partial, owner) in &partials {
            if active.is_some_and(|turn| owner.0 == turn.turn()) {
                let mut body = partial.reasoning.clone();
                if !body.is_empty() {
                    body = format!("### Reasoning\n{body}\n\n");
                }
                body.push_str(&partial.text);
                for call in &partial.calls {
                    body.push_str(&format!("\n\nTool: {}", call.call.function.name));
                }
                snapshot.rows.push(Row {
                    id: format!("stream:{entity:?}"),
                    role: "Assistant".into(),
                    body,
                });
            }
        }
    }
    snapshot.question = pickers
        .iter()
        .min_by_key(|(id, _)| id.to_bits())
        .map(|(entity, picker)| Question {
            entity,
            title: picker.title.clone(),
            body: picker.body.clone(),
            choices: picker.items.iter().map(|item| item.label.clone()).collect(),
            free_text: picker.free_text,
            multiple: picker.multiple,
            secret: picker.secret,
        })
        .or_else(|| {
            asks.iter()
                .min_by_key(|(id, _)| id.to_bits())
                .map(|(entity, ask)| Question {
                    entity,
                    title: ask.title.clone(),
                    body: ask.body.clone(),
                    choices: ask
                        .choices
                        .iter()
                        .map(|choice| choice.label.clone())
                        .collect(),
                    free_text: ask.free_text,
                    multiple: ask.multiple,
                    secret: false,
                })
        });
    if bridge.last.as_ref() != Some(&snapshot) && bridge.updates.try_send(snapshot.clone()).is_ok()
    {
        bridge.last = Some(snapshot);
    }
}
fn guard_mutations(
    calls: Query<
        (Entity, &ToolRequest),
        (
            ReadyToStart,
            ToolCalls,
            Without<rig_basics::approval::Approved>,
        ),
    >,
    mut commands: Commands,
) {
    for (entity, request) in &calls {
        if request.call.function.name != "read" {
            commands
                .entity(entity)
                .queue(rig_basics::approval::NeedsApproval::add(
                    "wings",
                    format!(
                        "Run {} with {:?}?",
                        request.call.function.name, request.call.function.arguments
                    ),
                ));
        }
    }
}
fn project(id: String, message: &rig_harness::rig_core::completion::Message) -> Row {
    use rig_harness::rig_core::completion::Message;
    let (role, body) = match message {
        Message::System { content } => ("System", content.clone()),
        Message::User { content } => (
            "User / Tool",
            content
                .iter()
                .map(|part| {
                    part.as_text()
                        .map(str::to_owned)
                        .unwrap_or_else(|| json_block(part))
                })
                .collect::<Vec<_>>()
                .join("\n\n"),
        ),
        Message::Assistant(turn) => (
            "Assistant",
            turn.content
                .iter()
                .map(|part| {
                    part.as_text()
                        .map(str::to_owned)
                        .unwrap_or_else(|| json_block(part))
                })
                .collect::<Vec<_>>()
                .join("\n\n"),
        ),
    };
    Row {
        id,
        role: role.into(),
        body,
    }
}
fn json_block(value: &impl serde::Serialize) -> String {
    format!(
        "```json\n{}\n```",
        serde_json::to_string_pretty(value).unwrap_or_default()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn projects_native_messages_without_losing_tool_blocks() {
        use rig_harness::rig_core::completion::Message;
        let row = project("id".into(), &Message::user("hello"));
        assert_eq!(row.body, "hello");
        assert_eq!(row.id, "id");
        assert_eq!(
            project("x".into(), &Message::assistant("reply")).body,
            "reply"
        );
        let structured: Message = serde_json::from_value(serde_json::json!({
            "role": "assistant", "content": [{"type": "toolcall", "id": {"provider": "test-call"}, "function": {"name": "read", "arguments": {"path": "README.md"}}}]
        })).unwrap();
        let projected = project("tool".into(), &structured);
        assert!(projected.body.contains("README.md"));
        assert!(projected.body.contains("read"));
    }
    #[test]
    fn harness_starts_switches_and_exits_without_credentials() {
        let root = std::env::temp_dir().join(format!("wings-runtime-{}", std::process::id()));
        let (runtime, updates) = Runtime::start_in(Home::at(&root));
        fn ready(updates: &async_channel::Receiver<Presentation>) -> Presentation {
            let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
            loop {
                if let Ok(snapshot) = updates.try_recv()
                    && snapshot.ready
                {
                    return snapshot;
                }
                assert!(
                    std::time::Instant::now() < until,
                    "harness did not become ready"
                );
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
        let first = ready(&updates);
        // A slash command exercises delivery and notices without a provider request.
        assert!(runtime.request(Request::Send(
            "/model wings-test-missing-provider/missing".into()
        )));
        let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            if !ready(&updates).notices.is_empty() {
                break;
            }
            assert!(std::time::Instant::now() < until);
        }
        assert!(runtime.request(Request::Stop));
        let next = SessionId::generate();
        runtime.request(Request::Switch(next.clone()));
        let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            let snapshot = ready(&updates);
            if snapshot.session == next.as_str() {
                break;
            }
            assert!(std::time::Instant::now() < until);
        }
        assert_ne!(first.session, next.as_str());
        runtime.request(Request::Switch(first.session.parse().unwrap()));
        let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            if ready(&updates).session == first.session {
                break;
            }
            assert!(std::time::Instant::now() < until);
        }
        runtime.request(Request::Quit);
        let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while runtime.done.try_recv().is_err() {
            while updates.try_recv().is_ok() {}
            assert!(std::time::Instant::now() < until, "harness did not exit");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        std::fs::remove_dir_all(root).unwrap();
    }
}
