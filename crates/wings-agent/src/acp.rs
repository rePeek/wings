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

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct DeviceCode {
    #[serde(rename = "providerId")]
    pub provider: String,
    #[serde(rename = "userCode")]
    pub code: String,
    #[serde(rename = "verificationUri")]
    pub uri: String,
}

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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PermissionId(u64);

impl PermissionId {
    fn next() -> Self {
        static IDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        Self(IDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TurnId(u64);

impl TurnId {
    pub(crate) fn next() -> Self {
        static TURNS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        Self(TURNS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1)
    }
}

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

    pub(crate) fn options(&self) -> Vec<(String, String)> {
        self.request
            .options
            .iter()
            .map(|option| (option.option_id.to_string(), option.name.clone()))
            .collect()
    }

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

const DEVICE_CODE_METHOD: &str = "_goose/unstable/providers/authentication/device-code";

#[derive(Clone, Debug, Default)]
pub struct Launch {
    pub goose_root: Option<std::path::PathBuf>,
    pub working_dir: Option<std::path::PathBuf>,
}

fn agent_config(root: Option<&std::path::Path>) -> AcpAgentConfig {
    let mut config = AcpAgentConfig::new("goose")
        .arg("acp")
        .env("GOOSE_DISABLE_KEYRING", "1");
    if let Some(root) = root {
        config = config.env("GOOSE_PATH_ROOT", root.to_string_lossy().into_owned());
    }
    config
}

fn client_meta() -> Meta {
    let mut meta = Meta::new();
    meta.insert(
        "goose".into(),
        serde_json::json!({"customNotifications": true}),
    );
    meta
}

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

pub(crate) struct Connection {
    to: ConnectionTo<Agent>,
    caps: Arc<AgentCapabilities>,
    stop: Option<oneshot::Sender<()>>,
    task: Option<tokio::task::JoinHandle<Result<(), Error>>>,
    task_ended: watch::Receiver<()>,
}

impl Connection {
    pub(crate) async fn open(
        goose_root: Option<std::path::PathBuf>,
        mail: async_channel::Sender<Mail>,
    ) -> Result<Self, String> {
        Self::open_with(AcpAgent::new(agent_config(goose_root.as_deref())), mail).await
    }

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
            let _running = task_running;
            Client
                .builder()
                .on_receive_notification(
                    async move |notification: SessionNotification, _cx| {
                        let _ = session_mail.try_send(Mail::Session(Box::new(notification)));
                        Ok(())
                    },
                    agent_client_protocol::on_receive_notification!(),
                )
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

    pub(crate) fn closing(&self) -> Closing {
        Closing {
            to: self.to.clone(),
            task_ended: self.task_ended.clone(),
        }
    }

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
        task.abort();
        let _ = task.await;
    }
}

pub(crate) struct Closing {
    to: ConnectionTo<Agent>,
    task_ended: watch::Receiver<()>,
}

impl Closing {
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
