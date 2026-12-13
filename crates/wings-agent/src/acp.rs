//! Agent communication: the ACP connection, its Goose launch configuration, and
//! Goose's provider extension methods.
//!
//! This is the only module that holds an ACP `ConnectionTo<Agent>`. The agent
//! runtime receives a [`Connection`] and sends ACP requests through it directly;
//! nothing above this module names a `_goose/unstable/*` method.

use crate::client::Mail;
use agent_client_protocol::schema::{ProtocolVersion, v1::*};
use agent_client_protocol::{
    AcpAgent, AcpAgentConfig, Agent, BoxFuture, Client, ConnectionTo, JsonRpcRequest,
    JsonRpcResponse, UntypedMessage,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{oneshot, watch};

// ---------------------------------------------------------------------------
// Provider catalog types, shared with Goose's extension methods.
// ---------------------------------------------------------------------------

/// One provider as Goose reports it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Provider {
    #[serde(rename = "providerId")]
    pub id: String,
    #[serde(rename = "providerName")]
    pub name: String,
    pub description: String,
    pub configured: bool,
    pub acp: bool,
    pub visible_in_setup: bool,
    pub deprecated: bool,
    pub models: Vec<ProviderModel>,
    pub default_model: String,
    pub config_keys: Vec<ConfigKey>,
}

/// A configuration field a provider needs, such as an API key.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ConfigKey {
    pub name: String,
    pub label: String,
    pub secret: bool,
    pub required: bool,
    pub oauth_flow: bool,
    pub device_code_flow: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderModel {
    pub id: String,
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
pub struct Defaults {
    pub provider_id: Option<String>,
    pub model_id: Option<String>,
}

/// A sign-in code Goose asks the person to enter on another device.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct DeviceCode {
    #[serde(rename = "providerId")]
    pub provider: String,
    #[serde(rename = "userCode")]
    pub code: String,
    #[serde(rename = "verificationUri")]
    pub uri: String,
}

/// A provider request the window sends to the agent thread.
#[derive(Clone, PartialEq, Eq)]
pub enum ProviderAction {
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
pub struct ProviderSetup {
    pub providers: Vec<Provider>,
    pub defaults: Defaults,
}

pub(crate) type ProviderResult = Result<ProviderSetup, String>;

/// Identifies one permission request, so a stale dialog cannot answer a newer one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PermissionId(u64);

impl PermissionId {
    fn next() -> Self {
        static IDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        Self(IDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1)
    }
}

/// Identifies one accepted submission, independently of the session and connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TurnId(u64);

impl TurnId {
    pub(crate) fn next() -> Self {
        static TURNS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        Self(TURNS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1)
    }
}

/// Owns the SDK permission request and its reply channel.
pub struct PendingPermission {
    id: PermissionId,
    request: RequestPermissionRequest,
    reply: oneshot::Sender<RequestPermissionResponse>,
}

impl PendingPermission {
    pub(crate) fn id(&self) -> PermissionId {
        self.id
    }

    pub(crate) fn session(&self) -> &SessionId {
        &self.request.session_id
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
    /// Builds a request the way the connection does, for tests.
    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn for_testing(
        request: RequestPermissionRequest,
        reply: oneshot::Sender<RequestPermissionResponse>,
    ) -> Self {
        Self {
            id: PermissionId::next(),
            request,
            reply,
        }
    }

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

// ---------------------------------------------------------------------------
// Goose: launch configuration and extension methods.
// ---------------------------------------------------------------------------

/// Goose's provider sign-in code arrives as this extension notification.
const DEVICE_CODE_METHOD: &str = "_goose/unstable/providers/authentication/device-code";

/// How the agent runtime launches Goose.
///
/// The crate never guesses where an application keeps its data: the caller says
/// which directory Goose should use, and where new sessions work.
#[derive(Clone, Debug, Default)]
pub struct Launch {
    /// `GOOSE_PATH_ROOT` for the agent process. `None` leaves Goose its own
    /// default, and `GOOSE_PATH_ROOT` in the environment still wins.
    pub goose_root: Option<std::path::PathBuf>,
    /// The directory new sessions work in. `None` uses the process directory.
    pub working_dir: Option<std::path::PathBuf>,
}

/// Goose requires an absolute root when one is given; never fall back to the
/// user's global config silently.
fn agent_config(root: Option<&std::path::Path>) -> AcpAgentConfig {
    let mut config = AcpAgentConfig::new("goose")
        .arg("acp")
        .env("GOOSE_DISABLE_KEYRING", "1");
    if let Some(root) = root {
        config = config.env("GOOSE_PATH_ROOT", root.to_string_lossy().into_owned());
    }
    config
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
pub(crate) fn session_meta(provider: Option<&str>) -> Option<Meta> {
    let provider = provider?;
    let mut meta = Meta::new();
    meta.insert(
        "provider".to_owned(),
        serde_json::Value::String(provider.to_owned()),
    );
    Some(meta)
}

pub(crate) fn apply_providers(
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

pub(crate) async fn list_available_commands(
    connection: &ConnectionTo<Agent>,
    cwd: std::path::PathBuf,
) -> Result<Vec<AvailableCommand>, agent_client_protocol::Error> {
    match connection
        .send_request(ListAvailableCommandsRequest { cwd })
        .block_task()
        .await
    {
        Ok(response) => Ok(response.available_commands),
        Err(error) if error.code == ErrorCode::MethodNotFound => Ok(Vec::new()),
        Err(error) => Err(error),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonRpcRequest)]
#[request(method = "_goose/unstable/slash-commands/list", response = ListAvailableCommandsResponse)]
struct ListAvailableCommandsRequest {
    cwd: std::path::PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonRpcResponse)]
#[serde(rename_all = "camelCase")]
struct ListAvailableCommandsResponse {
    available_commands: Vec<AvailableCommand>,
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
// One live connection.
// ---------------------------------------------------------------------------

/// One live ACP connection, kept alive by the task that serves it.
///
/// The connection is a `ConnectionTo<Agent>` plus the task that owns the
/// transport, so the agent runtime can send requests and notifications directly
/// instead of asking a second command loop to do it. Nothing here is spawned
/// until a caller opens a connection.
pub(crate) struct Connection {
    to: ConnectionTo<Agent>,
    caps: Arc<AgentCapabilities>,
    stop: Option<oneshot::Sender<()>>,
    task: Option<tokio::task::JoinHandle<Result<(), Error>>>,
    task_ended: watch::Receiver<()>,
}

impl Connection {
    /// Starts `goose acp` and waits until it answers `initialize`.
    pub(crate) async fn open(
        goose_root: Option<std::path::PathBuf>,
        mail: async_channel::Sender<Mail>,
    ) -> Result<Self, String> {
        Self::open_with(AcpAgent::new(agent_config(goose_root.as_deref())), mail).await
    }

    /// The same over any transport: a test supplies an in-process counterpart.
    pub(crate) async fn open_with(
        transport: impl agent_client_protocol::ConnectTo<Client> + 'static,
        mail: async_channel::Sender<Mail>,
    ) -> Result<Self, String> {
        Self::open_with_timeout(transport, mail, Duration::from_secs(15)).await
    }

    async fn open_with_timeout(
        transport: impl agent_client_protocol::ConnectTo<Client> + 'static,
        mail: async_channel::Sender<Mail>,
        deadline: Duration,
    ) -> Result<Self, String> {
        let (ready, ready_rx) = oneshot::channel();
        let (stop, stop_rx) = oneshot::channel::<()>();
        let (task_running, task_ended) = watch::channel(());

        let session_mail = mail.clone();
        let permission_mail = mail.clone();
        let device_mail = mail;

        let mut task = tokio::spawn(async move {
            // Drop wakes the runtime even if the SDK exits without clean EOF.
            let _running = task_running;
            Client
                .builder()
                .on_receive_notification(
                    async move |notification: SessionNotification, _cx| {
                        // Never waits: a handler that did would hold up the dispatch
                        // of everything behind it, responses included.
                        let _ = session_mail.try_send(Mail::Session(Box::new(notification)));
                        Ok(())
                    },
                    agent_client_protocol::on_receive_notification!(),
                )
                // Goose's provider sign-in code arrives as an extension notification.
                .on_receive_notification(
                    async move |notification: UntypedMessage, _cx| {
                        if notification.method == DEVICE_CODE_METHOD
                            && let Ok(code) =
                                serde_json::from_value::<DeviceCode>(notification.params)
                        {
                            let _ = device_mail.try_send(Mail::DeviceCode(code));
                        }
                        Ok(())
                    },
                    agent_client_protocol::on_receive_notification!(),
                )
                .on_receive_request(
                    async move |request: RequestPermissionRequest, responder, _cx| {
                        let (reply, response) = oneshot::channel();
                        let _ = permission_mail.try_send(Mail::Permission(Box::new(
                            PendingPermission {
                                id: PermissionId::next(),
                                request,
                                reply,
                            },
                        )));
                        // Waiting for a person must not hold up protocol dispatch,
                        // so the wait happens outside the dispatch loop.
                        tokio::spawn(async move {
                            let response = response.await.unwrap_or_else(|_| {
                                RequestPermissionResponse::new(RequestPermissionOutcome::Cancelled)
                            });
                            responder.respond(response)
                        });
                        Ok(())
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .connect_with(
                    transport,
                    move |connection: ConnectionTo<Agent>| async move {
                        let _ = ready.send(connection);
                        let _ = stop_rx.await;
                        Ok(())
                    },
                )
                .await
        });

        let initialize = async {
            let Ok(to) = ready_rx.await else {
                // The task reports the underlying transport error in the other branch.
                return std::future::pending().await;
            };
            let mut request = InitializeRequest::new(ProtocolVersion::V1);
            request.client_capabilities.meta = Some(client_meta());
            let response = to
                .send_request(request)
                .block_task()
                .await
                .map_err(|error| error.to_string())?;
            if response.protocol_version != ProtocolVersion::V1 {
                return Err(format!(
                    "the backend negotiated unsupported ACP version {:?}",
                    response.protocol_version
                ));
            }
            Ok((to, response.agent_capabilities))
        };
        let result = tokio::select! {
            biased;
            result = &mut task => return Err(finished(result)),
            result = tokio::time::timeout(deadline, initialize) => {
                result.unwrap_or_else(|_| Err("ACP initialization timed out".into()))
            },
        };
        let (to, caps) = match result {
            Ok(ready) => ready,
            Err(error) => {
                stop_connection(Some(stop), Some(task)).await;
                return Err(error);
            }
        };

        Ok(Self {
            to,
            caps: Arc::new(caps),
            stop: Some(stop),
            task: Some(task),
            task_ended,
        })
    }

    pub(crate) fn to(&self) -> &ConnectionTo<Agent> {
        &self.to
    }

    pub(crate) fn capabilities(&self) -> Arc<AgentCapabilities> {
        self.caps.clone()
    }

    pub(crate) fn supports_load(&self) -> bool {
        self.caps.load_session
    }

    pub(crate) fn supports_list(&self) -> bool {
        self.caps.session_capabilities.list.is_some()
    }

    pub(crate) fn supports_close(&self) -> bool {
        self.caps.session_capabilities.close.is_some()
    }

    /// A cheap handle that resolves when the transport is gone. It owns its own
    /// reference, so an owner can keep using the connection while it waits.
    pub(crate) fn closing(&self) -> Closing {
        Closing {
            to: self.to.clone(),
            task_ended: self.task_ended.clone(),
        }
    }

    /// Stops serving and waits for the process to be gone.
    pub(crate) async fn end(self) {
        stop_connection(self.stop, self.task).await;
    }
}

async fn stop_connection(
    stop: Option<oneshot::Sender<()>>,
    task: Option<tokio::task::JoinHandle<Result<(), Error>>>,
) {
    if let Some(stop) = stop {
        let _ = stop.send(());
    }
    if let Some(mut task) = task
        && tokio::time::timeout(Duration::from_secs(2), &mut task)
            .await
            .is_err()
    {
        // Dropping the SDK transport also terminates its child process.
        task.abort();
        let _ = task.await;
    }
}

pub(crate) struct Closing {
    to: ConnectionTo<Agent>,
    task_ended: watch::Receiver<()>,
}

impl Closing {
    /// The agent exited or the pipe closed.
    pub(crate) async fn wait(mut self) {
        tokio::select! {
            _ = self.to.incoming_closed() => {},
            _ = self.task_ended.changed() => {},
        }
    }
}

fn finished(result: Result<Result<(), Error>, tokio::task::JoinError>) -> String {
    match result {
        Ok(Ok(())) => "the agent stopped before the connection was ready".to_owned(),
        Ok(Err(error)) => error.to_string(),
        Err(error) => error.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::fixtures;

    #[test]
    fn permission_selection_maps_only_offered_option_ids() {
        let (permission, mut reply) = fixtures::permission("one");
        let permission: PendingPermission = permission;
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
        let (permission, mut reply) = fixtures::permission("one");
        permission.select(Some("not-offered"));
        reply.assert_cancelled();
    }

    #[test]
    fn a_permission_request_belongs_to_its_session() {
        let (permission, _reply) = fixtures::permission("one");
        assert_eq!(
            permission.session(),
            &agent_client_protocol::schema::v1::SessionId::new("one")
        );
        let _ = PermissionId::next();
    }

    #[tokio::test]
    async fn an_unanswered_initialize_times_out_and_releases_the_connection() {
        let (transport, _silent_peer) = agent_client_protocol::Channel::duplex();
        let (mail, inbox) = async_channel::unbounded();
        let result =
            Connection::open_with_timeout(transport, mail, Duration::from_millis(50)).await;
        let Err(error) = result else {
            panic!("a silent peer cannot finish initialization");
        };
        assert!(error.contains("initialization timed out"), "{error}");
        assert!(
            inbox.is_closed(),
            "the connection task released its callbacks"
        );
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
        let config = agent_config(Some(std::path::Path::new("/tmp/wings-goose")));
        assert_eq!(config.command().to_string_lossy(), "goose");
        assert_eq!(config.arguments(), ["acp".to_owned()]);
        assert_eq!(
            config.environment().get("GOOSE_PATH_ROOT"),
            Some(&"/tmp/wings-goose".to_owned())
        );
        // Without a root the process environment decides.
        assert!(
            !agent_config(None)
                .environment()
                .contains_key("GOOSE_PATH_ROOT")
        );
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
                AcpAgent::new(agent_config(None)),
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
                AcpAgent::new(agent_config(None)),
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
                AcpAgent::new(agent_config(None)),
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
