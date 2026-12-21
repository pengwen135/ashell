use axum::extract::{Request, State};
use axum::http::{header, StatusCode};
use axum::middleware::Next;
use axum::response::Response;
use subtle::ConstantTimeEq;

use crate::service::AppState;

/// 常量时间比较，避免时序侧信道
fn ct_eq(a: &str, b: &str) -> bool {
    a.as_bytes().ct_eq(b.as_bytes()).into()
}

/// Token 鉴权中间件
/// 接受方式：
///   1) HTTP header  `Authorization: Bearer <token>`
///   2) HTTP header  `X-Auth-Token: <token>`
///   3) Query param  `?token=<token>` （主要给 WebSocket 用）
pub async fn auth_middleware(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    let expected = state.config.token.as_str();

    // 1) Authorization header
    if let Some(v) = req.headers().get(header::AUTHORIZATION) {
        if let Ok(s) = v.to_str() {
            let s = s.trim();
            let token = s.strip_prefix("Bearer ").unwrap_or(s);
            if ct_eq(token, expected) {
                return Ok(next.run(req).await);
            }
        }
    }
    // 2) X-Auth-Token header
    if let Some(v) = req.headers().get("x-auth-token") {
        if let Ok(s) = v.to_str() {
            if ct_eq(s.trim(), expected) {
                return Ok(next.run(req).await);
            }
        }
    }
    if req.uri().path().starts_with("/api/rdp/") {
        return Err(StatusCode::UNAUTHORIZED);
    }
    // 3) query string
    if let Some(q) = req.uri().query() {
        for pair in q.split('&') {
            let mut it = pair.splitn(2, '=');
            if it.next() == Some("token") {
                if let Some(v) = it.next() {
                    if ct_eq(v, expected) {
                        return Ok(next.run(req).await);
                    }
                }
            }
        }
    }

    Err(StatusCode::UNAUTHORIZED)
}

/// RDP has its own upgrade policy. Only an authenticated management request can
/// mint a short-lived ticket; a URL token is never a substitute for one.
pub async fn rdp_boundary(State(state): State<AppState>, req: Request, next: Next) -> Response {
    use axum::{extract::ConnectInfo, response::IntoResponse};
    use std::net::SocketAddr;

    let peer = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|p| p.0.ip());
    let stream = req.uri().path() == "/api/rdp/stream";
    let trusted = req.uri().query().is_none()
        && peer.is_some_and(|ip| rdp_origin(&state, req.headers(), ip, stream));
    let mut response = if trusted {
        next.run(req).await
    } else {
        StatusCode::FORBIDDEN.into_response()
    };
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    response
}

fn rdp_origin(
    state: &AppState,
    headers: &axum::http::HeaderMap,
    peer: std::net::IpAddr,
    stream: bool,
) -> bool {
    let get = |key: &'static str| headers.get(key).and_then(|v| v.to_str().ok());
    let Some(host) = get("host") else {
        return false;
    };
    let origin = get("origin");
    if state.desktop {
        return peer.is_loopback()
            && host == state.config.api_addr
            && (matches!(
                origin,
                Some("tauri://localhost" | "http://tauri.localhost" | "https://tauri.localhost")
            ) || cfg!(debug_assertions) && origin == Some("http://localhost:1420"));
    }
    // TLS terminates at the reverse proxy. Trust X-Forwarded-Proto only from the
    // configured peer. The proxy must replace that header and preserve Host.
    let trusted_proxy = std::env::var("ASHELL_RDP_TRUSTED_PROXY")
        .map(|s| s.parse::<std::net::IpAddr>().ok() == Some(peer))
        .unwrap_or_else(|_| peer.is_loopback());
    if !trusted_proxy || get("x-forwarded-proto") != Some("https") {
        return false;
    }
    match origin {
        Some(origin) => origin.strip_prefix("https://").is_some_and(|authority| {
            !authority.contains(['/', '@', '?', '#']) && authority.eq_ignore_ascii_case(host)
        }),
        None => !stream && get("sec-fetch-site").is_none_or(|site| site == "same-origin"),
    }
}
