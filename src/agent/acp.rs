//! Agent communication: the ACP connection, its Goose launch configuration, and
//! Goose's provider extension methods.
//!
//! This is the only module that holds an ACP `ConnectionTo<Agent>`. Upper layers
//! receive a cloneable [`Backend`] handle and typed [`BackendEvent`]s, so they
//! never see the command channel, the connection, or any `_goose/unstable/*`
//! method name.

use agent_client_protocol::schema::{ProtocolVersion, v1::*};
use agent_client_protocol::{
    AcpAgent, AcpAgentConfig, Agent, BoxFuture, Client, ConnectionTo, JsonRpcRequest,
    JsonRpcResponse, UntypedMessage,
};
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

// ---------------------------------------------------------------------------
// Provider catalog types, shared with Goose's extension methods.
// ---------------------------------------------------------------------------

/// One provider as Goose reports it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct Provider {
    #[serde(rename = "providerId")]
    pub(crate) id: String,
    #[serde(rename = "providerName")]
    pub(crate) name: String,
    pub(crate) description: String,
    pub(crate) configured: bool,
    pub(crate) acp: bool,
    pub(crate) visible_in_setup: bool,
    pub(crate) deprecated: bool,
    pub(crate) models: Vec<ProviderModel>,
    pub(crate) default_model: String,
    pub(crate) config_keys: Vec<ConfigKey>,
}

/// A configuration field a provider needs, such as an API key.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct ConfigKey {
    pub(crate) name: String,
    pub(crate) label: String,
    pub(crate) secret: bool,
    pub(crate) required: bool,
    pub(crate) oauth_flow: bool,
    pub(crate) device_code_flow: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ProviderModel {
    pub(crate) id: String,
}

/// Goose owns and persists these defaults; Wings only displays its response.
#[derive(
    Clone,
    Debug,
    Default,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    agent_client_protocol::JsonRpcResponse,
)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Defaults {
    pub(crate) provider_id: Option<String>,
    pub(crate) model_id: Option<String>,
}

/// A sign-in code Goose asks the person to enter on another device.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub(crate) struct DeviceCode {
    #[serde(rename = "providerId")]
    pub(crate) provider: String,
    #[serde(rename = "userCode")]
    pub(crate) code: String,
    #[serde(rename = "verificationUri")]
    pub(crate) uri: String,
}

/// A provider request the window sends to the agent thread.
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum ProviderAction {
    List,
    Save {
        provider: String,
        fields: Vec<(String, String)>,
    },
    SignIn {
        provider: String,
    },
    Remove {
        provider: String,
    },
    SetDefault {
        provider: String,
        model: Option<String>,
    },
}

impl std::fmt::Debug for ProviderAction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Save { provider, .. } => f
                .debug_struct("Save")
                .field("provider", provider)
                .field("fields", &"[REDACTED]")
                .finish(),
            Self::List => f.write_str("List"),
            Self::SignIn { provider } => f.debug_tuple("SignIn").field(provider).finish(),
            Self::Remove { provider } => f.debug_tuple("Remove").field(provider).finish(),
            Self::SetDefault { provider, model } => f
                .debug_tuple("SetDefault")
                .field(provider)
                .field(model)
                .finish(),
        }
    }
}

#[derive(Debug)]
pub(crate) struct ProviderSetup {
    pub(crate) providers: Vec<Provider>,
    pub(crate) defaults: Defaults,
}

pub(crate) type ProviderResult = Result<ProviderSetup, String>;
pub(crate) type BackendResult<T> = Result<T, String>;

// ---------------------------------------------------------------------------
// Backend handle and events.
// ---------------------------------------------------------------------------

/// Identifies one create request, so a late answer cannot be mistaken for another.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct RequestId(u64);

impl RequestId {
    pub(crate) fn new(value: u64) -> Self {
        Self(value)
    }
}

/// Identifies one permission request, so a stale dialog cannot answer a newer one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct PermissionId(u64);

impl PermissionId {
    #[cfg(test)]
    pub(crate) fn new(value: u64) -> Self {
        Self(value)
    }

    fn next() -> Self {
        static IDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        Self(IDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1)
    }
}

/// Identifies one prompt turn. Turns are numbered per connection, not per session:
/// a session entity can be reused or rebuilt, and a turn id must never repeat.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct TurnId(u64);

impl TurnId {
    #[cfg(test)]
    pub(crate) fn from_after(turn: Self) -> Self {
        Self(turn.0 + 1000)
    }

    pub(crate) fn next() -> Self {
        static TURNS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        Self(TURNS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1)
    }
}

/// What the connection itself reported.
pub(crate) enum ConnectionEvent {
    /// The agent process is gone. Sessions keep their transcript but cannot answer.
    Disconnected,
    /// The connection could not be established, or a command never left the process.
    Failed(String),
}

/// What happened to a session or to one of its turns.
pub(crate) enum SessionEvent {
    /// `session/new` succeeded; `request` is the create request that asked for it.
    Created {
        request: RequestId,
        id: SessionId,
        options: Vec<SessionConfigOption>,
    },
    /// `session/load` succeeded and the history has been streamed.
    Loaded {
        request: RequestId,
        id: SessionId,
        /// Options the agent reports up front, before any update arrives.
        options: Vec<SessionConfigOption>,
    },
    /// Streamed content. Boxed: one notification is far larger than the other
    /// variants and every event crosses a channel.
    Update(Box<SessionNotification>),
    /// One prompt turn finished; `turn` says which one.
    Finished {
        turn: TurnId,
        id: SessionId,
        result: Result<PromptResponse, Error>,
    },
    CreateFailed {
        request: RequestId,
        message: String,
    },
    LoadFailed {
        request: RequestId,
        id: SessionId,
        message: String,
    },
    /// A listing failed. It says nothing about the connection.
    ListFailed {
        request: RequestId,
        message: String,
    },
    /// The agent reported its configuration options (model, thinking effort, …).
    ConfigOptions {
        id: SessionId,
        options: Vec<SessionConfigOption>,
    },
    /// A configuration change was rejected; the options on screen stay as before.
    ConfigFailed {
        id: SessionId,
        message: String,
    },
    Listed {
        request: RequestId,
        sessions: Vec<SessionInfo>,
    },
}

/// What a provider flow reported.
pub(crate) enum ProviderEvent {
    /// Goose's provider sign-in code arrives as an extension notification.
    DeviceCode(DeviceCode),
}

/// Everything the agent thread reports, grouped by who acts on it.
/// Boxed: a session event is far larger than a connection event, and every
/// event crosses a channel.
/// A permission request is the largest payload here, so it is boxed: every event
/// crosses a channel and the others are much smaller.
pub(crate) enum BackendEvent {
    Connection(ConnectionEvent),
    Session(SessionEvent),
    Provider(ProviderEvent),
    Permission(Box<PendingPermission>),
}

#[derive(Debug)]
pub(crate) enum Command {
    New {
        request: RequestId,
        working_dir: std::path::PathBuf,
        /// Goose picks the session's provider from this before it starts it.
        provider: Option<String>,
    },
    List {
        request: RequestId,
    },
    Load {
        request: RequestId,
        id: String,
        working_dir: std::path::PathBuf,
    },
    Prompt {
        turn: TurnId,
        session: String,
        content: Vec<ContentBlock>,
    },
    SetConfigOption {
        session: String,
        config_id: String,
        value: SessionConfigOptionValue,
    },
    Cancel(String),
    Providers(ProviderRequest),
    Disconnect,
}

#[derive(Debug)]
pub(crate) struct ProviderRequest {
    pub(crate) action: ProviderAction,
    pub(crate) reply: async_channel::Sender<ProviderResult>,
}

/// Commands are compared in tests.
impl PartialEq for Command {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::New {
                    request: a,
                    working_dir: aw,
                    provider: ap,
                },
                Self::New {
                    request: b,
                    working_dir: bw,
                    provider: bp,
                },
            ) => a == b && aw == bw && ap == bp,
            (Self::List { request: a }, Self::List { request: b }) => a == b,
            (
                Self::Load {
                    request: ar,
                    id: a,
                    working_dir: aw,
                },
                Self::Load {
                    request: br,
                    id: b,
                    working_dir: bw,
                },
            ) => ar == br && a == b && aw == bw,
            (
                Self::Prompt {
                    turn: at,
                    session: a,
                    content: b,
                },
                Self::Prompt {
                    turn: bt,
                    session: c,
                    content: d,
                },
            ) => at == bt && a == c && b == d,
            (
                Self::SetConfigOption {
                    session: a,
                    config_id: ac,
                    value: av,
                },
                Self::SetConfigOption {
                    session: b,
                    config_id: bc,
                    value: bv,
                },
            ) => a == b && ac == bc && av == bv,
            (Self::Cancel(a), Self::Cancel(b)) => a == b,
            (Self::Disconnect, Self::Disconnect) => true,
            _ => false,
        }
    }
}

/// Cloneable handle to one agent connection. Cloning never spawns another process.
#[derive(Clone)]
pub(crate) struct Backend {
    commands: async_channel::Sender<Command>,
}

/// The single consumer side of the backend; owned by the agent client.
pub(crate) struct BackendEvents {
    pub(crate) events: async_channel::Receiver<BackendEvent>,
    pub(crate) closed: async_channel::Receiver<()>,
}

impl Backend {
    pub(crate) fn start() -> (Backend, BackendEvents) {
        let (commands, rx) = async_channel::unbounded();
        let (tx, events) = async_channel::unbounded();
        let (closed_tx, closed) = async_channel::bounded(1);
        std::thread::Builder::new()
            .name("wings-acp".into())
            .spawn(move || {
                let runtime = tokio::runtime::Runtime::new().expect("create Tokio runtime");
                runtime.block_on(run(rx, tx));
                // Never hang the window on a lingering task or child process.
                runtime.shutdown_timeout(std::time::Duration::from_secs(2));
                closed_tx.close();
            })
            .expect("start ACP thread");
        (Backend { commands }, BackendEvents { events, closed })
    }

    pub(crate) fn new_session(
        &self,
        request: RequestId,
        working_dir: std::path::PathBuf,
        provider: Option<String>,
    ) -> BackendResult<()> {
        self.commands
            .send_blocking(Command::New {
                request,
                working_dir,
                provider,
            })
            .map_err(|_| "Goose is not running".to_owned())
    }

    pub(crate) fn load_session(
        &self,
        request: RequestId,
        id: SessionId,
        working_dir: std::path::PathBuf,
    ) -> BackendResult<()> {
        self.commands
            .send_blocking(Command::Load {
                request,
                id: id.to_string(),
                working_dir,
            })
            .map_err(|_| "Goose is not running".to_owned())
    }

    pub(crate) fn list_sessions(&self, request: RequestId) -> BackendResult<()> {
        self.commands
            .send_blocking(Command::List { request })
            .map_err(|_| "Goose is not running".to_owned())
    }

    pub(crate) fn prompt(
        &self,
        id: SessionId,
        turn: TurnId,
        content: Vec<ContentBlock>,
    ) -> BackendResult<()> {
        self.commands
            .send_blocking(Command::Prompt {
                turn,
                session: id.to_string(),
                content,
            })
            .map_err(|_| "Goose is not running".to_owned())
    }

    pub(crate) fn set_config_option(
        &self,
        id: SessionId,
        config_id: String,
        value: SessionConfigOptionValue,
    ) -> BackendResult<()> {
        self.commands
            .send_blocking(Command::SetConfigOption {
                session: id.to_string(),
                config_id,
                value,
            })
            .map_err(|_| "Goose is not running".to_owned())
    }

    pub(crate) fn cancel(&self, id: SessionId) -> BackendResult<()> {
        self.commands
            .send_blocking(Command::Cancel(id.to_string()))
            .map_err(|_| "Goose is not running".to_owned())
    }

    pub(crate) async fn providers(&self, action: ProviderAction) -> BackendResult<ProviderSetup> {
        let (reply, response) = async_channel::bounded(1);
        if self
            .commands
            .send(Command::Providers(ProviderRequest { action, reply }))
            .await
            .is_err()
        {
            return Err("Goose is not running".to_owned());
        }
        response
            .recv()
            .await
            .map_err(|_| "Goose closed the connection before answering".to_owned())?
    }

    pub(crate) fn shutdown(&self) -> BackendResult<()> {
        self.commands
            .send_blocking(Command::Disconnect)
            .map_err(|_| "Goose is not running".to_owned())
    }

    #[cfg(test)]
    pub(crate) fn from_sender(commands: async_channel::Sender<Command>) -> Self {
        Self { commands }
    }
}

// ---------------------------------------------------------------------------
// Goose: launch configuration and extension methods.
// ---------------------------------------------------------------------------

/// Goose's provider sign-in code arrives as this extension notification.
const DEVICE_CODE_METHOD: &str = "_goose/unstable/providers/authentication/device-code";

/// Goose requires an absolute root; never fall back to the user's global config.
fn agent_config() -> AcpAgentConfig {
    let root = std::env::var_os("WINGS_GOOSE_ROOT")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            let legacy = std::env::current_dir()
                .ok()
                .map(|dir| dir.join(".wings/goose"));
            crate::config::goose_root(legacy, crate::config::data_dir().join("goose"))
        });
    AcpAgentConfig::new("goose")
        .arg("acp")
        .env("GOOSE_PATH_ROOT", root.to_string_lossy().into_owned())
        .env("GOOSE_DISABLE_KEYRING", "1")
}

/// Goose's extension notifications are declared through ACP client meta.
fn client_meta() -> Meta {
    let mut meta = Meta::new();
    meta.insert(
        "goose".into(),
        serde_json::json!({"customNotifications": true}),
    );
    meta
}

/// The provider for a new session travels in ACP's `_meta`, which is where Goose
/// reads it: without one the session runs on whatever Goose was configured with.
fn session_meta(provider: Option<&str>) -> Option<Meta> {
    let provider = provider?;
    let mut meta = Meta::new();
    meta.insert(
        "provider".to_owned(),
        serde_json::Value::String(provider.to_owned()),
    );
    Some(meta)
}

fn apply_providers(
    connection: &ConnectionTo<Agent>,
    action: ProviderAction,
) -> BoxFuture<'_, ProviderResult> {
    Box::pin(apply(connection, action))
}

/// Runs one action and answers with the refreshed provider list, so the window
/// never has to reconcile incremental updates.
async fn apply(connection: &ConnectionTo<Agent>, action: ProviderAction) -> ProviderResult {
    match action {
        ProviderAction::List => {}
        ProviderAction::Save { provider, fields } => {
            let fields = fields
                .into_iter()
                .map(|(key, value)| ProviderConfigFieldUpdate { key, value })
                .collect();
            let request = ProviderConfigSaveRequest {
                provider_id: provider,
                fields,
            };
            connection
                .send_request(request)
                .block_task()
                .await
                .map_err(|error| error.to_string())?;
        }
        ProviderAction::SignIn { provider } => {
            let request = ProviderConfigAuthenticateRequest {
                provider_id: provider,
            };
            connection
                .send_request(request)
                .block_task()
                .await
                .map_err(|error| error.to_string())?;
        }
        ProviderAction::Remove { provider } => {
            let request = ProviderConfigDeleteRequest {
                provider_id: provider,
            };
            connection
                .send_request(request)
                .block_task()
                .await
                .map_err(|error| error.to_string())?;
        }
        ProviderAction::SetDefault { provider, model } => {
            connection
                .send_request(DefaultsSaveRequest {
                    provider_id: provider,
                    model_id: model,
                })
                .block_task()
                .await
                .map_err(|error| error.to_string())?;
        }
    }

    let response = connection
        .send_request(ListProvidersRequest::default())
        .block_task()
        .await
        .map_err(|error| error.to_string())?;
    let defaults = connection
        .send_request(DefaultsReadRequest {})
        .block_task()
        .await
        .map_err(|error| error.to_string())?;
    Ok(ProviderSetup {
        providers: response.entries,
        defaults,
    })
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonRpcRequest)]
#[request(method = "_goose/unstable/providers/list", response = ListProvidersResponse)]
#[serde(rename_all = "camelCase")]
struct ListProvidersRequest {
    #[serde(default)]
    provider_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonRpcResponse)]
struct ListProvidersResponse {
    #[serde(default)]
    entries: Vec<Provider>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonRpcRequest)]
#[request(
    method = "_goose/unstable/providers/config/save",
    response = ProviderConfigChangeResponse
)]
#[serde(rename_all = "camelCase")]
struct ProviderConfigSaveRequest {
    provider_id: String,
    fields: Vec<ProviderConfigFieldUpdate>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ProviderConfigFieldUpdate {
    key: String,
    value: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonRpcRequest)]
#[request(
    method = "_goose/unstable/providers/config/delete",
    response = ProviderConfigChangeResponse
)]
#[serde(rename_all = "camelCase")]
struct ProviderConfigDeleteRequest {
    provider_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonRpcRequest)]
#[request(
    method = "_goose/unstable/providers/config/authenticate",
    response = ProviderConfigChangeResponse
)]
#[serde(rename_all = "camelCase")]
struct ProviderConfigAuthenticateRequest {
    provider_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonRpcResponse)]
struct ProviderConfigChangeResponse {
    #[serde(default)]
    status: Option<serde_json::Value>,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonRpcRequest)]
#[request(method = "_goose/unstable/defaults/read", response = Defaults)]
struct DefaultsReadRequest {}

#[derive(Clone, Debug, Serialize, Deserialize, JsonRpcRequest)]
#[request(method = "_goose/unstable/defaults/save", response = Defaults)]
#[serde(rename_all = "camelCase")]
struct DefaultsSaveRequest {
    provider_id: String,
    model_id: Option<String>,
}

// ---------------------------------------------------------------------------
// Connection lifecycle.
// ---------------------------------------------------------------------------

/// Starts the ACP thread. No agent process is spawned until the window asks the
/// agent for something, so Wings starts instantly and works without Goose.
/// Serves commands until the app disconnects or the channel closes. A failed
/// connection is reported once; the loop then waits for the next command, so a
/// broken launch never ends the runtime.
async fn run(rx: async_channel::Receiver<Command>, tx: async_channel::Sender<BackendEvent>) {
    loop {
        let Ok(command) = rx.recv().await else {
            break;
        };
        if matches!(command, Command::Disconnect) {
            break;
        }
        match connect(rx.clone(), tx.clone(), command).await {
            // The app asked to disconnect, or the command channel closed.
            Ok(()) => break,
            // A broken launch is reported once and the loop keeps waiting.
            Err(error) => {
                let _ = tx
                    .send(BackendEvent::Connection(ConnectionEvent::Failed(
                        error.to_string(),
                    )))
                    .await;
            }
        }
    }
    let _ = tx
        .send(BackendEvent::Connection(ConnectionEvent::Disconnected))
        .await;
}

/// Connects one agent process and serves commands until it disconnects or fails.
async fn connect(
    rx: async_channel::Receiver<Command>,
    tx: async_channel::Sender<BackendEvent>,
    first: Command,
) -> Result<(), Error> {
    let updates = tx.clone();
    let permissions = tx.clone();
    let devices = tx.clone();
    let agent = AcpAgent::new(agent_config());
    Client
        .builder()
        .on_receive_notification(
            async move |notification: SessionNotification, _cx| {
                updates
                    .send(BackendEvent::Session(SessionEvent::Update(Box::new(
                        notification,
                    ))))
                    .await
                    .map_err(Error::into_internal_error)
            },
            agent_client_protocol::on_receive_notification!(),
        )
        // Goose's provider sign-in code arrives as an extension notification.
        .on_receive_notification(
            async move |notification: UntypedMessage, _cx| {
                if notification.method == DEVICE_CODE_METHOD
                    && let Ok(notification) =
                        serde_json::from_value::<DeviceCode>(notification.params)
                {
                    let _ = devices
                        .send(BackendEvent::Provider(ProviderEvent::DeviceCode(
                            notification,
                        )))
                        .await;
                }
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .on_receive_request(
            async move |request: RequestPermissionRequest, responder, _cx| {
                let (reply, response) = oneshot::channel();
                permissions
                    .send(BackendEvent::Permission(Box::new(PendingPermission {
                        id: PermissionId::next(),
                        request,
                        reply,
                    })))
                    .await
                    .map_err(Error::into_internal_error)?;
                // Dropping a pending permission (disconnect or window close) denies it.
                responder.respond(response.await.unwrap_or_else(|_| {
                    RequestPermissionResponse::new(RequestPermissionOutcome::Cancelled)
                }))
            },
            agent_client_protocol::on_receive_request!(),
        )
        .connect_with(agent, move |connection: ConnectionTo<Agent>| async move {
            serve(connection, rx, tx, first).await
        })
        .await
}

/// Initializes the agent, then answers the command that triggered the launch and
/// every command after it. A failed command never tears down the connection.
async fn serve(
    connection: ConnectionTo<Agent>,
    rx: async_channel::Receiver<Command>,
    tx: async_channel::Sender<BackendEvent>,
    first: Command,
) -> Result<(), Error> {
    let mut initialize = InitializeRequest::new(ProtocolVersion::V1);
    initialize.client_capabilities.meta = Some(client_meta());
    let init = connection.send_request(initialize).block_task().await?;
    let caps = init.agent_capabilities;

    let mut command = first;
    loop {
        if matches!(command, Command::Disconnect) {
            return Ok(());
        }
        // A failed command reports itself and never tears down the connection.
        if !dispatch(&connection, &caps, command, &tx).await {
            return Ok(());
        }
        match rx.recv().await {
            Ok(next) => command = next,
            Err(_) => return Ok(()),
        }
    }
}

async fn dispatch(
    connection: &ConnectionTo<Agent>,
    caps: &AgentCapabilities,
    command: Command,
    tx: &async_channel::Sender<BackendEvent>,
) -> bool {
    match command {
        Command::Disconnect => true,
        Command::Cancel(id) => connection
            .send_notification(CancelNotification::new(SessionId::new(id)))
            .is_ok(),
        Command::Providers(request) => {
            let connection = connection.clone();
            tokio::spawn(async move {
                let result = apply_providers(&connection, request.action).await;
                let _ = request.reply.send(result).await;
            });
            true
        }
        Command::Prompt {
            turn,
            session,
            content,
        } => {
            let request = PromptRequest::new(SessionId::new(session.clone()), content);
            let future = connection.send_request(request);
            let tx = tx.clone();
            tokio::spawn(async move {
                let result = future.block_task().await;
                let _ = tx
                    .send(BackendEvent::Session(SessionEvent::Finished {
                        turn,
                        id: SessionId::new(session),
                        result,
                    }))
                    .await;
            });
            true
        }
        Command::SetConfigOption {
            session,
            config_id,
            value,
        } => {
            let request = SetSessionConfigOptionRequest::new(
                SessionId::new(session.clone()),
                SessionConfigId::new(config_id),
                value,
            );
            let future = connection.send_request(request);
            let tx = tx.clone();
            tokio::spawn(async move {
                let event = match future.block_task().await {
                    Ok(response) => SessionEvent::ConfigOptions {
                        id: SessionId::new(session),
                        options: response.config_options,
                    },
                    Err(error) => SessionEvent::ConfigFailed {
                        id: SessionId::new(session),
                        message: error.to_string(),
                    },
                };
                let _ = tx.send(BackendEvent::Session(event)).await;
            });
            true
        }
        Command::New {
            request,
            working_dir,
            provider,
        } => match connection
            .send_request(
                NewSessionRequest::new(working_dir).meta(session_meta(provider.as_deref())),
            )
            .block_task()
            .await
        {
            Err(error) => tx
                .send(BackendEvent::Session(SessionEvent::CreateFailed {
                    request,
                    message: error.to_string(),
                }))
                .await
                .is_ok(),
            Ok(response) => tx
                .send(BackendEvent::Session(SessionEvent::Created {
                    request,
                    id: SessionId::new(response.session_id.to_string()),
                    options: response.config_options.unwrap_or_default(),
                }))
                .await
                .is_ok(),
        },
        Command::Load { request, id, .. } if !caps.load_session => tx
            .send(BackendEvent::Session(SessionEvent::LoadFailed {
                request,
                id: SessionId::new(id),
                message: "This agent cannot load sessions".to_owned(),
            }))
            .await
            .is_ok(),
        Command::Load {
            request,
            id,
            working_dir,
        } => match connection
            .send_request(LoadSessionRequest::new(
                SessionId::new(id.clone()),
                working_dir,
            ))
            .block_task()
            .await
        {
            Err(error) => tx
                .send(BackendEvent::Session(SessionEvent::LoadFailed {
                    request,
                    id: SessionId::new(id),
                    message: error.to_string(),
                }))
                .await
                .is_ok(),
            Ok(response) => tx
                .send(BackendEvent::Session(SessionEvent::Loaded {
                    request,
                    id: SessionId::new(id),
                    options: response.config_options.unwrap_or_default(),
                }))
                .await
                .is_ok(),
        },
        Command::List { request } if caps.session_capabilities.list.is_none() => tx
            .send(BackendEvent::Session(SessionEvent::ListFailed {
                request,
                message: "This agent cannot list sessions".to_owned(),
            }))
            .await
            .is_ok(),
        Command::List { request } => match connection
            .send_request(ListSessionsRequest::new())
            .block_task()
            .await
        {
            // A listing failure says nothing about the connection.
            Err(error) => tx
                .send(BackendEvent::Session(SessionEvent::ListFailed {
                    request,
                    message: error.to_string(),
                }))
                .await
                .is_ok(),
            // One page is all the picker shows; the agent's cursor is ignored.
            Ok(response) => tx
                .send(BackendEvent::Session(SessionEvent::Listed {
                    request,
                    sessions: response.sessions,
                }))
                .await
                .is_ok(),
        },
    }
}

/// Owns the SDK permission request and its reply channel.
pub(crate) struct PendingPermission {
    id: PermissionId,
    request: RequestPermissionRequest,
    reply: oneshot::Sender<RequestPermissionResponse>,
}

impl PendingPermission {
    pub(crate) fn id(&self) -> PermissionId {
        self.id
    }

    pub(crate) fn session(&self) -> &str {
        self.request.session_id.0.as_ref()
    }

    /// Human-readable description of what the agent wants to do.
    pub(crate) fn description(&self) -> String {
        self.request
            .tool_call
            .fields
            .title
            .clone()
            .or_else(|| {
                self.request
                    .tool_call
                    .fields
                    .kind
                    .map(|kind| format!("{kind:?}"))
            })
            .unwrap_or_else(|| "The agent needs permission".to_owned())
    }

    /// Option ID and label pairs, in the order the agent offered them.
    pub(crate) fn options(&self) -> Vec<(String, String)> {
        self.request
            .options
            .iter()
            .map(|option| (option.option_id.to_string(), option.name.clone()))
            .collect()
    }

    /// Answers with an offered option; unknown IDs or no selection cancel the request.
    pub(crate) fn select(self, id: Option<&str>) {
        let outcome = id
            .and_then(|id| {
                self.request
                    .options
                    .iter()
                    .find(|option| option.option_id.0.as_ref() == id)
            })
            .map(|option| {
                RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
                    option.option_id.clone(),
                ))
            })
            .unwrap_or(RequestPermissionOutcome::Cancelled);
        let _ = self.reply.send(RequestPermissionResponse::new(outcome));
    }
}

#[cfg(test)]
pub(crate) mod fixtures {
    use super::*;

    pub(crate) fn finished(session: &str, turn: TurnId) -> BackendEvent {
        BackendEvent::Session(SessionEvent::Finished {
            turn,
            id: SessionId::new(session.to_owned()),
            result: Ok(PromptResponse::new(StopReason::EndTurn)),
        })
    }

    pub(crate) struct PermissionReply(oneshot::Receiver<RequestPermissionResponse>);

    impl PermissionReply {
        pub(crate) fn assert_selected(&mut self, id: &str) {
            assert_eq!(
                self.0.try_recv().unwrap().outcome,
                RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(id.to_owned()))
            );
        }

        pub(crate) fn assert_pending(&mut self) {
            assert_eq!(
                self.0.try_recv(),
                Err(oneshot::error::TryRecvError::Empty),
                "the agent must still be waiting"
            );
        }

        pub(crate) fn assert_cancelled(&mut self) {
            assert_eq!(
                self.0.try_recv().unwrap().outcome,
                RequestPermissionOutcome::Cancelled
            );
        }
    }

    pub(crate) fn permission(session: &str) -> (BackendEvent, PermissionReply) {
        let request = RequestPermissionRequest::new(
            SessionId::new(session.to_owned()),
            ToolCallUpdate::new("tool", ToolCallUpdateFields::default()),
            vec![
                PermissionOption::new("allow", "Allow once", PermissionOptionKind::AllowOnce),
                PermissionOption::new("reject", "Reject", PermissionOptionKind::RejectOnce),
            ],
        );
        let (reply, response) = oneshot::channel();
        (
            BackendEvent::Permission(Box::new(PendingPermission {
                id: PermissionId::next(),
                request,
                reply,
            })),
            PermissionReply(response),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permission_selection_maps_only_offered_option_ids() {
        let (BackendEvent::Permission(permission), mut reply) = fixtures::permission("session")
        else {
            panic!("expected a permission event")
        };
        assert_eq!(
            permission.options(),
            vec![
                ("allow".to_owned(), "Allow once".to_owned()),
                ("reject".to_owned(), "Reject".to_owned()),
            ]
        );
        permission.select(Some("allow"));
        reply.assert_selected("allow");
    }

    #[test]
    fn unknown_permission_option_cancels_the_request() {
        let (BackendEvent::Permission(permission), mut reply) = fixtures::permission("session")
        else {
            panic!("expected a permission event")
        };
        permission.select(Some("not-offered"));
        reply.assert_cancelled();
    }

    #[tokio::test]
    async fn a_missing_agent_binary_is_reported() {
        let agent = AcpAgent::new(AcpAgentConfig::new("wings-missing-agent-binary"));
        let result = Client
            .builder()
            .connect_with(
                agent,
                |_connection: ConnectionTo<Agent>| async move { Ok(()) },
            )
            .await;
        assert!(result.is_err(), "a missing agent must not connect");
    }
}

#[cfg(test)]
mod goose_tests {
    use super::*;

    #[test]
    fn a_new_session_names_its_provider_in_meta() {
        assert!(
            session_meta(None).is_none(),
            "no provider means Goose decides"
        );
        let meta = session_meta(Some("openai")).expect("meta");
        assert_eq!(meta.get("provider"), Some(&serde_json::json!("openai")));
    }

    #[test]
    fn the_agent_is_the_goose_acp_subcommand() {
        let config = agent_config();
        assert_eq!(config.command().to_string_lossy(), "goose");
        assert_eq!(config.arguments(), ["acp".to_owned()]);
        // The root is absolute and points at a goose directory; which directory it
        // is depends on whether this checkout still has the old one.
        let root = config.environment().get("GOOSE_PATH_ROOT").expect("a root");
        assert!(std::path::Path::new(root).is_absolute(), "{root}");
        assert!(root.ends_with("goose"), "{root}");
        assert_eq!(
            config
                .environment()
                .get("GOOSE_DISABLE_KEYRING")
                .map(String::as_str),
            Some("1")
        );
    }

    #[tokio::test]
    #[ignore = "spawns goose acp; requires a configured provider"]
    async fn goose_initializes_over_stdio() {
        Client
            .builder()
            .connect_with(
                AcpAgent::new(agent_config()),
                |connection: ConnectionTo<Agent>| async move {
                    let response = connection
                        .send_request(InitializeRequest::new(ProtocolVersion::V1))
                        .block_task()
                        .await?;
                    assert!(response.agent_info.is_some());
                    Ok(())
                },
            )
            .await
            .unwrap();
    }

    #[tokio::test]
    #[ignore = "spawns goose acp; reads the provider list over stdio"]
    async fn goose_lists_providers_over_stdio() {
        Client
            .builder()
            .connect_with(
                AcpAgent::new(agent_config()),
                |connection: ConnectionTo<Agent>| async move {
                    connection
                        .send_request(InitializeRequest::new(ProtocolVersion::V1))
                        .block_task()
                        .await?;
                    let providers = apply(&connection, ProviderAction::List)
                        .await
                        .expect("providers are listed over ACP")
                        .providers;
                    assert!(
                        providers.iter().any(|provider| provider.id == "openai"),
                        "the OpenAI provider is reported: {providers:?}"
                    );
                    assert!(providers.iter().any(|provider| provider.id == "claude-acp"));
                    Ok(())
                },
            )
            .await
            .unwrap();
    }

    #[tokio::test]
    #[ignore = "spawns goose acp; lists sessions over stdio"]
    async fn goose_lists_sessions_over_stdio() {
        Client
            .builder()
            .connect_with(
                AcpAgent::new(agent_config()),
                |connection: ConnectionTo<Agent>| async move {
                    let init = connection
                        .send_request(InitializeRequest::new(ProtocolVersion::V1))
                        .block_task()
                        .await?;
                    if init.agent_capabilities.session_capabilities.list.is_none() {
                        return Ok(());
                    }
                    let listed = connection
                        .send_request(ListSessionsRequest::new())
                        .block_task()
                        .await?;
                    println!("sessions: {}", listed.sessions.len());
                    Ok(())
                },
            )
            .await
            .unwrap();
    }
}

#[cfg(test)]
mod lifecycle_tests {
    use super::{Backend, BackendEvent, ConnectionEvent, RequestId};
    use std::time::Duration;

    /// End-to-end check of the wiring the window uses. Nothing is spawned until
    /// the first command; then `goose acp` starts, answers, and can be stopped.
    #[tokio::test]
    #[ignore = "spawns goose acp from PATH"]
    async fn connects_on_demand_and_shuts_down() {
        let (backend, events) = Backend::start();
        // Nothing should arrive before the first command.
        assert!(
            events.events.try_recv().is_err(),
            "the agent must not start on its own"
        );

        backend
            .list_sessions(RequestId::new(1))
            .expect("the command channel should stay open");
        let first = tokio::time::timeout(Duration::from_secs(60), events.events.recv())
            .await
            .expect("the first command should start the agent")
            .expect("the event channel should stay open");
        assert!(
            matches!(
                first,
                BackendEvent::Session(_) | BackendEvent::Connection(_)
            ),
            "expected sessions or a startup error"
        );
        if let BackendEvent::Connection(ConnectionEvent::Failed(error)) = &first {
            eprintln!("agent reported: {error}");
        }

        backend
            .shutdown()
            .expect("the command channel should stay open");
        tokio::time::timeout(Duration::from_secs(10), events.closed.recv())
            .await
            .expect("the runtime should stop after Disconnect")
            .ok();
    }
}

#[cfg(test)]
mod integration_tests {
    use super::{Backend, BackendEvent, ConnectionEvent, RequestId, SessionEvent, TurnId};
    use agent_client_protocol::schema::v1::SessionId;
    use std::time::Duration;

    /// Creates one session. `None` means this machine has no provider configured
    /// for the Wings Goose root, so the turn-level checks cannot run here.
    async fn create_session(
        backend: &Backend,
        events: &mut super::BackendEvents,
    ) -> Option<(
        SessionId,
        Vec<agent_client_protocol::schema::v1::SessionConfigOption>,
    )> {
        backend
            .new_session(RequestId::new(1), std::env::current_dir().unwrap(), None)
            .unwrap();
        loop {
            let event = tokio::time::timeout(Duration::from_secs(60), events.events.recv())
                .await
                .expect("the agent should answer session/new")
                .expect("the event channel should stay open");
            match event {
                BackendEvent::Session(SessionEvent::Created { id, options, .. }) => {
                    return Some((id, options));
                }
                BackendEvent::Session(SessionEvent::CreateFailed { message, .. }) => {
                    if message.contains("GOOSE_PROVIDER") {
                        println!("skipped: no provider configured for the Wings Goose root");
                        return None;
                    }
                    panic!("session/new failed: {message}")
                }
                BackendEvent::Connection(ConnectionEvent::Failed(message)) => {
                    panic!("the agent did not start: {message}")
                }
                _ => {}
            }
        }
    }

    /// What the agent reports up front. Needs no model, so it runs wherever
    /// `goose acp` starts.
    #[tokio::test]
    #[ignore = "spawns goose acp from PATH"]
    async fn goose_creates_a_session_and_reports_options() {
        let (backend, mut events) = Backend::start();
        let Some((id, options)) = create_session(&backend, &mut events).await else {
            return;
        };
        println!(
            "session {id}: {} config option(s): {:?}",
            options.len(),
            options.iter().map(|option| &option.id).collect::<Vec<_>>()
        );
        backend.shutdown().unwrap();
        tokio::time::timeout(Duration::from_secs(10), events.closed.recv())
            .await
            .expect("the runtime should stop")
            .ok();
    }

    /// The question a review raised: does a turn in flight block shutdown?
    /// `initialize` and session requests are awaited on the connection task, so
    /// this checks that Disconnect still wins within the two-second cap.
    #[tokio::test]
    #[ignore = "spawns goose acp from PATH"]
    async fn goose_shutdown_is_bounded_while_a_change_is_pending() {
        let (backend, mut events) = Backend::start();
        let Some((id, _)) = create_session(&backend, &mut events).await else {
            return;
        };

        // A config change the agent may take its time with, or reject.
        let _ = backend.set_config_option(
            id,
            "no-such-option".to_owned(),
            agent_client_protocol::schema::v1::SessionConfigOptionValue::value_id("none"),
        );
        let started = std::time::Instant::now();
        backend.shutdown().unwrap();
        tokio::time::timeout(Duration::from_secs(5), events.closed.recv())
            .await
            .expect("shutdown must not wait on a pending request")
            .ok();
        println!("shutdown took {:?}", started.elapsed());
    }

    /// The full turn, including tool calls and permission requests. Needs a
    /// provider configured for the Wings Goose root.
    #[tokio::test]
    #[ignore = "spawns goose acp; requires a configured provider"]
    async fn goose_completes_a_prompt_turn() {
        let (backend, mut events) = Backend::start();
        let Some((id, _)) = create_session(&backend, &mut events).await else {
            return;
        };

        backend
            .prompt(
                id.clone(),
                TurnId::next(),
                vec!["Reply with the single word: pong".into()],
            )
            .unwrap();
        let mut updates = 0;
        loop {
            let event = tokio::time::timeout(Duration::from_secs(120), events.events.recv())
                .await
                .expect("the turn should finish")
                .expect("the event channel should stay open");
            match event {
                BackendEvent::Session(SessionEvent::Update(_)) => updates += 1,
                BackendEvent::Session(SessionEvent::Finished { result, .. }) => {
                    println!("updates: {updates}");
                    result.expect("the turn should succeed");
                    break;
                }
                BackendEvent::Permission(permission) => {
                    // Approve whatever the agent asks for, then keep reading.
                    permission.select(Some("allow_once"));
                }
                BackendEvent::Connection(ConnectionEvent::Failed(message)) => {
                    panic!("the connection failed: {message}")
                }
                _ => {}
            }
        }
        backend.shutdown().unwrap();
        tokio::time::timeout(Duration::from_secs(10), events.closed.recv())
            .await
            .expect("the runtime should stop")
            .ok();
    }

    /// The path a business uses: `ModelConfig` from `model.json` → provider in
    /// `session/new`'s `_meta` → model through the session's own config option →
    /// prompt. Skipped when no `model.json` names a provider and a model.
    #[tokio::test]
    #[ignore = "spawns goose acp; requires model.json (or GOOSE_PROVIDER/GOOSE_MODEL)"]
    async fn goose_starts_a_session_on_the_configured_model() {
        let model = crate::agent::ModelConfig::load();
        let (Some(provider), Some(wanted)) = (model.provider(), model.model()) else {
            println!("skipped: model.json names no provider and model");
            return;
        };
        let (provider, wanted) = (provider.to_owned(), wanted.to_owned());

        let (backend, events) = Backend::start();
        backend
            .new_session(
                RequestId::new(1),
                std::env::current_dir().unwrap(),
                Some(provider.clone()),
            )
            .unwrap();
        let (id, options) = loop {
            let event = tokio::time::timeout(Duration::from_secs(60), events.events.recv())
                .await
                .expect("the agent should answer session/new")
                .expect("the event channel should stay open");
            match event {
                BackendEvent::Session(SessionEvent::Created { id, options, .. }) => {
                    break (id, options);
                }
                BackendEvent::Session(SessionEvent::CreateFailed { message, .. }) => {
                    panic!("session/new with provider '{provider}' failed: {message}")
                }
                BackendEvent::Connection(ConnectionEvent::Failed(message)) => {
                    panic!("the agent did not start: {message}")
                }
                _ => {}
            }
        };

        let provided = options
            .iter()
            .find(|option| option.id.to_string() == "provider")
            .map(|option| format!("{:?}", option.kind));
        assert!(
            provided
                .as_deref()
                .is_some_and(|kind| kind.contains(&provider)),
            "the session should report provider '{provider}': {provided:?}"
        );

        backend
            .set_config_option(
                id.clone(),
                "model".to_owned(),
                agent_client_protocol::schema::v1::SessionConfigOptionValue::value_id(
                    wanted.clone(),
                ),
            )
            .unwrap();
        loop {
            let event = tokio::time::timeout(Duration::from_secs(60), events.events.recv())
                .await
                .expect("the agent should answer the model change")
                .expect("the event channel should stay open");
            match event {
                BackendEvent::Session(SessionEvent::ConfigOptions { options, .. }) => {
                    let current = options
                        .iter()
                        .find(|option| option.id.to_string() == "model")
                        .map(|option| format!("{:?}", option.kind));
                    assert!(
                        current
                            .as_deref()
                            .is_some_and(|kind| kind.contains(&wanted)),
                        "the session should switch to model '{wanted}': {current:?}"
                    );
                    break;
                }
                BackendEvent::Session(SessionEvent::ConfigFailed { message, .. }) => {
                    panic!("the agent refused model '{wanted}': {message}")
                }
                _ => {}
            }
        }

        backend
            .prompt(
                id.clone(),
                TurnId::next(),
                vec!["Reply with the single word: pong".into()],
            )
            .unwrap();
        loop {
            let event = tokio::time::timeout(Duration::from_secs(120), events.events.recv())
                .await
                .expect("the turn should finish")
                .expect("the event channel should stay open");
            match event {
                BackendEvent::Session(SessionEvent::Finished { result, .. }) => {
                    result.expect("the turn should succeed");
                    break;
                }
                BackendEvent::Permission(permission) => {
                    permission.select(Some("allow_once"));
                }
                BackendEvent::Connection(ConnectionEvent::Failed(message)) => {
                    panic!("the connection failed: {message}")
                }
                _ => {}
            }
        }
        backend.shutdown().unwrap();
        tokio::time::timeout(Duration::from_secs(10), events.closed.recv())
            .await
            .expect("the runtime should stop")
            .ok();
    }
}
