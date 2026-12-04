//! Multi-tenancy for [Laravel Rust](https://laravel.com/rust).
//!
//! - Identify the tenant by subdomain, custom domain, path, or header.
//! - Keep each tenant in its own database, or share one database with a `tenant_id` column.
//! - Run queued jobs and console code as a tenant.
//! - Manage tenants with `tenants:create`, `tenants:list`, `tenants:migrate`, and `tenants:delete`.
//!
//! Register the provider in `src/app.rs`, passing the migrations that run on every tenant's
//! database:
//!
//! ```ignore
//! laravel::db::migrations!(fn tenant_migrations = "database/migrations/tenant");
//!
//! Application::configure()
//!     .with_providers(|providers| {
//!         providers.add(tenancy::TenancyServiceProvider::new().tenant_migrations(tenant_migrations()));
//!     })
//! ```

mod commands;
pub mod config;
mod context;
mod middleware;
mod queue;
pub mod tenant;

use laravel::config::{Config, Env};
use laravel::container::{Container, Registrar};
use laravel::db::Migrations;
use laravel::foundation::ServiceProvider;

pub use crate::config::{Identification, Mode, TenancyConfig};
pub use crate::context::{
    CONTEXT_KEY, create_database, current, database_url, ensure_connection, forget_connection, id,
    id_or_fail, initialized, run_as, run_for_each,
};
pub use crate::middleware::{CurrentTenant, InitializeTenancy, PreventAccessFromTenantDomains, identify};
pub use crate::queue::{for_tenant, tenant_aware};
pub use crate::tenant::{NewTenant, Tenant, central, find, find_by_domain, find_or_fail};

laravel::db::migrations!(fn central_migrations = "database/migrations");

/// The migrations that run on each tenant's database, given to
/// [`TenancyServiceProvider::tenant_migrations`].
#[derive(Clone, Debug, Default)]
pub struct TenantMigrations(pub Migrations);

/// Registers the tenancy config, the central `tenants` migration, the tenant migrations, and the
/// `tenants:*` commands.
#[derive(Clone, Debug, Default)]
pub struct TenancyServiceProvider {
    tenant_migrations: Migrations,
}

impl TenancyServiceProvider {
    pub fn new() -> Self {
        Self::default()
    }

    /// The migrations to run on every tenant's database, usually from
    /// `laravel::db::migrations!(fn tenant_migrations = "database/migrations/tenant")`.
    pub fn tenant_migrations(mut self, migrations: Migrations) -> Self {
        self.tenant_migrations.add(migrations);
        self
    }
}

impl ServiceProvider for TenancyServiceProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        config.discover(env!("CARGO_CRATE_NAME"), env);
    }

    fn register(&self, app: &mut Registrar) {
        app.migrations().add(central_migrations());

        let migrations = self.tenant_migrations.clone();
        app.singleton(move |_app| {
            let migrations = migrations.clone();
            async move { Ok(TenantMigrations(migrations)) }
        });

        app.discover(env!("CARGO_CRATE_NAME"));
    }

    async fn boot(&self, app: &Container) -> laravel::Result<()> {
        app.config()
            .section::<TenancyConfig>()
            .validate()
            .map_err(|message| laravel::abort_with(500, format!("Tenancy is misconfigured: {message}")))
    }
}

/// Create a tenant: insert its row, then create its database (in database mode).
///
/// Run the tenant migrations afterwards with `tenants:migrate --tenant <id>`, or use the
/// `tenants:create` command, which does both.
pub async fn create(tenant: NewTenant) -> laravel::Result<Tenant> {
    let tenant = crate::tenant::insert(tenant).await?;
    if let Err(error) = create_database(&tenant).await {
        // Don't leave a tenant row without a database behind.
        let _ = crate::tenant::delete(&tenant.id).await;
        return Err(error);
    }
    Ok(tenant)
}
