use bevy_ecs::system::SystemParam;
use rig_harness::harness_protocol::SessionId;
use rig_harness::prelude::*;
use rig_harness::rig_core::message::{
    AssistantContent, Message, ToolCall as RigCall, ToolResult, ToolResultContent, UserContent,
};
use rig_harness::rig_ecs::{
    agent::{ActiveTurn, AgentId, CallOf, Conversation, Notice, Partial, SpawnedBy, StopTurn},
    inbox::{Deliver, DeliveryMode},
    tasks::Wake,
};
use std::sync::{Arc, Mutex, mpsc};

#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    Send(String),
    Stop,
    Pick(QuestionId, Option<Choice>),
    Show(String),
    Switch(String),
    New,
    Quit,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct QuestionId(pub u64);
impl QuestionId {
    fn of(entity: Entity) -> Self {
        Self(entity.to_bits())
    }
    fn entity(self) -> Entity {
        Entity::from_bits(self.0)
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    pub items: Vec<usize>,
    pub text: Option<String>,
}
#[derive(Clone, Debug, PartialEq)]
pub struct AgentRow {
    pub id: String,
    pub name: String,
    pub status: String,
    pub busy: bool,
    pub depth: usize,
    pub model: Option<String>,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub id: String,
    pub kind: RowKind,
    pub text: String,
}
#[derive(Clone, Debug, PartialEq)]
pub enum RowKind {
    User,
    From(String),
    Answer,
    Reasoning,
    Tool(ToolCall),
    Data,
    Stopped { replied: bool },
}
#[derive(Clone, Debug, PartialEq)]
pub struct ToolCall {
    pub name: String,
    pub arguments: String,
    pub result: Option<String>,
    pub failed: bool,
}
impl RowKind {
    pub fn label(&self) -> String {
        match self {
            Self::User => "You".into(),
            Self::From(from) => from.clone(),
            Self::Answer => "Assistant".into(),
            Self::Reasoning => "Thinking".into(),
            Self::Tool(tool) if tool.failed => format!("Tool · {} · failed", tool.name),
            Self::Tool(tool) => format!("Tool · {}", tool.name),
            Self::Data => "Content".into(),
            Self::Stopped { replied: true } => "Stopped".into(),
            Self::Stopped { replied: false } => "Stopped before replying".into(),
        }
    }
    pub fn is_foldable(&self) -> bool {
        matches!(self, Self::Reasoning | Self::Tool(_))
    }
    pub fn starts_open(&self) -> bool {
        match self {
            Self::Tool(tool) => tool.result.is_some() && !tool.is_long(),
            _ => false,
        }
    }
}
impl ToolCall {
    pub fn is_long(&self) -> bool {
        let lines = self.arguments.lines().count()
            + self
                .result
                .as_deref()
                .map_or(0, |text| text.lines().count());
        lines > LONG_LINES
    }
}
pub const LONG_LINES: usize = 8;
#[derive(Clone, Debug, PartialEq)]
pub struct Question {
    pub id: QuestionId,
    pub title: String,
    pub body: String,
    pub choices: Vec<String>,
    pub free_text: bool,
    pub multiple: bool,
    pub secret: bool,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Presentation {
    pub agents: Vec<AgentRow>,
    pub shown: Option<String>,
    pub rows: Vec<Row>,
    pub busy: bool,
    pub model: Option<String>,
    pub activity: String,
    pub ready: bool,
    pub session: String,
    pub notices: Vec<String>,
    pub question: Option<Question>,
}
pub struct Runtime {
    commands: mpsc::Sender<Request>,
    wake: Arc<Mutex<Option<Wake>>>,
    pub done: async_channel::Receiver<()>,
}
impl Runtime {
    pub fn start() -> (Self, async_channel::Receiver<Presentation>) {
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
                            crate::models::ProvidersPlugin,
                            rig_basics::activity::ActivityPlugin,
                        ));
                        app.world_mut().spawn(Answerer::default());
                        app.insert_resource(Bridge {
                            receiver: receiver.clone(),
                            updates: updates.clone(),
                            last: None,
                            notices: Vec::new(),
                            next: next.clone(),
                            session: session.to_string(),
                            home: home.clone(),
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
    pub fn request(&self, request: Request) -> bool {
        send(&self.commands, &self.wake, request)
    }
    pub fn endpoint(&self, updates: async_channel::Receiver<Presentation>) -> Endpoint {
        let commands = self.commands.clone();
        let wake = self.wake.clone();
        Endpoint::new(updates, self.done.clone(), move |request| {
            send(&commands, &wake, request)
        })
    }
}
fn send(
    commands: &mpsc::Sender<Request>,
    wake: &Arc<Mutex<Option<Wake>>>,
    request: Request,
) -> bool {
    if commands.send(request).is_err() {
        return false;
    }
    if let Some(wake) = wake.lock().unwrap().as_ref() {
        wake.wake();
    }
    true
}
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
    home: Home,
}
fn receive(
    mut bridge: ResMut<Bridge>,
    agents: MainAgentQuery,
    ids: Query<(Entity, &AgentId)>,
    mut shown: ResMut<ShownAgent>,
    mut commands: Commands,
) {
    let requests: Vec<_> = bridge.receiver.lock().unwrap().try_iter().collect();
    let target = shown.0.or_else(|| main_agent(&agents));
    for request in requests {
        match request {
            Request::Send(text) => {
                if let Some(agent) = target {
                    commands.trigger(Deliver::new(agent, text, DeliveryMode::Steer));
                } else {
                    bridge.notices.push("Agent is not ready; try again.".into());
                }
            }
            Request::Stop => {
                if let Some(agent) = target {
                    commands.trigger(StopTurn::new(agent));
                }
            }
            Request::Pick(id, chosen) => {
                let chosen = chosen.map(|choice| Chosen {
                    items: choice.items,
                    text: choice.text,
                });
                commands.trigger(Pick::person(id.entity(), chosen));
            }
            Request::Show(id) => {
                if let Some((entity, _)) = ids.iter().find(|(_, agent)| agent.0 == id) {
                    shown.set_if_neq(ShownAgent(Some(entity)));
                }
            }
            Request::Switch(text) => {
                let Ok(id) = text.trim().parse::<SessionId>() else {
                    bridge.notices.push("Session ID is not valid.".into());
                    continue;
                };
                let exists = bridge.home.session(&id).path().is_dir();
                if !exists {
                    bridge.notices.push("Session not found in RIG_HOME.".into());
                    continue;
                }
                *bridge.next.lock().unwrap() = Some(id);
                commands.trigger(Exit(ExitReason::Quit));
            }
            Request::New => {
                *bridge.next.lock().unwrap() = Some(SessionId::generate());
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
type AgentList<'w, 's> = Query<
    'w,
    's,
    (
        Entity,
        &'static bevy_ecs::name::Name,
        &'static AgentId,
        &'static rig_basics::activity::Activity,
        Option<&'static rig_harness::rig_ecs::model::ModelChoice>,
        Has<SpawnedBy>,
    ),
>;
type AgentState<'w, 's> = Query<
    'w,
    's,
    (
        &'static Conversation,
        Option<&'static ActiveTurn>,
        Option<&'static rig_harness::rig_ecs::model::ModelChoice>,
        Option<&'static rig_basics::activity::Activity>,
    ),
>;
#[derive(SystemParam)]
struct Projection<'w, 's> {
    agents: AgentList<'w, 's>,
    parents: Query<'w, 's, &'static SpawnedBy>,
    conversations: AgentState<'w, 's>,
    partials: Query<'w, 's, (Entity, &'static Partial, &'static CallOf), Unsettled>,
    pickers: Query<'w, 's, (Entity, &'static Picker)>,
    asks: Query<'w, 's, (Entity, &'static Ask), Unsettled>,
}
fn publish(
    mut bridge: ResMut<Bridge>,
    agents: MainAgentQuery,
    shown_agent: Res<ShownAgent>,
    shown: Projection,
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
    let main = main_agent(&agents);
    let target = shown_agent.0.or(main);
    let mut list: Vec<(bool, AgentRow)> = shown
        .agents
        .iter()
        .map(|(entity, name, id, activity, model, spawned)| {
            (
                Some(entity) == main,
                AgentRow {
                    id: id.0.clone(),
                    name: name.as_str().to_owned(),
                    status: status_text(activity),
                    busy: activity.is_busy(),
                    depth: if spawned {
                        shown.parents.iter_ancestors(entity).count()
                    } else {
                        0
                    },
                    model: model.map(|model| model.0.clone()),
                },
            )
        })
        .collect();
    list.sort_by_key(|(is_main, agent)| (!is_main, agent.depth, agent.id.clone()));
    snapshot.agents = list.into_iter().map(|(_, agent)| agent).collect();
    snapshot.shown = target
        .and_then(|entity| shown.agents.get(entity).ok())
        .map(|(_, _, id, ..)| id.0.clone());
    if let Some(agent) = target
        && let Ok((conversation, active, model, activity)) = shown.conversations.get(agent)
    {
        snapshot.ready = true;
        snapshot.busy = active.is_some();
        snapshot.model = model.map(|model| model.0.clone());
        snapshot.activity = activity.map(status_text).unwrap_or_default();
        snapshot.rows = blocks(&bridge.session, conversation);
        for (entity, partial, owner) in &shown.partials {
            if !active.is_some_and(|turn| owner.0 == turn.turn()) {
                continue;
            }
            if !partial.reasoning.is_empty() {
                snapshot.rows.push(Row {
                    id: format!("stream:{entity:?}:reasoning"),
                    kind: RowKind::Reasoning,
                    text: partial.reasoning.clone(),
                });
            }
            if !partial.text.is_empty() {
                snapshot.rows.push(Row {
                    id: format!("stream:{entity:?}:text"),
                    kind: RowKind::Answer,
                    text: partial.text.clone(),
                });
            }
            for (ix, call) in partial.calls.iter().enumerate() {
                snapshot.rows.push(Row {
                    id: format!("stream:{entity:?}:call:{ix}"),
                    kind: RowKind::Tool(ToolCall {
                        name: call.call.function.name.as_str().to_owned(),
                        arguments: serde_json::to_string_pretty(&call.call.function.arguments)
                            .unwrap_or_default(),
                        result: None,
                        failed: false,
                    }),
                    text: String::new(),
                });
            }
        }
    }
    snapshot.question = shown
        .pickers
        .iter()
        .min_by_key(|(id, _)| id.to_bits())
        .map(|(entity, picker)| Question {
            id: QuestionId::of(entity),
            title: picker.title.clone(),
            body: picker.body.clone(),
            choices: picker.items.iter().map(|item| item.label.clone()).collect(),
            free_text: picker.free_text,
            multiple: picker.multiple,
            secret: picker.secret,
        })
        .or_else(|| {
            shown
                .asks
                .iter()
                .min_by_key(|(id, _)| id.to_bits())
                .map(|(entity, ask)| Question {
                    id: QuestionId::of(entity),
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
fn status_text(activity: &rig_basics::activity::Activity) -> String {
    use rig_basics::activity::ActivityStatus;
    match &activity.status {
        ActivityStatus::RunningTools if !activity.tools.is_empty() => {
            let names: Vec<_> = activity
                .tools
                .iter()
                .map(|tool| format!("`{}`", tool.name))
                .collect();
            format!("running {}", names.join(", "))
        }
        status => status.to_string(),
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
fn blocks(session: &str, conversation: &Conversation) -> Vec<Row> {
    use rig_harness::rig_core::conversation::TurnEnd;
    let messages = conversation.messages();
    let stops: std::collections::HashSet<_> = conversation
        .turns()
        .filter_map(|(_, record)| match record.end {
            Some(TurnEnd::Stopped { at, .. }) => at,
            _ => None,
        })
        .collect();
    let mut rows = Vec::new();
    for entry in conversation.entries() {
        let index = entry.index;
        let id = |part: &str| format!("{session}:{:?}:{part}", entry.id);
        match entry.message {
            Message::System { .. } => {}
            Message::User { .. } if entry.is_stop_marker() => {}
            Message::User { content } => {
                for (item, part) in content.iter().enumerate() {
                    match part {
                        UserContent::Text(text) => rows.push(Row {
                            id: id(&format!("text:{item}")),
                            kind: match entry.author {
                                Some(author) => RowKind::From(author.label()),
                                None => RowKind::User,
                            },
                            text: text.text.clone(),
                        }),
                        UserContent::ToolResult(_) => {}
                        other => rows.push(Row {
                            id: id(&format!("data:{item}")),
                            kind: RowKind::Data,
                            text: json_block(other),
                        }),
                    }
                }
            }
            Message::Assistant(reply) => {
                for (item, part) in reply.content.iter().enumerate() {
                    let id = id(&format!("item:{item}"));
                    match part {
                        AssistantContent::Text(text) => rows.push(Row {
                            id,
                            kind: RowKind::Answer,
                            text: text.text.clone(),
                        }),
                        AssistantContent::Reasoning(reasoning) if !reasoning.text.is_empty() => {
                            rows.push(Row {
                                id,
                                kind: RowKind::Reasoning,
                                text: reasoning.text.clone(),
                            });
                        }
                        AssistantContent::ToolCall(call) => {
                            let result = messages
                                .get(index + 1)
                                .and_then(|next| result_of(next, &call.id));
                            rows.push(Row {
                                id,
                                kind: RowKind::Tool(tool_call(call, result)),
                                text: String::new(),
                            });
                        }
                        other => rows.push(Row {
                            id,
                            kind: RowKind::Data,
                            text: json_block(other),
                        }),
                    }
                }
            }
        }
        if stops.contains(&entry.id) {
            rows.push(Row {
                id: id("stopped"),
                kind: RowKind::Stopped {
                    replied: matches!(entry.message, Message::Assistant(_)),
                },
                text: String::new(),
            });
        }
    }
    rows
}
fn result_of<'a>(
    message: &'a Message,
    id: &rig_harness::rig_core::message::CallId,
) -> Option<&'a ToolResult> {
    let Message::User { content } = message else {
        return None;
    };
    content.iter().find_map(|part| match part {
        UserContent::ToolResult(result) if &result.call == id => Some(result),
        _ => None,
    })
}
fn tool_call(call: &RigCall, result: Option<&ToolResult>) -> ToolCall {
    ToolCall {
        name: call.function.name.as_str().to_owned(),
        arguments: serde_json::to_string_pretty(&call.function.arguments).unwrap_or_default(),
        result: result.map(result_text),
        failed: result.is_some_and(|result| result.is_error),
    }
}
fn result_text(result: &ToolResult) -> String {
    result
        .content
        .iter()
        .map(|content| match content {
            ToolResultContent::Text(text) => text.text.clone(),
            ToolResultContent::Json { value } => {
                serde_json::to_string_pretty(value).unwrap_or_default()
            }
            ToolResultContent::Image(_) => "[image]".to_owned(),
        })
        .collect::<Vec<_>>()
        .join("\n")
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
    use rig_harness::rig_core::conversation::Conversation as Thread;
    use rig_harness::rig_core::message::{
        AssistantMessage, Reasoning, Text, ToolFunction, ToolName,
    };
    fn conversation() -> Conversation {
        let name = ToolName::new("read").unwrap();
        let call = RigCall::from_wire(
            "c1",
            ToolFunction::new(name.clone(), serde_json::json!({"path": "README.md"})),
        );
        Conversation::from(Thread::from_messages([
            Message::user("hello"),
            Message::Assistant(AssistantMessage::new(vec![
                AssistantContent::Reasoning(Reasoning {
                    text: "look first".into(),
                    ..Default::default()
                }),
                AssistantContent::ToolCall(call.clone()),
                AssistantContent::Text(Text::new("reading it")),
            ])),
            Message::User {
                content: vec![UserContent::ToolResult(ToolResult {
                    call: call.id.clone(),
                    name,
                    content: vec![ToolResultContent::Text(Text::new("file body"))],
                    is_error: false,
                })],
            },
        ]))
    }
    #[test]
    fn projects_parts_as_typed_blocks() {
        let rows = blocks("s", &conversation());
        let kinds: Vec<_> = rows.iter().map(|row| &row.kind).collect();
        assert!(matches!(kinds[0], RowKind::User));
        assert_eq!(rows[0].text, "hello");
        assert!(matches!(kinds[1], RowKind::Reasoning));
        assert_eq!(rows[1].text, "look first");
        assert!(matches!(kinds[2], RowKind::Tool(_)));
        assert!(matches!(kinds[3], RowKind::Answer));
        assert_eq!(rows[3].text, "reading it");
        assert_eq!(rows.len(), 4, "the tool result stays with its call");
        let RowKind::Tool(tool) = &rows[2].kind else {
            unreachable!()
        };
        assert_eq!(tool.name, "read");
        assert!(tool.arguments.contains("README.md"));
        assert_eq!(tool.result.as_deref(), Some("file body"));
        assert!(!tool.failed);
        assert_ne!(rows[1].id, rows[2].id);
        assert!(rows[2].id.starts_with("s:"));
    }
    #[test]
    fn folds_a_short_answered_tool_call_and_keeps_reasoning_folded() {
        let rows = blocks("s", &conversation());
        let RowKind::Tool(tool) = &rows[2].kind else {
            unreachable!()
        };
        assert!(!tool.is_long());
        assert!(rows[2].kind.starts_open());
        assert!(rows[2].kind.is_foldable());
        assert!(rows[1].kind.is_foldable());
        assert!(!rows[1].kind.starts_open());
        assert!(!rows[0].kind.is_foldable());
    }
    #[test]
    fn skips_a_system_prompt_the_user_does_not_read() {
        let conversation = Conversation::from(Thread::from_messages([
            Message::system("system prompt"),
            Message::user("hello"),
        ]));
        let rows = blocks("s", &conversation);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].text, "hello");
    }
    #[test]
    fn marks_where_a_stop_cut_a_turn_off() {
        use rig_harness::rig_core::conversation::TurnEnd;
        let mut thread =
            Thread::from_messages([Message::user("hello"), Message::assistant("cut short")]);
        let at = thread.id(1).unwrap();
        thread.open_turn();
        assert!(thread.end_turn(TurnEnd::Stopped {
            by: None,
            at: Some(at),
            calls: Vec::new(),
        }));
        let rows = blocks("s", &Conversation::from(thread));
        assert_eq!(rows.len(), 3);
        assert!(matches!(
            rows.last().map(|row| &row.kind),
            Some(RowKind::Stopped { replied: true })
        ));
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
        fn until_ready(
            updates: &async_channel::Receiver<Presentation>,
            done: impl Fn(&Presentation) -> bool,
        ) -> Presentation {
            let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
            loop {
                let snapshot = ready(updates);
                if done(&snapshot) {
                    return snapshot;
                }
                assert!(std::time::Instant::now() < until, "condition not reached");
            }
        }
        let first = ready(&updates);
        assert_eq!(first.agents.len(), 1, "the session has one agent");
        assert_eq!(first.agents[0].name, "agent");
        assert_eq!(first.shown.as_deref(), Some(first.agents[0].id.as_str()));
        assert!(runtime.request(Request::Show(first.agents[0].id.clone())));
        assert!(runtime.request(Request::Show("no such agent".into())));
        assert!(runtime.request(Request::Send(
            "/model wings-test-missing-provider/missing".into()
        )));
        until_ready(&updates, |snapshot| !snapshot.notices.is_empty());
        assert!(runtime.request(Request::Stop));
        assert!(runtime.request(Request::New));
        let fresh = until_ready(&updates, |snapshot| snapshot.session != first.session).session;
        assert_ne!(fresh, first.session);
        assert!(runtime.request(Request::Switch("not a session".into())));
        until_ready(&updates, |snapshot| {
            snapshot
                .notices
                .iter()
                .any(|notice| notice == "Session ID is not valid.")
        });
        assert!(runtime.request(Request::Switch(fresh.clone())));
        until_ready(&updates, |snapshot| snapshot.session == fresh);
        runtime.request(Request::Quit);
        let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while runtime.done.try_recv().is_err() {
            while updates.try_recv().is_ok() {}
            assert!(std::time::Instant::now() < until, "harness did not exit");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        std::fs::remove_dir_all(root).ok();
    }
}
