//! HTTP middleware that identifies the tenant and runs the request as that tenant.

use std::sync::Arc;

use laravel::axum::extract::FromRequestParts;
use laravel::axum::http::request::Parts;
use laravel::axum::response::{IntoResponse, Response as AxumResponse};
use laravel::http::{Middleware, Next, Request, Response};

use crate::config::{Identification, TenancyConfig, config};
use crate::context::{CONTEXT_KEY, current, run_as};
use crate::tenant::{Tenant, find, find_by_domain};

/// Identify the tenant from the request and run the rest of the request as that tenant.
///
/// A request whose tenant can't be found gets a `404`. Attach it to the routes that belong to
/// tenants, and leave your central routes (landing page, sign-up, admin) without it:
///
/// ```ignore
/// route.middleware(tenancy::InitializeTenancy).group(|route| {
///     route.get("/dashboard", dashboard::show);
/// });
/// ```
#[derive(Clone, Copy, Debug, Default)]
pub struct InitializeTenancy;

impl Middleware for InitializeTenancy {
    async fn handle(&self, mut request: Request, next: Next) -> laravel::Result<Response> {
        let config = config();
        let tenant = identify(&request, &config)
            .await?
            .ok_or_else(|| laravel::abort_with(404, "Tenant not found."))?;

        request.extensions_mut().insert(CurrentTenant(Arc::new(tenant.clone())));
        laravel::context::add(CONTEXT_KEY, &tenant.id);

        run_as(tenant, next.run(request)).await
    }
}

/// Reject requests to tenant hosts, for central routes like the landing page or sign-up.
#[derive(Clone, Copy, Debug, Default)]
pub struct PreventAccessFromTenantDomains;

impl Middleware for PreventAccessFromTenantDomains {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        let host = request.host().to_ascii_lowercase();
        if !config().central_domains().contains(&host) {
            return Err(laravel::abort_with(404, "Not found."));
        }
        Ok(next.run(request).await)
    }
}

/// Find the tenant a request belongs to, using the configured identification strategy.
pub async fn identify(request: &Request, config: &TenancyConfig) -> laravel::Result<Option<Tenant>> {
    let host = request.host().to_ascii_lowercase();

    match config.identification() {
        Identification::Subdomain => match subdomain_of(&host, &config.central_domains()) {
            Some(id) => find(&id).await,
            None => Ok(None),
        },
        Identification::Domain => find_by_domain(&host).await,
        Identification::DomainOrSubdomain => {
            let central = config.central_domains();
            if let Some(id) = subdomain_of(&host, &central) {
                find(&id).await
            } else if central.contains(&host) {
                Ok(None)
            } else {
                find_by_domain(&host).await
            }
        }
        Identification::Path => match first_segment(request.path()) {
            Some(id) => find(id).await,
            None => Ok(None),
        },
        Identification::Header => match request.header(config.header.as_str()).map(str::trim) {
            Some(id) if !id.is_empty() => find(id).await,
            _ => Ok(None),
        },
    }
}

/// `acme` for `acme.example.com` when `example.com` is central. Nested subdomains such as
/// `a.b.example.com` don't match.
pub(crate) fn subdomain_of(host: &str, central_domains: &[String]) -> Option<String> {
    central_domains.iter().find_map(|domain| {
        let label = host.strip_suffix(domain.as_str())?.strip_suffix('.')?;
        (!label.is_empty() && !label.contains('.') && label != "www").then(|| label.to_owned())
    })
}

fn first_segment(path: &str) -> Option<&str> {
    path.trim_start_matches('/').split('/').next().filter(|segment| !segment.is_empty())
}

/// The current tenant, as a handler argument. Responds with `404` when the route isn't behind
/// [`InitializeTenancy`].
///
/// ```ignore
/// pub async fn dashboard(tenant: CurrentTenant) -> String {
///     format!("Welcome to {}", tenant.id)
/// }
/// ```
#[derive(Clone, Debug)]
pub struct CurrentTenant(pub Arc<Tenant>);

impl std::ops::Deref for CurrentTenant {
    type Target = Tenant;

    fn deref(&self) -> &Tenant {
        &self.0
    }
}

impl<S: Send + Sync> FromRequestParts<S> for CurrentTenant {
    type Rejection = AxumResponse;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        if let Some(tenant) = parts.extensions.get::<CurrentTenant>() {
            return Ok(tenant.clone());
        }
        current().map(CurrentTenant).ok_or_else(|| {
            (laravel::http::StatusCode::NOT_FOUND, "Tenant not found.").into_response()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subdomains_are_matched_against_central_domains() {
        let central = vec!["example.com".to_owned(), "localhost".to_owned()];
        assert_eq!(subdomain_of("acme.example.com", &central).as_deref(), Some("acme"));
        assert_eq!(subdomain_of("acme.localhost", &central).as_deref(), Some("acme"));
        assert_eq!(subdomain_of("example.com", &central), None);
        assert_eq!(subdomain_of("www.example.com", &central), None);
        assert_eq!(subdomain_of("a.b.example.com", &central), None);
        assert_eq!(subdomain_of("acmeexample.com", &central), None);
        assert_eq!(subdomain_of("acme.other.com", &central), None);
    }

    #[test]
    fn the_first_path_segment_is_read() {
        assert_eq!(first_segment("/acme/dashboard"), Some("acme"));
        assert_eq!(first_segment("acme"), Some("acme"));
        assert_eq!(first_segment("/"), None);
    }
}
