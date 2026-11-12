//! Authenticated GET-only catalog API, backed by the process's shared ConfigStore.
use crate::{
    auth::{self, Authenticator},
    catalog::{Catalog, Error, Provider},
    config::ConfigStore,
};
use axum::{
    extract::{Path, RawQuery, State},
    response::Response,
    routing::get,
    Json, Router,
};
use serde_json::Value;
use std::{collections::BTreeMap, sync::Arc};

type Q = RawQuery;

fn params(RawQuery(raw): Q) -> Result<BTreeMap<String, String>, Error> {
    let raw = raw.unwrap_or_default();
    if raw.len() > 16 * 1024 {
        return Err(Error::bad("query_too_large"));
    }
    // URL parsing is used only for form decoding. This URL is never requested.
    let mut decoder = reqwest::Url::parse("https://catalog.invalid/").unwrap();
    decoder.set_query(Some(&raw));
    let mut params = BTreeMap::new();
    for (key, value) in decoder.query_pairs() {
        if params.insert(key.into_owned(), value.into_owned()).is_some() {
            return Err(Error::bad("duplicate_query_field"));
        }
    }
    Ok(params)
}

fn provider(q: &BTreeMap<String, String>) -> Result<Provider, Error> {
    crate::catalog::query::keys(q, &["provider"])?;
    Provider::parse(q.get("provider").map(String::as_str).unwrap_or(""))
}

pub fn router(store: Arc<dyn ConfigStore>, auth: Arc<dyn Authenticator>, origin: String) -> Router {
    auth::protected_router(routes(Catalog::new(store)), auth, origin)
}

fn routes(catalog: Catalog) -> Router {
    Router::new()
        .route("/api/catalog/mods/capabilities", get(capabilities))
        .route("/api/catalog/mods/filters", get(filters))
        .route("/api/catalog/mods/search", get(search))
        .route("/api/catalog/mods/:provider/:id", get(detail))
        .route("/api/catalog/mods/:provider/:id/versions", get(versions))
        .route(
            "/api/catalog/mods/:provider/:id/versions/:version",
            get(version),
        )
        .route("/api/catalog/assets/:key", get(asset))
        .with_state(catalog)
}

async fn capabilities(State(c): State<Catalog>, q: Q) -> Result<Json<Value>, Error> {
    let q = params(q)?;
    Ok(Json(c.capabilities(provider(&q)?).await))
}

async fn filters(State(c): State<Catalog>, q: Q) -> Result<Json<Value>, Error> {
    let q = params(q)?;
    Ok(Json(c.filters(provider(&q)?).await?))
}

async fn search(State(c): State<Catalog>, q: Q) -> Result<Json<Value>, Error> {
    Ok(Json(c.search(params(q)?).await?))
}

async fn detail(
    State(c): State<Catalog>,
    Path((p, id)): Path<(String, String)>,
    q: Q,
) -> Result<Json<Value>, Error> {
    crate::catalog::query::keys(&params(q)?, &[])?;
    Ok(Json(c.detail(Provider::parse(&p)?, &id).await?))
}

async fn versions(
    State(c): State<Catalog>,
    Path((p, id)): Path<(String, String)>,
    q: Q,
) -> Result<Json<Value>, Error> {
    Ok(Json(c.versions(Provider::parse(&p)?, &id, params(q)?).await?))
}

async fn version(
    State(c): State<Catalog>,
    Path((p, id, v)): Path<(String, String, String)>,
    q: Q,
) -> Result<Json<Value>, Error> {
    crate::catalog::query::keys(&params(q)?, &[])?;
    Ok(Json(c.version_detail(Provider::parse(&p)?, &id, &v).await?))
}

async fn asset(State(c): State<Catalog>, Path(key): Path<String>, q: Q) -> Result<Response, Error> {
    crate::catalog::query::keys(&params(q)?, &[])?;
    c.asset(&key).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        auth::{Actor, AuthError},
        config::InMemoryConfigStore,
    };
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use tower::ServiceExt;

    struct Auth;

    #[async_trait::async_trait]
    impl Authenticator for Auth {
        async fn authenticate(&self, s: &str) -> Result<Actor, AuthError> {
            if s == "fixture" {
                Ok(Actor { sub: "test".into(), username: "test".into() })
            } else {
                Err(AuthError::Unauthorized)
            }
        }
    }

    fn app() -> Router {
        auth::protected_router(
            routes(Catalog::with_secret_store(
                Arc::new(InMemoryConfigStore::new()),
                Arc::new(crate::catalog::TestSecrets(None)),
            )),
            Arc::new(Auth),
            "http://localhost:3000".into(),
        )
    }

    #[tokio::test]
    async fn every_get_route_requires_auth() {
        for path in [
            "/api/catalog/mods/capabilities?provider=modrinth",
            "/api/catalog/mods/filters?provider=modrinth",
            "/api/catalog/mods/search?provider=modrinth",
            "/api/catalog/mods/modrinth/abcd",
            "/api/catalog/mods/modrinth/abcd/versions",
            "/api/catalog/mods/modrinth/abcd/versions/xyz",
            "/api/catalog/assets/abcd",
        ] {
            let r = app()
                .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(r.status(), StatusCode::UNAUTHORIZED, "{path}");
        }
    }

    #[tokio::test]
    async fn authenticated_get_needs_no_csrf_and_cf_absence_is_local() {
        for (p, status) in [
            ("/api/catalog/mods/capabilities?provider=modrinth", StatusCode::OK),
            ("/api/catalog/mods/capabilities?provider=curseforge", StatusCode::OK),
            ("/api/catalog/mods/search?provider=curseforge", StatusCode::SERVICE_UNAVAILABLE),
            ("/api/catalog/mods/search?provider=modrinth&url=http://localhost", StatusCode::BAD_REQUEST),
            ("/api/catalog/mods/search?provider=modrinth&provider=curseforge", StatusCode::BAD_REQUEST),
            ("/api/catalog/assets/https:%2F%2Fevil", StatusCode::NOT_FOUND),
        ] {
            let r = app()
                .oneshot(Request::builder().uri(p)
                    .header("cookie", "auth_session=fixture")
                    .body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(r.status(), status, "{p}");
        }
    }

    #[tokio::test]
    async fn no_mutation_handlers() {
        let r = app()
            .oneshot(Request::builder()
                .method("POST")
                .uri("/api/catalog/mods/search")
                .header("cookie", "auth_session=fixture")
                .header("origin", "http://localhost:3000")
                .header("x-mcs-request", "1")
                .body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::METHOD_NOT_ALLOWED);
    }
}
