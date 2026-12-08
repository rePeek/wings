use std::sync::{Arc, Mutex, mpsc};

use bevy_ecs::system::SystemParam;
use rig_harness::harness_protocol::{Home, SessionId};
use rig_harness::prelude::*;

use super::projection::{blocks, status_text};
use super::protocol::{
    AgentRow, Presentation, Question, QuestionId, Request, Row, RowKind, ToolCall,
};

pub struct GuiBridgePlugin {
    receiver: Arc<Mutex<mpsc::Receiver<Request>>>,
    updates: async_channel::Sender<Presentation>,
    next: Arc<Mutex<Option<SessionId>>>,
    session: String,
    home: Home,
}

impl GuiBridgePlugin {
    pub fn new(
        receiver: Arc<Mutex<mpsc::Receiver<Request>>>,
        updates: async_channel::Sender<Presentation>,
        next: Arc<Mutex<Option<SessionId>>>,
        session: impl Into<String>,
        home: Home,
    ) -> Self {
        Self {
            receiver,
            updates,
            next,
            session: session.into(),
            home,
        }
    }
}

impl Plugin for GuiBridgePlugin {
    fn build(&self, app: &mut App) {
        app.insert_resource(Bridge {
            receiver: self.receiver.clone(),
            updates: self.updates.clone(),
            last: None,
            notices: Vec::new(),
            next: self.next.clone(),
            session: self.session.clone(),
            home: self.home.clone(),
        })
        .add_systems(PreUpdate, receive)
        .add_systems(PostUpdate, publish);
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
                commands.trigger(Pick::person(Entity::from_bits(id.0), chosen));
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
            id: QuestionId(entity.to_bits()),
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
                    id: QuestionId(entity.to_bits()),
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
