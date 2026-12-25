//! Tower auth middleware for API key and proxy auth.
//!
//! Applied to every route when the server listens beyond localhost. Localhost requests bypass auth.
//! Remote requests require `Authorization: Bearer cv_live_...`.

use axum::{
    body::Body,
    extract::{ConnectInfo, Request},
    http::StatusCode,
    middleware::{from_fn_with_state, Next},
    response::Response,
    Router,
};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use tokio::sync::RwLock;

use super::api_key::{validate_key, ApiKeyStore};
use crate::routes::sidecar_proxy::guard_access;

/// Shared auth state passed to the middleware function.
#[derive(Clone)]
pub struct AuthState {
    pub key_store: Arc<RwLock<ApiKeyStore>>,
}

/// Refuse requests from other websites, and from other machines without an API key.
///
/// `bind_addr` is the address the server listens on; it is also accepted as a `Host`.
pub fn restrict_access(
    app: Router,
    bind_addr: IpAddr,
    key_store: Arc<RwLock<ApiKeyStore>>,
) -> Router {
    let app = if bind_addr.is_loopback() {
        app
    } else {
        app.layer(from_fn_with_state(AuthState { key_store }, auth_middleware))
    };
    app.layer(from_fn_with_state(bind_addr, guard_access))
}

/// Axum middleware function for API key auth.
pub async fn auth_middleware(
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    axum::extract::State(auth): axum::extract::State<AuthState>,
    req: Request<Body>,
    next: Next,
) -> Result<Response, StatusCode> {
    // Localhost bypass — backward compat
    if is_localhost(&addr) {
        return Ok(next.run(req).await);
    }

    // Remote: require valid API key
    let token = extract_bearer(req.headers()).ok_or(StatusCode::UNAUTHORIZED)?;
    let store = auth.key_store.read().await;
    validate_key(token, &store).ok_or(StatusCode::UNAUTHORIZED)?;
    drop(store);

    Ok(next.run(req).await)
}

fn is_localhost(addr: &SocketAddr) -> bool {
    // A dual-stack listener reports local IPv4 callers as `::ffff:127.0.0.1`.
    addr.ip().to_canonical().is_loopback()
}

fn extract_bearer(headers: &axum::http::HeaderMap) -> Option<&str> {
    headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;
    use tower::ServiceExt;

    async fn status(app: &Router, method: &str, uri: &str, headers: [&str; 2]) -> StatusCode {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header("host", headers[0]);
        if !headers[1].is_empty() {
            req = req.header("origin", headers[1]);
        }
        let req = req.body(Body::empty()).unwrap();
        app.clone().oneshot(req).await.unwrap().status()
    }

    async fn local_app() -> Router {
        let db = claude_view_db::Database::new_in_memory().await.unwrap();
        restrict_access(
            crate::create_app(db),
            Ipv4Addr::LOCALHOST.into(),
            Arc::default(),
        )
    }

    #[tokio::test]
    async fn rejects_foreign_host() {
        let app = local_app().await;
        for (host, expected) in [
            ("evil.example:47892", StatusCode::FORBIDDEN),
            ("localhost:47892", StatusCode::OK),
            ("127.0.0.1:47892", StatusCode::OK),
        ] {
            let got = status(&app, "GET", "/api/health", [host, ""]).await;
            assert_eq!(got, expected, "{host}");
        }
    }

    #[tokio::test]
    async fn rejects_foreign_origin() {
        let app = local_app().await;
        // The handler answers 400 when no classification job is running.
        for (origin, expected) in [
            ("https://evil.example", StatusCode::FORBIDDEN),
            ("", StatusCode::BAD_REQUEST),
            ("http://localhost:47892", StatusCode::BAD_REQUEST),
        ] {
            let headers = ["localhost:47892", origin];
            let got = status(&app, "POST", "/api/classify/cancel", headers).await;
            assert_eq!(got, expected, "{origin}");
        }
    }

    #[test]
    fn test_is_localhost_ipv4() {
        let addr: SocketAddr = "127.0.0.1:8080".parse().unwrap();
        assert!(is_localhost(&addr));
    }

    #[test]
    fn test_is_localhost_ipv6() {
        let addr: SocketAddr = "[::1]:8080".parse().unwrap();
        assert!(is_localhost(&addr));
    }

    #[test]
    fn test_is_not_localhost() {
        let addr: SocketAddr = "192.168.1.1:8080".parse().unwrap();
        assert!(!is_localhost(&addr));
    }

    #[test]
    fn test_extract_bearer_valid() {
        let mut headers = axum::http::HeaderMap::new();
        headers.insert("authorization", "Bearer cv_live_abc123".parse().unwrap());
        assert_eq!(extract_bearer(&headers), Some("cv_live_abc123"));
    }

    #[test]
    fn test_extract_bearer_missing() {
        let headers = axum::http::HeaderMap::new();
        assert_eq!(extract_bearer(&headers), None);
    }

    #[test]
    fn test_extract_bearer_not_bearer() {
        let mut headers = axum::http::HeaderMap::new();
        headers.insert("authorization", "Basic abc123".parse().unwrap());
        assert_eq!(extract_bearer(&headers), None);
    }
}
