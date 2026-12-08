//! Every provider of the built-in catalog, registered at start-up.
//!
//! Rig registers a provider for a vendor only when a plugin reaches it: the
//! agent's `/login` registers the vendors whose keys it saved under
//! `RIG_HOME/auth/keys`, and the catalog alone has none. A window that does
//! not load `/login` would then list no usable model at all, however its
//! environment is configured. This plugin registers a provider for each
//! vendor in the catalog, reached the same way the environment configures
//! it: [`ConnectOptions`] reads the provider's variables when a model
//! connects, and says which key is missing when none is set.
//!
//! Registering is not approving. A model whose key is absent stays
//! unusable, and Rig words the refusal; the plugin adds a way to reach
//! models, not a credential.

use std::collections::HashSet;

use rig_harness::prelude::*;
use rig_harness::rig_core::catalog::{Catalog, Connector, ModelSpec, Provide, Transport};
use rig_harness::rig_core::providers::registry::{ConnectError, ConnectOptions, ProviderId};
use rig_harness::rig_core::serve::ErasedHandler;
use rig_harness::rig_ecs::model::Models;

/// Registers the catalog's providers, unless a plugin already registered
/// one, such as `/login`'s saved keys.
#[derive(Default)]
pub(crate) struct ProvidersPlugin;

impl Plugin for ProvidersPlugin {
    fn build(&self, app: &mut App) {
        let models = &mut app.world_mut().get_resource_or_init::<Models>().0;
        provide_catalog(models);
    }
}

/// Registers a provider for every vendor the catalog lists.
fn provide_catalog(models: &mut Connector) {
    let vendors: HashSet<ProviderId> = models.catalog().iter().map(|spec| spec.provider).collect();
    for id in vendors {
        if !models.is_provided(id) {
            models.provide(id, Environment);
        }
    }
}

/// Reaches a provider's models as its environment variables configure it,
/// without a key of its own: the provider's preset reads them when a model
/// connects.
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

#[cfg(test)]
mod tests {
    use super::*;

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
        // /login registers saved keys before this plugin can; a second
        // registration would hide them.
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
}

#[cfg(test)]
mod environment_tests {
    use super::*;

    /// Runs when `OPENAI_API_KEY` is set, as a real run with the key does:
    /// the models then reachable are what `/model` lists.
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
}
