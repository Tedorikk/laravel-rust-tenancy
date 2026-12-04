//! Running code as a tenant, and reading the current tenant.

use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use laravel::config::database::ConnectionConfig;
use laravel::db::{self, Driver};

use crate::config::{Mode, TenancyConfig, config};
use crate::tenant::{Tenant, central};

tokio::task_local! {
    static CURRENT: Arc<Tenant>;
}

/// The context key that carries the tenant ID into logs and queued jobs.
pub const CONTEXT_KEY: &str = "tenant";

/// The tenant the current code runs as, if any.
pub fn current() -> Option<Arc<Tenant>> {
    CURRENT.try_with(Arc::clone).ok()
}

/// The current tenant's ID. Also works in tasks started with `laravel::task::spawn`, which keep
/// the request's context.
pub fn id() -> Option<String> {
    current()
        .map(|tenant| tenant.id.clone())
        .or_else(|| laravel::context::get::<String>(CONTEXT_KEY))
}

/// The current tenant's ID, or a 500 error when no tenant is active. Handy for shared-database
/// filters, such as `Project::tenant_id.eq(tenancy::id_or_fail()?)`.
pub fn id_or_fail() -> laravel::Result<String> {
    id().ok_or_else(|| {
        laravel::abort_with(500, "No tenant is active. Put the route behind `InitializeTenancy`.")
    })
}

/// Whether code currently runs as a tenant.
pub fn initialized() -> bool {
    current().is_some()
}

/// Run `future` as `tenant`.
///
/// The tenant becomes [`current`]. In database mode, the tenant's connection becomes the default
/// for every query inside `future`, including model queries and migrations, and the central
/// connection stays reachable through [`crate::tenant::central`].
pub async fn run_as<F: Future>(tenant: Tenant, future: F) -> laravel::Result<F::Output> {
    let config = config();
    let tenant = Arc::new(tenant);

    if config.mode() == Mode::Database {
        let name = ensure_connection(&tenant, &config)?;
        return Ok(CURRENT.scope(tenant, db::using_connection(name, future)).await);
    }

    Ok(CURRENT.scope(tenant, future).await)
}

/// Run `callback` once for every tenant, one after another, as that tenant.
pub async fn run_for_each<F, Fut>(mut callback: F) -> laravel::Result<()>
where
    F: FnMut(Tenant) -> Fut,
    Fut: Future<Output = laravel::Result<()>>,
{
    for tenant in crate::tenant::all().await? {
        let future = callback(tenant.clone());
        run_as(tenant, future).await??;
    }
    Ok(())
}

static REGISTERING: Mutex<()> = Mutex::new(());

/// The tenant's database URL, built from `TENANCY_DATABASE_URL`.
pub fn database_url(tenant: &Tenant) -> String {
    database_url_with(tenant, &config())
}

fn database_url_with(tenant: &Tenant, config: &TenancyConfig) -> String {
    config
        .database_url
        .replace("{database}", &tenant.database_name_with(config))
        .replace("{tenant}", &tenant.id)
}

/// Register the tenant's connection if it isn't registered yet, and return its name.
pub fn ensure_connection(tenant: &Tenant, config: &TenancyConfig) -> laravel::Result<String> {
    let name = tenant.connection_name();
    let manager = db::manager();
    let _guard = REGISTERING.lock().unwrap_or_else(PoisonError::into_inner);
    if !manager.connection_names().contains(&name) {
        let mut connection = ConnectionConfig::new(database_url_with(tenant, config));
        connection.max_connections = config.max_connections.max(1);
        manager.add_connection(name.clone(), connection);
    }
    Ok(name)
}

/// Forget the tenant's connection and close its pools, such as after deleting its database.
pub fn forget_connection(tenant: &Tenant) {
    let manager = db::manager();
    let name = tenant.connection_name();
    manager.disconnect(&name);
    manager.remove_connection(&name);
}

/// Create the tenant's database if it doesn't exist.
///
/// SQLite creates its file on first use when the URL ends in `mode=rwc`, so this only creates the
/// parent directory. PostgreSQL and MySQL run `CREATE DATABASE` on the central connection when
/// `TENANCY_CREATE_DATABASE` is on; the database user needs permission to create databases.
pub async fn create_database(tenant: &Tenant) -> laravel::Result<()> {
    let config = config();
    if config.mode() != Mode::Database {
        return Ok(());
    }

    let url = database_url_with(tenant, &config);
    if url.starts_with("sqlite:") {
        if let Some(path) = sqlite_path(&url)
            && let Some(parent) = path.parent()
        {
            std::fs::create_dir_all(parent)
                .map_err(|error| laravel::Error::from(error).context(format!("creating {}", parent.display())))?;
        }
        return Ok(());
    }

    if !config.create_database {
        return Ok(());
    }

    let name = tenant.database_name_with(&config);
    if !crate::tenant::is_valid_key(&name) {
        return Err(laravel::abort_with(422, format!("`{name}` isn't a valid database name.")));
    }

    let central = central()?;
    let sql = match central.driver() {
        Driver::Postgres => {
            let exists = db::query!(central, "SELECT 1 FROM pg_database WHERE datname = {name}")
                .scalar::<i32>()
                .await?
                .is_some();
            if exists {
                return Ok(());
            }
            format!("CREATE DATABASE \"{name}\"")
        }
        Driver::MySql | Driver::MariaDb => format!("CREATE DATABASE IF NOT EXISTS `{name}`"),
        Driver::Sqlite => return Ok(()),
    };

    // The name was validated above, so it can't break out of the quotes.
    central.query(db::sqlx::AssertSqlSafe(sql)).statement().await?;
    Ok(())
}

/// The file of a `sqlite:` URL, resolved against the app's base path.
pub(crate) fn sqlite_path(url: &str) -> Option<PathBuf> {
    let rest = url.strip_prefix("sqlite://").or_else(|| url.strip_prefix("sqlite:"))?;
    let path = rest.split('?').next()?;
    if path.is_empty() || path == ":memory:" {
        return None;
    }
    let path = PathBuf::from(path);
    Some(if path.is_absolute() {
        path
    } else {
        laravel::config().app.base_path.join(path)
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn sqlite_paths_are_parsed() {
        let path = |url: &str| {
            url.strip_prefix("sqlite://")
                .and_then(|rest| rest.split('?').next())
                .map(str::to_owned)
        };
        assert_eq!(path("sqlite:///tmp/t/acme.sqlite?mode=rwc").as_deref(), Some("/tmp/t/acme.sqlite"));
        assert_eq!(path("sqlite://storage/tenants/acme.sqlite").as_deref(), Some("storage/tenants/acme.sqlite"));
    }
}
