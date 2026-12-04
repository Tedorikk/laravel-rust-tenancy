use std::path::PathBuf;

use laravel::db;
use laravel::foundation::ApplicationBuilder;
use laravel::http::{Request, StatusCode};
use laravel::queue::{IntoMiddleware, Queueable, job};
use laravel::testing::prelude::*;
use serde_json::json;
use tenancy::{CurrentTenant, InitializeTenancy, NewTenant, PreventAccessFromTenantDomains, TenancyServiceProvider};

laravel::db::migrations!(fn tenant_migrations = "tests/tenant_migrations");

/// A fresh directory for one test's databases.
fn scratch() -> PathBuf {
    tempfile::tempdir().expect("temp dir").keep()
}

fn configure(dir: PathBuf, envs: &[(&str, &str)]) -> ApplicationBuilder {
    let mut all: Vec<(String, String)> = vec![
        ("APP_URL".into(), "http://localhost".into()),
        ("DB_CONNECTION".into(), "sqlite".into()),
        ("DATABASE_URL".into(), format!("sqlite://{}/central.sqlite?mode=rwc", dir.display())),
        (
            "TENANCY_DATABASE_URL".into(),
            format!("sqlite://{}/tenants/{{database}}.sqlite?mode=rwc", dir.display()),
        ),
        ("TENANCY_CENTRAL_DOMAINS".into(), "localhost".into()),
        ("QUEUE_CONNECTION".into(), "sync".into()),
    ];
    for (key, value) in envs {
        all.retain(|(existing, _)| existing != key);
        all.push(((*key).into(), (*value).into()));
    }

    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs(all)
        .with_providers(|providers| {
            providers.add(TenancyServiceProvider::new().tenant_migrations(tenant_migrations()));
        })
        .with_routing(|routing, _| {
            routing.routes(|route| {
                route.middleware(PreventAccessFromTenantDomains).group(|route| {
                    route.get("/", async || "central");
                });
                route.middleware(InitializeTenancy).group(|route| {
                    route.get("/whoami", whoami);
                    route.get("/notes", list_notes);
                    route.get("/notes/add/{body}", add_note);
                    route.get("/notes/queue/{body}", queue_note);
                    route.get("/{tenant}/notes", list_notes);
                });
            });
        })
}

fn database_app() -> Application {
    configure(scratch(), &[]).create()
}

fn header_app() -> Application {
    configure(scratch(), &[("TENANCY_IDENTIFICATION", "header")]).create()
}

fn path_app() -> Application {
    configure(scratch(), &[("TENANCY_IDENTIFICATION", "path")]).create()
}

fn domain_app() -> Application {
    configure(scratch(), &[("TENANCY_IDENTIFICATION", "domain_or_subdomain")]).create()
}

fn single_app() -> Application {
    configure(scratch(), &[("TENANCY_MODE", "single")])
        .with_migrations(tenant_migrations())
        .create()
}

pub async fn whoami(tenant: CurrentTenant) -> String {
    format!("{} {}", tenant.id, tenancy::id().unwrap_or_default())
}

pub async fn list_notes() -> laravel::Result<String> {
    let bodies: Vec<String> = if tenancy::config::config().mode() == tenancy::Mode::Single {
        let tenant = tenancy::id_or_fail()?;
        db::query!("SELECT body FROM notes WHERE tenant_id = {tenant} ORDER BY id")
            .select_as()
            .await?
    } else {
        db::query!("SELECT body FROM notes ORDER BY id").select_as().await?
    };
    Ok(bodies.join(","))
}

pub async fn add_note(request: Request) -> laravel::Result<&'static str> {
    let body = request.path().rsplit('/').next().unwrap_or_default().to_owned();
    let tenant = tenancy::id();
    db::query!("INSERT INTO notes (body, tenant_id) VALUES ({body}, {tenant})")
        .insert()
        .await?;
    Ok("added")
}

pub async fn queue_note(request: Request) -> laravel::Result<&'static str> {
    let body = request.path().rsplit('/').next().unwrap_or_default().to_owned();
    AddNote { body }.dispatch().await?;
    Ok("queued")
}

#[derive(Queueable)]
pub struct AddNote {
    pub body: String,
}

#[job]
impl AddNote {
    fn middleware(&self) -> impl IntoMiddleware {
        tenancy::tenant_aware
    }

    async fn handle(self) -> laravel::Result<()> {
        let body = self.body;
        let tenant = tenancy::id();
        db::query!("INSERT INTO notes (body, tenant_id) VALUES ({body}, {tenant})")
            .insert()
            .await?;
        Ok(())
    }
}

async fn setup(app: &Application, tenants: &[(&str, Option<&str>)]) {
    app.command("migrate --force").await.assert_successful();
    for (id, domain) in tenants {
        let mut command = format!("tenants:create {id} --name {id}-name");
        if let Some(domain) = domain {
            command.push_str(&format!(" --domain {domain}"));
        }
        app.command(&command).await.assert_successful();
    }
}

#[laravel::test(app = database_app)]
async fn tenants_are_created_with_their_own_database(app: Application) {
    setup(&app, &[("acme", None)]).await;

    app.command("tenants:list")
        .await
        .assert_successful()
        .assert_output_contains("acme")
        .assert_output_contains("tenant_acme");

    let tenant = tenancy::find_or_fail("acme").await.unwrap();
    assert_eq!(tenant.name.as_deref(), Some("acme-name"));
    let path = tenancy::database_url(&tenant);
    let file = path.trim_start_matches("sqlite://").split('?').next().unwrap();
    assert!(std::path::Path::new(file).exists(), "tenant database {file} should exist");

    // The tenant migration created `notes` in the tenant database only.
    let count = tenancy::run_as(tenant, async {
        db::query!("SELECT COUNT(*) FROM notes").scalar::<i64>().await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(count, Some(0));
    assert!(db::query!("SELECT COUNT(*) FROM notes").scalar::<i64>().await.is_err());
}

#[laravel::test(app = database_app)]
async fn subdomains_select_the_tenant_and_isolate_its_data(app: Application) {
    setup(&app, &[("acme", None), ("globex", None)]).await;

    app.get("/whoami").header("host", "acme.localhost").await.assert_ok().assert_see("acme acme");

    app.get("/notes/add/hello").header("host", "acme.localhost").await.assert_ok();
    app.get("/notes/add/world").header("host", "acme.localhost").await.assert_ok();
    app.get("/notes/add/other").header("host", "globex.localhost").await.assert_ok();

    let acme = app.get("/notes").header("host", "acme.localhost").await;
    acme.assert_ok();
    assert_eq!(acme.text(), "hello,world");

    let globex = app.get("/notes").header("host", "globex.localhost").await;
    assert_eq!(globex.text(), "other");
}

#[laravel::test(app = database_app)]
async fn unknown_tenants_and_central_hosts_get_404(app: Application) {
    setup(&app, &[("acme", None)]).await;

    app.get("/whoami").header("host", "nope.localhost").await.assert_status(StatusCode::NOT_FOUND);
    app.get("/whoami").await.assert_status(StatusCode::NOT_FOUND);

    app.get("/").await.assert_ok().assert_see("central");
    app.get("/").header("host", "acme.localhost").await.assert_status(StatusCode::NOT_FOUND);
}

#[laravel::test(app = database_app)]
async fn queued_jobs_run_as_the_dispatching_tenant(app: Application) {
    setup(&app, &[("acme", None), ("globex", None)]).await;

    app.get("/notes/queue/from-job").header("host", "acme.localhost").await.assert_ok();

    assert_eq!(app.get("/notes").header("host", "acme.localhost").await.text(), "from-job");
    assert_eq!(app.get("/notes").header("host", "globex.localhost").await.text(), "");
}

#[laravel::test(app = header_app)]
async fn the_header_can_identify_the_tenant(app: Application) {
    setup(&app, &[("acme", None)]).await;

    app.get("/whoami").header("x-tenant", "acme").await.assert_ok().assert_see("acme");
    app.get("/whoami").await.assert_status(StatusCode::NOT_FOUND);
}

#[laravel::test(app = path_app)]
async fn the_path_can_identify_the_tenant(app: Application) {
    setup(&app, &[("acme", None)]).await;

    app.get("/acme/notes").await.assert_ok();
    app.get("/missing/notes").await.assert_status(StatusCode::NOT_FOUND);
}

#[laravel::test(app = domain_app)]
async fn custom_domains_and_subdomains_both_work(app: Application) {
    setup(&app, &[("acme", Some("acme.co.id")), ("globex", None)]).await;

    app.get("/whoami").header("host", "acme.co.id").await.assert_ok().assert_see("acme");
    app.get("/whoami").header("host", "globex.localhost").await.assert_ok().assert_see("globex");
    app.get("/whoami").header("host", "unknown.example").await.assert_status(StatusCode::NOT_FOUND);
}

#[laravel::test(app = single_app)]
async fn the_shared_database_mode_filters_by_tenant_id(app: Application) {
    setup(&app, &[("acme", None), ("globex", None)]).await;

    app.get("/notes/add/a1").header("host", "acme.localhost").await.assert_ok();
    app.get("/notes/add/g1").header("host", "globex.localhost").await.assert_ok();

    assert_eq!(app.get("/notes").header("host", "acme.localhost").await.text(), "a1");
    assert_eq!(app.get("/notes").header("host", "globex.localhost").await.text(), "g1");

    let total = db::query!("SELECT COUNT(*) FROM notes").scalar::<i64>().await.unwrap();
    assert_eq!(total, Some(2));
}

#[laravel::test(app = database_app)]
async fn invalid_ids_are_rejected_and_duplicates_conflict(app: Application) {
    app.command("migrate --force").await.assert_successful();

    let error = tenancy::create(NewTenant::new("Bad.Id")).await.unwrap_err();
    assert!(error.to_string().contains("lowercase"), "{error}");

    tenancy::create(NewTenant::new("acme").data(json!({ "plan": "pro" }))).await.unwrap();
    let tenant = tenancy::find_or_fail("acme").await.unwrap();
    assert_eq!(tenant.get::<String>("plan").as_deref(), Some("pro"));

    assert!(tenancy::create(NewTenant::new("acme")).await.is_err());
}

#[laravel::test(app = database_app)]
async fn tenants_can_be_deleted(app: Application) {
    setup(&app, &[("acme", None)]).await;

    app.command("tenants:delete acme --force").await.assert_successful();
    assert!(tenancy::find("acme").await.unwrap().is_none());
    app.get("/whoami").header("host", "acme.localhost").await.assert_status(StatusCode::NOT_FOUND);
}

#[laravel::test(app = database_app)]
async fn tenants_migrate_runs_new_migrations_for_everyone(app: Application) {
    app.command("migrate --force").await.assert_successful();
    app.command("tenants:create acme --no-migrate").await.assert_successful();
    app.command("tenants:create globex --no-migrate").await.assert_successful();

    app.command("tenants:migrate")
        .await
        .assert_successful()
        .assert_error_output_contains("Migrated 2 tenant(s).");

    // Running it again is a no-op.
    app.command("tenants:migrate --tenant acme")
        .await
        .assert_successful()
        .assert_error_output_contains("0 migration(s) ran");
}

#[laravel::test]
async fn bad_configuration_stops_the_app_from_booting() {
    let error = configure(scratch(), &[("TENANCY_IDENTIFICATION", "cookie")])
        .create()
        .boot()
        .await
        .expect_err("booting should fail")
        .to_string();
    assert!(error.contains("TENANCY_IDENTIFICATION"), "{error}");
}
