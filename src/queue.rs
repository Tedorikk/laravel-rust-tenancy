//! Job middleware that runs queued jobs as the tenant that dispatched them.

use laravel::queue::{Next, middleware};

use crate::context::{CONTEXT_KEY, run_as};
use crate::tenant::find_or_fail;

/// Run the job as the tenant whose request or command dispatched it.
///
/// A job starts with the context values of the code that dispatched it, and
/// [`InitializeTenancy`](crate::InitializeTenancy) adds the tenant's ID there. Jobs dispatched
/// outside a tenant run normally.
///
/// ```ignore
/// #[job]
/// impl SendInvoice {
///     fn middleware(&self) -> impl IntoMiddleware {
///         tenancy::tenant_aware
///     }
///
///     async fn handle(self) -> laravel::Result<()> { /* queries hit the tenant's database */ Ok(()) }
/// }
/// ```
#[middleware]
pub async fn tenant_aware(next: Next) -> laravel::Result<()> {
    match laravel::context::get::<String>(CONTEXT_KEY) {
        Some(id) => {
            let tenant = find_or_fail(&id).await?;
            run_as(tenant, next.run()).await?
        }
        None => next.run().await,
    }
}

/// Run the job as an explicit tenant, for jobs that carry the tenant ID themselves:
/// `tenancy::for_tenant(self.tenant_id.clone())`.
#[middleware]
pub async fn for_tenant(next: Next, tenant_id: String) -> laravel::Result<()> {
    let tenant = find_or_fail(&tenant_id).await?;
    laravel::context::add(CONTEXT_KEY, &tenant.id);
    run_as(tenant, next.run()).await?
}
