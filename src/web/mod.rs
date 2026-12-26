pub mod api;
pub mod assets;

use std::net::SocketAddr;

use anyhow::{Context, Result};
use axum::Router;
use axum::extract::Request;
use axum::http::{Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use base64::Engine as _;
use tokio::net::TcpListener;

use crate::logs::LogHub;
use crate::scheduler::AppRuntime;

pub const CSRF_ACTION_HEADER: &str = "x-cfsd-action";

#[derive(Clone)]
pub struct WebState {
    pub runtime: AppRuntime,
    pub logs: LogHub,
}

pub fn build_router(state: WebState) -> Router {
    let api_routes = Router::new()
        .route("/overview", get(api::get_overview))
        .route("/metrics", get(api::get_metrics))
        .route("/runs", get(api::list_runs))
        .route("/runs/{id}", get(api::get_run_detail))
        .route("/pools", get(api::get_pools))
        .route("/events", get(api::get_events))
        .route("/logs/stream", get(api::stream_logs))
        .route("/settings", get(api::get_settings).put(api::put_settings))
        .route("/actions/select", post(api::action_select))
        .route("/actions/revalidate", post(api::action_revalidate))
        .route("/actions/test-cf", post(api::action_test_cf))
        .route("/actions/test-webhook", post(api::action_test_webhook))
        .route("/actions/import-legacy", post(api::action_import_legacy))
        .route("/changelog", get(api::get_changelog))
        .layer(middleware::from_fn(csrf_guard_middleware));

    Router::new()
        .nest("/api", api_routes)
        .fallback(assets::serve_spa)
        .layer(middleware::from_fn_with_state(
            state.clone(),
            basic_auth_middleware,
        ))
        .with_state(state)
}

/// Bind and serve the Axum web server until `shutdown` signals true.
pub async fn serve(
    state: WebState,
    host: &str,
    port: u16,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) -> Result<()> {
    if port == 0 {
        tracing::info!("WEB_PORT=0，已关闭 Web 管理界面");
        let _ = shutdown.changed().await;
        return Ok(());
    }

    let addr_str = format!("{host}:{port}");
    let addr: SocketAddr = addr_str
        .parse()
        .with_context(|| format!("无效的 WEB_HOST:WEB_PORT 地址: {addr_str}"))?;
    let listener = TcpListener::bind(addr)
        .await
        .with_context(|| format!("绑定 Web 端口失败: {addr}"))?;

    tracing::info!(listen = %addr, "Web 管理看板已启动");

    let app = build_router(state);
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            while !*shutdown.borrow() {
                if shutdown.changed().await.is_err() {
                    break;
                }
            }
            tracing::info!("Web 服务已优雅关闭");
        })
        .await
        .context("Axum Web 服务异常退出")?;
    Ok(())
}

/// CSRF guard for state-mutating API calls (Spec §6): requires `X-CFSD-Action` header.
async fn csrf_guard_middleware(req: Request, next: Next) -> Response {
    let method = req.method();
    if matches!(*method, Method::POST | Method::PUT | Method::DELETE | Method::PATCH) {
        let has_hdr = req
            .headers()
            .get(CSRF_ACTION_HEADER)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| !v.trim().is_empty());
        if !has_hdr {
            return (
                StatusCode::FORBIDDEN,
                axum::Json(serde_json::json!({
                    "error": "缺少安全校验请求头 X-CFSD-Action"
                })),
            )
                .into_response();
        }
    }
    next.run(req).await
}

/// Optional HTTP Basic Auth middleware (active only when `WEB_PASSWORD` is non-empty).
async fn basic_auth_middleware(
    axum::extract::State(state): axum::extract::State<WebState>,
    req: Request,
    next: Next,
) -> Response {
    let (expected_user, expected_pass) = {
        let cfg = state.runtime.config.read().await;
        (cfg.web_username.clone(), cfg.web_password.clone())
    };

    let Some(pass) = expected_pass.filter(|p| !p.is_empty()) else {
        return next.run(req).await;
    };

    let authorized = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Basic "))
        .and_then(|b64| base64::engine::general_purpose::STANDARD.decode(b64).ok())
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .and_then(|pair| {
            pair.split_once(':')
                .map(|(u, p)| u == expected_user && p == pass)
        })
        .unwrap_or(false);

    if !authorized {
        return Response::builder()
            .status(StatusCode::UNAUTHORIZED)
            .header(header::WWW_AUTHENTICATE, "Basic realm=\"cf-smart-dns\"")
            .body(axum::body::Body::from("Unauthorized"))
            .unwrap_or_else(|_| StatusCode::UNAUTHORIZED.into_response());
    }

    next.run(req).await
}
