//! Tenants and the `tenants` table on the central connection.

use laravel::db::{self, AnyConnection};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::{TenancyConfig, config};

/// One tenant, a row of the central `tenants` table.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, db::FromRow)]
pub struct Tenant {
    /// The tenant's key, such as `acme`. Used in subdomains, paths, and headers.
    pub id: String,
    /// A display name.
    pub name: Option<String>,
    /// A custom domain, such as `acme.co.id`.
    pub domain: Option<String>,
    /// The tenant's database name. When empty, the configured prefix plus the ID is used.
    #[db(rename = "database_name")]
    pub database: Option<String>,
    /// Free-form data, such as a plan or settings.
    #[db(json)]
    pub data: Option<Value>,
}

impl Tenant {
    /// The database name used for this tenant.
    pub fn database_name(&self) -> String {
        self.database_name_with(&config())
    }

    pub(crate) fn database_name_with(&self, config: &TenancyConfig) -> String {
        self.database
            .clone()
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| format!("{}{}", config.database_prefix, self.id.replace('-', "_")))
    }

    /// The name the tenant's connection is registered under.
    pub fn connection_name(&self) -> String {
        format!("tenant:{}", self.id)
    }

    /// Read one value from `data`, such as `tenant.get::<String>("plan")`.
    pub fn get<T: serde::de::DeserializeOwned>(&self, key: &str) -> Option<T> {
        let value = self.data.as_ref()?.get(key)?.clone();
        serde_json::from_value(value).ok()
    }
}

/// The values for a new tenant.
#[derive(Clone, Debug, Default)]
pub struct NewTenant {
    pub id: String,
    pub name: Option<String>,
    pub domain: Option<String>,
    pub database: Option<String>,
    pub data: Option<Value>,
}

impl NewTenant {
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            ..Self::default()
        }
    }

    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    pub fn domain(mut self, domain: impl Into<String>) -> Self {
        self.domain = Some(domain.into().to_ascii_lowercase());
        self
    }

    pub fn database(mut self, database: impl Into<String>) -> Self {
        self.database = Some(database.into());
        self
    }

    pub fn data(mut self, data: Value) -> Self {
        self.data = Some(data);
        self
    }
}

/// Whether `value` is safe as a tenant ID or database name: it goes into subdomains, URLs, and
/// `CREATE DATABASE`, so only lowercase letters, digits, `-`, and `_` are allowed.
pub fn is_valid_key(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 63
        && value
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
        && !value.starts_with('-')
}

/// The name of the connection that holds the `tenants` table.
pub fn central_connection_name() -> String {
    config()
        .central_connection
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| laravel::config().database.default.clone())
}

/// A handle to the central connection, whatever connection is the default right now.
pub fn central() -> laravel::Result<AnyConnection> {
    db::connection(&central_connection_name())
}


/// Find a tenant by ID.
pub async fn find(id: &str) -> laravel::Result<Option<Tenant>> {
    let central = central()?;
    db::query!(central, "SELECT id, name, domain, database_name, data FROM tenants WHERE id = {id}")
        .use_write_connection()
        .select_one_as()
        .await
}

/// Find a tenant by ID, or fail with a 404.
pub async fn find_or_fail(id: &str) -> laravel::Result<Tenant> {
    find(id)
        .await?
        .ok_or_else(|| laravel::abort_with(404, format!("Tenant `{id}` doesn't exist.")))
}

/// Find a tenant by its custom domain.
pub async fn find_by_domain(domain: &str) -> laravel::Result<Option<Tenant>> {
    let central = central()?;
    let domain = domain.to_ascii_lowercase();
    db::query!(central, "SELECT id, name, domain, database_name, data FROM tenants WHERE domain = {domain}")
        .use_write_connection()
        .select_one_as()
        .await
}

/// Every tenant, ordered by ID.
pub async fn all() -> laravel::Result<Vec<Tenant>> {
    let central = central()?;
    db::query!(central, "SELECT id, name, domain, database_name, data FROM tenants ORDER BY id")
        .use_write_connection()
        .select_as()
        .await
}

/// Insert a tenant row. This doesn't create its database; use [`crate::create`] for that.
pub async fn insert(tenant: NewTenant) -> laravel::Result<Tenant> {
    if !is_valid_key(&tenant.id) {
        return Err(laravel::abort_with(
            422,
            format!(
                "The tenant ID `{}` may only contain lowercase letters, digits, `-`, and `_`.",
                tenant.id
            ),
        ));
    }
    if let Some(database) = &tenant.database
        && !is_valid_key(database)
    {
        return Err(laravel::abort_with(
            422,
            format!("The database name `{database}` may only contain lowercase letters, digits, `-`, and `_`."),
        ));
    }
    if find(&tenant.id).await?.is_some() {
        return Err(laravel::abort_with(409, format!("Tenant `{}` already exists.", tenant.id)));
    }

    let central = central()?;
    let NewTenant {
        id,
        name,
        domain,
        database,
        data,
    } = tenant;
    let json = data.as_ref().map(|value| value.to_string());
    let now = laravel::now();
    db::query!(
        central,
        "INSERT INTO tenants (id, name, domain, database_name, data, created_at, updated_at)
         VALUES ({id}, {name}, {domain}, {database}, {json}, {now}, {now})"
    )
    .insert()
    .await?;

    Ok(Tenant {
        id,
        name,
        domain,
        database,
        data,
    })
}

/// Delete a tenant row. Returns whether a row was deleted. The tenant's database is kept.
pub async fn delete(id: &str) -> laravel::Result<bool> {
    let central = central()?;
    let deleted = db::query!(central, "DELETE FROM tenants WHERE id = {id}").delete().await?;
    Ok(deleted > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_validated() {
        assert!(is_valid_key("acme"));
        assert!(is_valid_key("sporta-run_2027"));
        assert!(!is_valid_key("Acme"));
        assert!(!is_valid_key("a.b"));
        assert!(!is_valid_key("x\"; DROP"));
        assert!(!is_valid_key(""));
        assert!(!is_valid_key("-x"));
    }
}
