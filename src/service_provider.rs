use laravel::config::{Config, Env};
use laravel::container::{Container, Registrar};
use laravel::foundation::ServiceProvider;
use laravel::http::{IntoResponse, Json};
use laravel::time::ToSpan;

use crate::{Error, InventoryConfig, Outbox};

laravel::db::migrations!(pub(crate) fn migrations = "database/migrations");

/// Registers inventory: the `inventory_*` migrations, `inventory:sweep` every minute, the outbox
/// publisher every second, and renders the package's refusals as JSON for a request that expects
/// it. Booting fails, with an error that names what to fix, for settings out of range.
///
/// ```no_run
/// use laravel::Application;
/// use laravel_inventory::prelude::*;
///
/// let app = Application::configure().with_providers(|providers| {
///     providers.add(InventoryServiceProvider::new());
/// });
/// # let _ = app;
/// ```
#[derive(Clone, Debug, Default)]
pub struct InventoryServiceProvider;

impl InventoryServiceProvider {
    /// The provider.
    ///
    /// ```
    /// let provider = laravel_inventory::InventoryServiceProvider::new();
    /// ```
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl ServiceProvider for InventoryServiceProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        config.discover(env!("CARGO_CRATE_NAME"), env);
    }

    fn register(&self, app: &mut Registrar) {
        app.migrations().add(migrations());
        // A refusal tells a JSON client what it is and why, in plain words, and leaves the
        // developer's message, which names the calls to make, to the log.
        app.errors().render(|refusal: &Error, request, status| {
            if status.is_server_error() {
                return None;
            }
            tracing::debug!(error = refusal.code(), "{refusal}");
            request
                .expects_json()
                .then(|| (status, Json(refusal.body())).into_response())
        });
        crate::console::register(app);
        app.ticks()
            .every(1.second(), async || Outbox::publish().await.map(drop))
            .name("inventory:outbox");
    }

    async fn boot(&self, app: &Container) -> laravel::Result<()> {
        app.config().section::<InventoryConfig>().check()?;
        Ok(())
    }
}
