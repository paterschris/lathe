use anyhow::Result;
use async_trait::async_trait;
use collections::{FxHashMap, HashSet};
use gpui::{App, BackgroundExecutor, Global, SharedString};
use language::LanguageName;
use parking_lot::RwLock;
use task::{
    AdapterSchema, AdapterSchemas, DebugRequest, DebugScenario, SpawnInTerminal, TaskTemplate,
};

use crate::adapters::{DebugAdapter, DebugAdapterName};
use std::{collections::BTreeMap, sync::Arc};

/// Given a user build configuration, locator creates a fill-in debug target ([DebugScenario]) on behalf of the user.
#[async_trait]
pub trait DapLocator: Send + Sync {
    fn name(&self) -> SharedString;
    /// Determines whether this locator can generate debug target for given task.
    async fn create_scenario(
        &self,
        build_config: &TaskTemplate,
        resolved_label: &str,
        adapter: &DebugAdapterName,
    ) -> Option<DebugScenario>;

    async fn run(
        &self,
        build_config: SpawnInTerminal,
        executor: BackgroundExecutor,
    ) -> Result<DebugRequest>;
}

#[derive(Default)]
struct DapRegistryState {
    adapters: BTreeMap<DebugAdapterName, Arc<dyn DebugAdapter>>,
    locators: FxHashMap<SharedString, Arc<dyn DapLocator>>,
    extension_adapters: HashSet<DebugAdapterName>,
    extension_locators: HashSet<SharedString>,
}

#[derive(Clone, Default)]
/// Stores available debug adapters.
pub struct DapRegistry(Arc<RwLock<DapRegistryState>>);
impl Global for DapRegistry {}

impl DapRegistry {
    pub fn global(cx: &mut App) -> &mut Self {
        cx.default_global::<Self>()
    }

    pub fn add_adapter(&self, adapter: Arc<dyn DebugAdapter>) {
        let name = adapter.name();
        let mut state = self.0.write();
        state.extension_adapters.remove(&name);
        let _previous_value = state.adapters.insert(name, adapter);
    }

    pub fn add_locator(&self, locator: Arc<dyn DapLocator>) {
        let name = locator.name();
        let mut state = self.0.write();
        state.extension_locators.remove(&name);
        state.locators.insert(name, locator);
    }

    pub fn remove_adapter(&self, name: &str) {
        self.0.write().adapters.remove(name);
    }

    pub fn remove_locator(&self, locator: &str) {
        self.0.write().locators.remove(locator);
    }

    /// Registers an adapter provided by an extension. A built-in adapter with
    /// the same name wins: extensions that predate a built-in (such as the C#
    /// extension's `netcoredbg`) would otherwise silently replace it, since
    /// extensions load after the built-ins.
    pub fn add_extension_adapter(&self, adapter: Arc<dyn DebugAdapter>) {
        let name = adapter.name();
        let mut state = self.0.write();
        if state.adapters.contains_key(&name) && !state.extension_adapters.contains(&name) {
            log::info!("Using the built-in `{name}` debug adapter instead of the extension's");
            return;
        }
        state.extension_adapters.insert(name.clone());
        state.adapters.insert(name, adapter);
    }

    pub fn remove_extension_adapter(&self, name: &str) {
        let mut state = self.0.write();
        if state.extension_adapters.remove(name) {
            state.adapters.remove(name);
        }
    }

    /// Registers a locator provided by an extension, unless a built-in locator
    /// already has that name. See [`Self::add_extension_adapter`].
    pub fn add_extension_locator(&self, locator: Arc<dyn DapLocator>) {
        let name = locator.name();
        let mut state = self.0.write();
        if state.locators.contains_key(&name) && !state.extension_locators.contains(&name) {
            log::info!("Using the built-in `{name}` debug locator instead of the extension's");
            return;
        }
        state.extension_locators.insert(name.clone());
        state.locators.insert(name, locator);
    }

    pub fn remove_extension_locator(&self, name: &str) {
        let mut state = self.0.write();
        if state.extension_locators.remove(name) {
            state.locators.remove(name);
        }
    }

    pub fn adapter_language(&self, adapter_name: &str) -> Option<LanguageName> {
        self.adapter(adapter_name)
            .and_then(|adapter| adapter.adapter_language_name())
    }

    pub fn adapters_schema(&self) -> task::AdapterSchemas {
        let mut schemas = vec![];

        let adapters = &self.0.read().adapters;

        for (name, adapter) in adapters.into_iter() {
            schemas.push(AdapterSchema {
                adapter: name.clone().into(),
                schema: adapter.dap_schema(),
            });
        }

        AdapterSchemas(schemas)
    }

    pub fn locators(&self) -> FxHashMap<SharedString, Arc<dyn DapLocator>> {
        self.0.read().locators.clone()
    }

    pub fn adapter(&self, name: &str) -> Option<Arc<dyn DebugAdapter>> {
        self.0.read().adapters.get(name).cloned()
    }

    pub fn enumerate_adapters<B: FromIterator<DebugAdapterName>>(&self) -> B {
        self.0.read().adapters.keys().cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FakeAdapter;

    #[test]
    fn built_in_adapters_win_over_extension_adapters() {
        let registry = DapRegistry::default();
        let name = FakeAdapter::ADAPTER_NAME;

        registry.add_adapter(Arc::new(FakeAdapter::new()));
        registry.add_extension_adapter(Arc::new(FakeAdapter::new()));
        assert!(!registry.0.read().extension_adapters.contains(name));

        // Unloading the extension must not take the built-in with it.
        registry.remove_extension_adapter(name);
        assert!(registry.adapter(name).is_some());

        registry.remove_adapter(name);
        registry.add_extension_adapter(Arc::new(FakeAdapter::new()));
        assert!(registry.adapter(name).is_some());
        registry.remove_extension_adapter(name);
        assert!(registry.adapter(name).is_none());
    }
}
