# laravel-tenancy-kit

[![crates.io](https://img.shields.io/crates/v/laravel-tenancy-kit.svg)](https://crates.io/crates/laravel-tenancy-kit) [![docs.rs](https://docs.rs/laravel-tenancy-kit/badge.svg)](https://docs.rs/laravel-tenancy-kit)

Multi-tenancy for [Laravel Rust](https://laravel.com/rust) (`laravel-rust` 0.2). The concept is similar to `stancl/tenancy` for Laravel PHP, but written against the Laravel Rust API.

- **Tenant identification**: subdomain (`acme.sporta.id`), custom domain (`acme.co.id`), either of the two, path (`/acme/...`), or header (`X-Tenant`).
- **Two storage modes**:
  - `database`: one database per tenant. Every query inside a tenant request (raw `db::query!`, query builder, models, migrations) is automatically routed to that tenant's database.
  - `single`: all tenants share one database, and data is filtered by a `tenant_id` column.
- **Queued jobs** automatically run as the tenant that dispatched them.
- **Commands**: `tenants:create`, `tenants:list`, `tenants:migrate`, `tenants:delete`.

## Installation

```bash
cargo add laravel-tenancy-kit
```

The library is imported as `tenancy` (for example `use tenancy::InitializeTenancy;`).

Register the provider in `src/app.rs`, together with the migrations to run on every tenant database:

```rust
use laravel::Application;

laravel::db::migrations!(fn tenant_migrations = "database/migrations/tenant");

pub fn configure() -> laravel::foundation::ApplicationBuilder {
    Application::configure()
        .with_providers(|providers| {
            providers.add(
                tenancy::TenancyServiceProvider::new().tenant_migrations(tenant_migrations()),
            );
        })
        // ...
}
```

Add `database/migrations/tenant` to `build.rs` so new migration files are picked up:

```rust
fn main() {
    println!("cargo::rerun-if-changed=database/migrations");
    println!("cargo::rerun-if-changed=database/migrations/tenant");
}
```

Then create the `tenants` table in the central database:

```bash
laravel migrate
```

## Configuration (`.env`)

| Variable | Default | Description |
| --- | --- | --- |
| `TENANCY_IDENTIFICATION` | `subdomain` | `subdomain`, `domain`, `domain_or_subdomain`, `path`, `header` |
| `TENANCY_CENTRAL_DOMAINS` | host of `APP_URL` | Comma-separated domains that belong to the central app |
| `TENANCY_HEADER` | `X-Tenant` | Header used in `header` mode |
| `TENANCY_MODE` | `database` | `database` or `single` |
| `TENANCY_CENTRAL_CONNECTION` | default connection | Connection that holds the `tenants` table |
| `TENANCY_DATABASE_URL` | `sqlite://storage/tenants/{database}.sqlite?mode=rwc` | Tenant database URL template |
| `TENANCY_DATABASE_PREFIX` | `tenant_` | Tenant `acme` → database `tenant_acme` |
| `TENANCY_MAX_CONNECTIONS` | `5` | Pool size per tenant |
| `TENANCY_CREATE_DATABASE` | `true` | Run `CREATE DATABASE` on PostgreSQL/MySQL |

Example for PostgreSQL:

```ini
APP_URL=https://sporta.id
TENANCY_CENTRAL_DOMAINS=sporta.id,localhost
TENANCY_DATABASE_URL=postgres://app:secret@127.0.0.1/{database}
```

Invalid configuration (for example `TENANCY_IDENTIFICATION=cookie`) makes the application fail to start, so mistakes surface at deploy time rather than on a request.

> In production, Laravel only serves the `APP_URL` host and its subdomains. If tenants use their own domains, add those domains to the trusted hosts (see the Laravel Rust middleware docs).

## Routes

Apply `InitializeTenancy` only to tenant routes. Central routes (landing page, sign-up, admin) can use `PreventAccessFromTenantDomains`:

```rust
use laravel::prelude::*;
use tenancy::{CurrentTenant, InitializeTenancy, PreventAccessFromTenantDomains};

pub fn routes(route: &mut Router) {
    route.middleware(PreventAccessFromTenantDomains).group(|route| {
        route.get("/", home::show);
        route.get("/signup", signup::create);
    });

    route.middleware(InitializeTenancy).group(|route| {
        route.get("/dashboard", dashboard::show);
        route.get("/participants", participants::index);
    });
}

pub async fn show(tenant: CurrentTenant) -> String {
    format!("Welcome to {}", tenant.name.as_deref().unwrap_or(&tenant.id))
}
```

Unknown tenants get a `404`. Inside tenant routes, `Participant::query()...` and `db::query!(...)` run on the tenant database automatically. The central database is still reachable through `tenancy::central()?`.

## `single` mode (one shared database)

Add a `tenant_id` column to tenant-owned tables, then filter by the current tenant:

```rust
let participants = Participant::query()
    .filter(Participant::tenant_id.eq(tenancy::id_or_fail()?))
    .get()
    .await?;
```

Laravel Rust has no *global scopes* yet, so this filter must be added to every query. If a single query misses it, data can leak between tenants. If data isolation matters, use `database` mode.

## Queued jobs

```rust
use laravel::queue::{IntoMiddleware, Queueable, job};

#[derive(Queueable)]
pub struct SendBibEmail { pub participant_id: i64 }

#[job]
impl SendBibEmail {
    fn middleware(&self) -> impl IntoMiddleware {
        tenancy::tenant_aware        // run as the dispatching tenant
        // or: tenancy::for_tenant(self.tenant_id.clone())
    }

    async fn handle(self) -> laravel::Result<()> {
        // queries here run on the tenant database
        Ok(())
    }
}
```

## Running code as a tenant

```rust
let tenant = tenancy::find_or_fail("acme").await?;
let total = tenancy::run_as(tenant, async {
    db::query!("SELECT COUNT(*) FROM participants").scalar::<i64>().await
}).await??;

tenancy::run_for_each(|tenant| async move {
    // runs once for every tenant
    Ok(())
}).await?;
```

Other helpers: `tenancy::current()`, `tenancy::id()`, `tenancy::initialized()`.

## Commands

```bash
laravel tenants:create acme --name "Acme Run" --domain acme.co.id --data '{"plan":"pro"}'
laravel tenants:list
laravel tenants:migrate              # all tenants
laravel tenants:migrate --tenant acme
laravel tenants:delete acme --force  # deletes the tenant row, not its database
```

Or from code: `tenancy::create(NewTenant::new("acme").name("Acme Run")).await?`. This creates the tenant row and its database; afterwards run `tenants:migrate --tenant acme`.

Tenant IDs may only contain lowercase letters, digits, `-` and `_`, because they are used in subdomains and database names.

## Current limitations

- Tenant lookup hits the central database on every request (no caching yet).
- Cache, storage and sessions are not separated per tenant yet. Only the database and jobs are.
- `tenants:delete` does not drop the tenant database.
- Code run with plain `tokio::spawn` does not carry the tenant. Use `laravel::task::spawn`, which keeps the tenant ID available through `tenancy::id()`.

## Testing

```bash
cargo test
```

There are 19 tests: 7 unit tests and 12 integration tests. The integration tests run a real Laravel Rust application on SQLite and cover subdomain, domain, path and header identification, data isolation between tenants, `single` mode, queued jobs, every command, and config validation.
