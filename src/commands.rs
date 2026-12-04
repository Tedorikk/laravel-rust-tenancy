//! `tenants:*` console commands.

use laravel::console::{Console, command};
use laravel::container::Inject;
use serde_json::Value;

use crate::TenantMigrations;
use crate::config::{Mode, config};
use crate::context::{database_url, run_as};
use crate::tenant::{self, NewTenant, Tenant};

/// List every tenant.
#[command("tenants:list")]
pub async fn list(console: &mut Console) -> laravel::Result<()> {
    let tenants = tenant::all().await?;
    if tenants.is_empty() {
        console.info("No tenants yet. Create one with `tenants:create <id>`.");
        return Ok(());
    }

    let database_mode = config().mode() == Mode::Database;
    let rows: Vec<[String; 4]> = tenants
        .iter()
        .map(|tenant| {
            [
                tenant.id.clone(),
                tenant.name.clone().unwrap_or_default(),
                tenant.domain.clone().unwrap_or_default(),
                if database_mode { tenant.database_name() } else { "(shared)".into() },
            ]
        })
        .collect();
    console.table(["ID", "Name", "Domain", "Database"], rows);
    Ok(())
}

/// Create a tenant, create its database, and run the tenant migrations.
#[command("tenants:create")]
#[allow(clippy::too_many_arguments)]
pub async fn create(
    /// The tenant's ID, used in its subdomain, such as `acme`.
    id: String,
    /// A display name.
    #[arg(long)]
    name: Option<String>,
    /// A custom domain, such as `acme.co.id`.
    #[arg(long)]
    domain: Option<String>,
    /// The database name. Defaults to the prefix plus the ID.
    #[arg(long)]
    database: Option<String>,
    /// Extra data as a JSON object, such as '{"plan":"pro"}'.
    #[arg(long)]
    data: Option<String>,
    /// Don't run the tenant migrations.
    #[arg(long)]
    no_migrate: bool,
    console: &mut Console,
    migrations: Inject<TenantMigrations>,
) -> laravel::Result<()> {
    let mut new = NewTenant::new(id);
    new.name = name;
    new.domain = domain.map(|domain| domain.to_ascii_lowercase());
    new.database = database;
    if let Some(data) = data {
        let value: Value = serde_json::from_str(&data)
            .map_err(|error| laravel::abort_with(422, format!("--data isn't valid JSON: {error}")))?;
        new.data = Some(value);
    }

    let tenant = crate::create(new).await?;
    console.success(format!("Tenant `{}` created.", tenant.id));

    if config().mode() == Mode::Database && !no_migrate {
        let ran = migrate_tenant(&tenant, &migrations, console).await?;
        console.info(format!("Ran {ran} tenant migration(s) for `{}`.", tenant.id));
    }
    Ok(())
}

/// Run the tenant migrations on every tenant's database, or on one with --tenant.
#[command("tenants:migrate")]
pub async fn migrate(
    /// Only migrate this tenant.
    #[arg(long)]
    tenant: Option<String>,
    console: &mut Console,
    migrations: Inject<TenantMigrations>,
) -> laravel::Result<()> {
    if config().mode() != Mode::Database {
        console.info("TENANCY_MODE is `single`: tenant tables live in the central database, so run `migrate` instead.");
        return Ok(());
    }

    let tenants = match tenant {
        Some(id) => vec![tenant::find_or_fail(&id).await?],
        None => tenant::all().await?,
    };
    for tenant in &tenants {
        crate::context::create_database(tenant).await?;
        let ran = migrate_tenant(tenant, &migrations, console).await?;
        console.info(format!("`{}`: {ran} migration(s) ran.", tenant.id));
    }
    console.success(format!("Migrated {} tenant(s).", tenants.len()));
    Ok(())
}

/// Delete a tenant's row. Its database is kept unless you delete it yourself.
#[command("tenants:delete")]
pub async fn delete(
    /// The tenant's ID.
    id: String,
    /// Delete without asking.
    #[arg(long)]
    force: bool,
    console: &mut Console,
) -> laravel::Result<u8> {
    let tenant = tenant::find_or_fail(&id).await?;
    if !force && !console.confirm(format!("Delete tenant `{id}`?")).default(false).await? {
        console.info("Cancelled.");
        return Ok(1);
    }

    tenant::delete(&tenant.id).await?;
    crate::context::forget_connection(&tenant);
    console.success(format!("Tenant `{id}` deleted."));
    if config().mode() == Mode::Database {
        console.info(format!("Its database was kept: {}", redact(&database_url(&tenant))));
    }
    Ok(0)
}

async fn migrate_tenant(
    tenant: &Tenant,
    migrations: &TenantMigrations,
    console: &mut Console,
) -> laravel::Result<usize> {
    let migrations = migrations.0.clone();
    let tenant_id = tenant.id.clone();
    let mut names = Vec::new();
    let ran = run_as(tenant.clone(), async {
        let connection = laravel::db::connection(&tenant.connection_name())?;
        let migrator = laravel_database::db::migrations::Migrator {
            connection,
            migrations: &migrations,
        };
        migrator.migrate(|name| names.push(name.to_owned())).await
    })
    .await??;
    for name in names {
        console.line(format!("  {tenant_id}: {name}"));
    }
    Ok(ran)
}

/// Hide a URL's password before printing it.
fn redact(url: &str) -> String {
    match (url.find("://"), url.rfind('@')) {
        (Some(scheme), Some(at)) if at > scheme => {
            let credentials = &url[scheme + 3..at];
            match credentials.split_once(':') {
                Some((user, _)) => format!("{}{user}:***{}", &url[..scheme + 3], &url[at..]),
                None => url.to_owned(),
            }
        }
        _ => url.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn passwords_are_redacted() {
        assert_eq!(super::redact("postgres://app:secret@db/x"), "postgres://app:***@db/x");
        assert_eq!(super::redact("sqlite://a.sqlite"), "sqlite://a.sqlite");
    }
}
