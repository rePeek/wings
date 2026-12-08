//! Providers reached with the environment's API keys.
//!
//! Rig registers a provider for a vendor only when a plugin reaches it: the
//! agent's `/login` registers the vendors whose keys it saved under
//! `RIG_HOME/auth/keys`, and the built-in catalog alone has no providers.
//! A window started with `OPENAI_API_KEY` in its environment would then
//! list no usable model. This plugin registers each vendor whose key the
//! environment holds, through the same [`ConnectOptions`] that reads the
//! environment when a model connects.
//!
//! Saved keys still win where `/login` is loaded: a provider registered
//! here is skipped rather than replaced, and the plugin adds none when the
//! key is absent, so a run without credentials fails the way Rig says it
//! does.

use rig_harness::prelude::*;
use rig_harness::rig_core::catalog::{Catalog, Connector, ModelSpec, Provide, Transport};
use rig_harness::rig_core::providers::registry::{ConnectError, ConnectOptions, ProviderId};
use rig_harness::rig_core::serve::ErasedHandler;
use rig_harness::rig_ecs::model::Models;

/// Connects every provider whose API key is in the environment.
#[derive(Default)]
pub(crate) struct EnvKeysPlugin;

impl Plugin for EnvKeysPlugin {
    fn build(&self, app: &mut App) {
        let models = &mut app.world_mut().get_resource_or_init::<Models>().0;
        provide_env_keys(models, |name| {
            std::env::var_os(name).is_some_and(|value| !value.is_empty())
        });
    }
}

/// Registers a provider for each credential-taking vendor `has_key` reaches,
/// unless one is registered already.
fn provide_env_keys(models: &mut Connector, has_key: impl Fn(&str) -> bool) {
    for id in ProviderId::all() {
        if !id.requires_credential() || id.api_key_envs().iter().all(|name| !has_key(name)) {
            continue;
        }
        if models.is_provided(id) {
            continue;
        }
        // A declared vendor has no catalog models; registering it only
        // hides a refusal that says so.
        if !models.catalog().iter().any(|spec| spec.provider == id) {
            continue;
        }
        models.provide(id, EnvKey);
    }
}

/// Reaches a provider's models as the environment says, without a key of
/// its own: the provider's preset reads the variable when a model connects.
struct EnvKey;

impl Provide for EnvKey {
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
    fn provides_the_vendor_whose_key_is_set() {
        let openai = ProviderId::catalog("openai").expect("the catalog has openai");
        let envs = openai.api_key_envs();
        assert!(!envs.is_empty(), "openai takes a key from the environment");
        let mut models = Connector::default();
        provide_env_keys(&mut models, |name| envs.contains(&name));
        assert!(models.is_provided(openai));
    }

    #[test]
    fn leaves_vendors_without_a_key_to_rig() {
        let mut models = Connector::default();
        provide_env_keys(&mut models, |_| false);
        for id in ProviderId::all().filter(|id| id.requires_credential()) {
            assert!(
                !models.is_provided(id),
                "{} must not connect without a key",
                id.vendor()
            );
        }
    }
}
