use std::collections::HashSet;
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;

use rig_harness::harness_protocol::{Home, SessionId};
use rig_harness::prelude::*;
use rig_harness::rig_core::catalog::{Catalog, Connector, ModelSpec, Provide, Transport};
use rig_harness::rig_core::providers::registry::{ConnectError, ConnectOptions, ProviderId};
use rig_harness::rig_core::serve::ErasedHandler;
use rig_harness::rig_ecs::model::Models;
use rig_harness::rig_ecs::tasks::Wake;
use wings_gui::bridge::{Endpoint, GuiBridgePlugin, Presentation, Request};

pub struct Host {
    commands: mpsc::Sender<Request>,
    wake: Arc<Mutex<Option<Wake>>>,
    worker: Option<JoinHandle<()>>,
}

impl Host {
    pub fn start() -> (Self, Endpoint) {
        Self::start_in(Home::from_env())
    }

    fn start_in(home: Home) -> (Self, Endpoint) {
        let (finished, done) = async_channel::bounded(1);
        let (commands, receiver) = mpsc::channel();
        let receiver = Arc::new(Mutex::new(receiver));
        let (updates, from_harness) = async_channel::bounded(1);
        let wake = Arc::new(Mutex::new(None));
        let thread_wake = wake.clone();
        let worker = std::thread::Builder::new()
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
                            ProvidersPlugin,
                            rig_basics::activity::ActivityPlugin,
                        ));
                        app.world_mut().spawn(Answerer::default());
                        app.add_plugins(GuiBridgePlugin::new(
                            receiver.clone(),
                            updates.clone(),
                            next.clone(),
                            session.to_string(),
                            home.clone(),
                        ))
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

        let endpoint = {
            let commands = commands.clone();
            let wake = wake.clone();
            Endpoint::new(from_harness, done.clone(), move |request| {
                send(&commands, &wake, request)
            })
        };
        (
            Self {
                commands,
                wake,
                worker: Some(worker),
            },
            endpoint,
        )
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        send(&self.commands, &self.wake, Request::Quit);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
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

#[derive(Default)]
struct ProvidersPlugin;

impl Plugin for ProvidersPlugin {
    fn build(&self, app: &mut App) {
        let models = &mut app.world_mut().get_resource_or_init::<Models>().0;
        provide_catalog(models);
    }
}

fn provide_catalog(models: &mut Connector) {
    let vendors: HashSet<ProviderId> = models.catalog().iter().map(|spec| spec.provider).collect();
    for id in vendors {
        if !models.is_provided(id) {
            models.provide(id, Environment);
        }
    }
}

struct Environment;

impl Provide for Environment {
    fn handler(
        &self,
        spec: &ModelSpec,
        catalog: &Catalog,
        transport: &Transport,
    ) -> Result<ErasedHandler, ConnectError> {
        ConnectOptions::new().handler(spec, catalog, transport)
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

#[cfg(test)]
mod tests {
    use super::*;
    use wings_gui::bridge::{Presentation, Request};

    #[test]
    fn provides_every_catalog_vendor() {
        let mut models = Connector::default();
        provide_catalog(&mut models);
        for spec in models.catalog().iter() {
            assert!(
                models.is_provided(spec.provider),
                "{} has no provider",
                spec.reference()
            );
        }
    }

    #[test]
    fn leaves_a_registered_provider_alone() {
        let mut models = Connector::default();
        let Some(spec) = models
            .catalog()
            .iter()
            .find(|spec| spec.provider.requires_credential())
            .cloned()
        else {
            return;
        };
        let id = spec.provider;
        models.provide(id, Environment);
        let before = models.status(&spec).clone();
        provide_catalog(&mut models);
        assert_eq!(models.status(&spec), before);
    }

    #[test]
    fn a_key_in_the_environment_makes_its_models_reachable() {
        if std::env::var_os("OPENAI_API_KEY").is_none() {
            return;
        }
        let mut models = Connector::default();
        provide_catalog(&mut models);
        assert!(
            models
                .reachable()
                .iter()
                .any(|spec| spec.provider.vendor() == "openai"),
            "the environment's openai key must reach an openai model"
        );
    }

    #[test]
    fn harness_starts_switches_and_exits_without_credentials() {
        let root = std::env::temp_dir().join(format!("wings-runtime-{}", std::process::id()));
        let (host, endpoint) = Host::start_in(Home::at(&root));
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
        let first = ready(endpoint.updates());
        assert_eq!(first.agents.len(), 1, "the session has one agent");
        assert_eq!(first.agents[0].name, "agent");
        assert_eq!(first.shown.as_deref(), Some(first.agents[0].id.as_str()));
        assert!(endpoint.request(Request::Show(first.agents[0].id.clone())));
        assert!(endpoint.request(Request::Show("no such agent".into())));
        assert!(endpoint.request(Request::Send(
            "/model wings-test-missing-provider/missing".into()
        )));
        until_ready(endpoint.updates(), |snapshot| !snapshot.notices.is_empty());
        assert!(endpoint.request(Request::Stop));
        assert!(endpoint.request(Request::New));
        let fresh = until_ready(endpoint.updates(), |snapshot| {
            snapshot.session != first.session
        })
        .session;
        assert_ne!(fresh, first.session);
        assert!(endpoint.request(Request::Switch("not a session".into())));
        until_ready(endpoint.updates(), |snapshot| {
            snapshot
                .notices
                .iter()
                .any(|notice| notice == "Session ID is not valid.")
        });
        assert!(endpoint.request(Request::Switch(fresh.clone())));
        until_ready(endpoint.updates(), |snapshot| snapshot.session == fresh);
        endpoint.request(Request::Quit);
        let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while endpoint.closed().try_recv().is_err() {
            assert!(std::time::Instant::now() < until, "harness did not exit");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        drop(host);
        std::fs::remove_dir_all(root).ok();
    }
}
