//! The `TenancyConfig` section, read from `TENANCY_*` environment variables.

use laravel::config::Section;

/// How the tenancy middleware finds the tenant for a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Identification {
    /// `acme.example.com` is tenant `acme`, when `example.com` is a central domain.
    Subdomain,
    /// The full host is looked up in the `domain` column, such as `acme.co.id`.
    Domain,
    /// Subdomains of a central domain by ID, any other host by its `domain` column.
    DomainOrSubdomain,
    /// The first path segment, such as `/acme/dashboard`.
    Path,
    /// A request header, `X-Tenant` by default. Useful for APIs and mobile apps.
    Header,
}

impl Identification {
    fn parse(value: &str) -> Option<Self> {
        Some(match value.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "subdomain" => Self::Subdomain,
            "domain" => Self::Domain,
            "domain_or_subdomain" => Self::DomainOrSubdomain,
            "path" => Self::Path,
            "header" => Self::Header,
            _ => return None,
        })
    }
}

/// Where tenant data lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Every tenant has its own database. Queries inside a tenant run on that database.
    Database,
    /// All tenants share one database and you filter rows by a `tenant_id` column.
    Single,
}

/// Tenancy settings. Override any field in `src/app.rs` with
/// `config.section_mut::<TenancyConfig>()`.
#[derive(Debug, Clone, Section)]
pub struct TenancyConfig {
    /// `subdomain`, `domain`, `domain_or_subdomain`, `path`, or `header`.
    #[env("TENANCY_IDENTIFICATION", default = "subdomain")]
    pub identification: String,

    /// Hosts that belong to the central app rather than a tenant, comma separated.
    /// When empty, the host of `APP_URL` is used.
    #[env("TENANCY_CENTRAL_DOMAINS", separator = ",")]
    pub central_domains: Vec<String>,

    /// The header read when `identification` is `header`.
    #[env("TENANCY_HEADER", default = "X-Tenant")]
    pub header: String,

    /// `database` (one database per tenant) or `single` (shared database).
    #[env("TENANCY_MODE", default = "database")]
    pub mode: String,

    /// The connection that holds the `tenants` table. Defaults to the app's default connection.
    #[env("TENANCY_CENTRAL_CONNECTION")]
    pub central_connection: Option<String>,

    /// URL template for tenant databases. `{database}` is replaced with the tenant's
    /// database name and `{tenant}` with its ID.
    #[env(
        "TENANCY_DATABASE_URL",
        default = "sqlite://storage/tenants/{database}.sqlite?mode=rwc"
    )]
    pub database_url: String,

    /// Prefix for generated database names: tenant `acme` uses `tenant_acme`.
    #[env("TENANCY_DATABASE_PREFIX", default = "tenant_")]
    pub database_prefix: String,

    /// Pool size of each tenant connection. Keep it small: every active tenant has a pool.
    #[env("TENANCY_MAX_CONNECTIONS", default = 5)]
    pub max_connections: u32,

    /// Run `CREATE DATABASE` on PostgreSQL and MySQL when a tenant is created.
    #[env("TENANCY_CREATE_DATABASE", default = true)]
    pub create_database: bool,
}

impl TenancyConfig {
    /// The parsed identification strategy. Invalid values are rejected when the app boots.
    pub fn identification(&self) -> Identification {
        Identification::parse(&self.identification).unwrap_or(Identification::Subdomain)
    }

    /// The parsed storage mode. Invalid values are rejected when the app boots.
    pub fn mode(&self) -> Mode {
        match self.mode.trim().to_ascii_lowercase().as_str() {
            "single" | "shared" => Mode::Single,
            _ => Mode::Database,
        }
    }

    /// The central domains, falling back to the host of `APP_URL`.
    pub fn central_domains(&self) -> Vec<String> {
        let domains: Vec<String> = self
            .central_domains
            .iter()
            .map(|domain| domain.trim().to_ascii_lowercase())
            .filter(|domain| !domain.is_empty())
            .collect();
        if !domains.is_empty() {
            return domains;
        }

        host_of(&laravel::config().app.url).map(|host| vec![host]).unwrap_or_default()
    }

    /// Check the settings, returning a description of the first problem.
    pub(crate) fn validate(&self) -> Result<(), String> {
        if Identification::parse(&self.identification).is_none() {
            return Err(format!(
                "TENANCY_IDENTIFICATION is `{}`; use subdomain, domain, domain_or_subdomain, path, or header",
                self.identification
            ));
        }
        if !matches!(
            self.mode.trim().to_ascii_lowercase().as_str(),
            "database" | "single" | "shared"
        ) {
            return Err(format!("TENANCY_MODE is `{}`; use database or single", self.mode));
        }
        if self.mode() == Mode::Database && !self.database_url.contains("{database}") {
            return Err("TENANCY_DATABASE_URL must contain `{database}`".into());
        }
        Ok(())
    }
}

/// The host of a URL without scheme, credentials, port, or path.
pub(crate) fn host_of(url: &str) -> Option<String> {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next()?;
    let host = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
    let host = host.split(':').next()?.trim().to_ascii_lowercase();
    (!host.is_empty()).then_some(host)
}

/// The current tenancy settings.
pub fn config() -> TenancyConfig {
    laravel::config().section::<TenancyConfig>().clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_are_extracted_from_urls() {
        assert_eq!(host_of("http://localhost:8000").as_deref(), Some("localhost"));
        assert_eq!(host_of("https://user:pw@App.Test/x").as_deref(), Some("app.test"));
        assert_eq!(host_of("example.com").as_deref(), Some("example.com"));
    }

    #[test]
    fn identification_values_parse() {
        assert_eq!(Identification::parse("domain-or-subdomain"), Some(Identification::DomainOrSubdomain));
        assert_eq!(Identification::parse("Header"), Some(Identification::Header));
        assert_eq!(Identification::parse("cookie"), None);
    }
}
