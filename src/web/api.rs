use std::collections::HashMap;
use std::convert::Infallible;
use std::path::Path;
use std::time::Duration;

use axum::Json;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::StatusCode;
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use chrono::Utc;
use futures_util::stream::{self, Stream, StreamExt};
use serde::{Deserialize, Serialize};
use tokio_stream::wrappers::BroadcastStream;

use crate::config::{AppConfig, mask_secret, mask_url};
use crate::db::{MetricPoint, RunCandidateRecord, RunRecord};
use crate::dns::cloudflare::CloudflareDnsProvider;
use crate::dns::compute_propagation_summary;
use crate::legacy::{LegacyImportReport, import_legacy_dir, import_legacy_payloads};
use crate::monitor::{WebhookEvent, WebhookEventKind};
use crate::scheduler::SchedulerCommand;
use crate::strategy::regime::{
    DEGRADED_ENTER_SPEED_MBPS, DEGRADED_ENTER_WARM_MS, NORMAL_RECOVER_SPEED_MBPS,
    NORMAL_RECOVER_WARM_MS, Regime,
};
use crate::strategy::subnet::{SubnetScoreTable, load_subnets_from_path_or_default};
use crate::strategy::switch::{
    DEGRADED_IMPROVE_RATIO, DEGRADED_MIN_DROP_PTS, NORMAL_IMPROVE_RATIO, NORMAL_MIN_DROP_PTS,
    compute_health_slow_threshold,
};
use crate::web::WebState;

type ApiResult<T> = Result<Json<T>, (StatusCode, Json<serde_json::Value>)>;

fn err_resp(status: StatusCode, msg: impl Into<String>) -> (StatusCode, Json<serde_json::Value>) {
    (status, Json(serde_json::json!({ "error": msg.into() })))
}

// ── GET /api/overview ────────────────────────────────────────────────────────

pub async fn get_overview(State(state): State<WebState>) -> ApiResult<serde_json::Value> {
    let cfg = state.runtime.config.read().await.clone();
    let mut status = state.runtime.status.read().await.clone();
    let health = state.runtime.health_snapshot.read().await.clone();
    let rt = state
        .runtime
        .db
        .get_runtime_state()
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    // Hydrate latest timing breakdown from SQLite when freshly started (e.g., container restart or --web-only)
    if status.latest_breakdown.is_none()
        && let Ok(pts) = state
            .runtime
            .db
            .query_metrics(0, Utc::now().timestamp() + 60)
        && let Some(last) = pts.last()
    {
        let ttfb = match (last.cold_ms, last.tcp_ms, last.tls_ms) {
            (Some(c), Some(t), Some(tl)) if c > t + tl => Some(c - t - tl),
            _ => None,
        };
        status.latest_breakdown = Some(crate::scheduler::TimingBreakdown {
            tcp_ms: last.tcp_ms,
            tls_ms: last.tls_ms,
            ttfb_ms: ttfb,
            cold_ms: last.cold_ms,
            warm_ms: Some(last.warm_ms),
            mbps: last.mbps,
        });
    }
    if status.last_run_id.is_none()
        && let Ok(runs) = state.runtime.db.list_runs(1, None)
        && let Some(last_run) = runs.first()
    {
        status.last_run_id = Some(last_run.id);
        if status.eff_min_speed_mbps.is_none() {
            status.eff_min_speed_mbps = last_run.eff_min_speed_mbps;
        }
        if status.eff_target_mbps.is_none() {
            status.eff_target_mbps = last_run.eff_target_mbps;
        }
    }

    let regime = Regime::from_db_str(&rt.regime);
    let (switch_improve_pct, switch_min_drop) = match regime {
        Regime::Normal => (NORMAL_IMPROVE_RATIO * 100.0, NORMAL_MIN_DROP_PTS),
        Regime::Degraded => (DEGRADED_IMPROVE_RATIO * 100.0, DEGRADED_MIN_DROP_PTS),
    };

    let health_slow_threshold_ms = compute_health_slow_threshold(rt.env_warm_ms);

    // Derive current indicative dynamic gates if no run has recorded them yet
    let eff_min_speed = status.eff_min_speed_mbps.unwrap_or_else(|| {
        if cfg.min_speed_mbps <= 0.0 {
            0.0
        } else {
            (rt.env_speed_mbps * 0.5).clamp(1.0_f64.min(cfg.min_speed_mbps), cfg.min_speed_mbps)
        }
    });
    let eff_target_speed = status.eff_target_mbps.unwrap_or_else(|| {
        if cfg.target_speed_mbps <= 0.0 {
            0.0
        } else {
            rt.env_speed_mbps
                .clamp(4.0_f64.min(cfg.target_speed_mbps), cfg.target_speed_mbps)
        }
    });

    Ok(Json(serde_json::json!({
        "version": env!("CARGO_PKG_VERSION"),
        "now": Utc::now().timestamp(),
        "dry_run": cfg.dry_run,
        "status": status,
        "runtime": rt,
        "health": health,
        "regime_meta": {
            "label": regime.label_zh(),
            "enter_warm_ms": DEGRADED_ENTER_WARM_MS,
            "enter_speed_mbps": DEGRADED_ENTER_SPEED_MBPS,
            "recover_warm_ms": NORMAL_RECOVER_WARM_MS,
            "recover_speed_mbps": NORMAL_RECOVER_SPEED_MBPS,
            "health_slow_threshold_ms": (health_slow_threshold_ms * 10.0).round() / 10.0,
            "switch_improve_pct": switch_improve_pct,
            "switch_min_drop": switch_min_drop,
        },
        "effective_gates": {
            "speed_enabled": cfg.is_speed_test_enabled(),
            "min_speed_mbps": (eff_min_speed * 100.0).round() / 100.0,
            "target_speed_mbps": (eff_target_speed * 100.0).round() / 100.0,
            "config_min_speed_mbps": cfg.min_speed_mbps,
            "config_target_speed_mbps": cfg.target_speed_mbps,
        },
        "domains": {
            "rank1": cfg.cloudflare_domains,
            "rank2": cfg.cloudflare_domains2,
            "rank3": cfg.cloudflare_domains3,
            "dns_ttl": cfg.dns_ttl,
            "record_count": cfg.record_count,
            "configured": cfg.has_any_domains() && cfg.cloudflare_api_token.as_deref().is_some_and(|t| !t.is_empty()),
        }
    })))
}

// ── GET /api/metrics?range=24h|7d|30d ────────────────────────────────────────

#[derive(Deserialize)]
pub struct MetricsQuery {
    range: Option<String>,
}

#[derive(Serialize)]
struct SwitchMarker {
    ts: i64,
    from_ip: Option<String>,
    to_ip: Option<String>,
    message: String,
}

pub async fn get_metrics(
    State(state): State<WebState>,
    Query(q): Query<MetricsQuery>,
) -> ApiResult<serde_json::Value> {
    let range_str = q.range.as_deref().unwrap_or("24h");
    let (range_norm, span_secs, max_points) = match range_str {
        "7d" => ("7d", 7 * 86_400_i64, 336usize),
        "30d" => ("30d", 30 * 86_400_i64, 360usize),
        _ => ("24h", 86_400_i64, 288usize),
    };

    let now = Utc::now().timestamp();
    let since = now - span_secs;

    let raw = state
        .runtime
        .db
        .query_metrics(since, now)
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let points = downsample_metrics(&raw, max_points);
    let degraded_bands = extract_degraded_bands(&points);

    let events = state
        .runtime
        .db
        .list_events(Some("switch"), 200)
        .unwrap_or_default();
    let switches: Vec<SwitchMarker> = events
        .into_iter()
        .filter(|e| e.ts >= since)
        .map(|e| SwitchMarker {
            ts: e.ts,
            from_ip: e.ip,
            to_ip: e.target_ip,
            message: e.message,
        })
        .collect();

    Ok(Json(serde_json::json!({
        "range": range_norm,
        "since": since,
        "until": now,
        "raw_count": raw.len(),
        "points": points,
        "degraded_bands": degraded_bands,
        "switches": switches,
    })))
}

fn downsample_metrics(raw: &[MetricPoint], max_points: usize) -> Vec<MetricPoint> {
    if raw.len() <= max_points || max_points == 0 {
        return raw.to_vec();
    }
    let chunk_size = raw.len().div_ceil(max_points);
    let mut out = Vec::with_capacity(max_points);

    for chunk in raw.chunks(chunk_size) {
        let last = &chunk[chunk.len() - 1];
        let avg_opt = |iter: Vec<f64>| -> Option<f64> {
            if iter.is_empty() {
                None
            } else {
                Some(((iter.iter().sum::<f64>() / iter.len() as f64) * 100.0).round() / 100.0)
            }
        };
        let warm_avg = (chunk.iter().map(|p| p.warm_ms).sum::<f64>() / chunk.len() as f64 * 100.0)
            .round()
            / 100.0;
        let has_degraded = chunk.iter().any(|p| p.regime == "degraded");

        out.push(MetricPoint {
            ts: last.ts,
            source: last.source.clone(),
            ip: last.ip.clone(),
            colo: last.colo.clone(),
            regime: if has_degraded {
                "degraded".into()
            } else {
                last.regime.clone()
            },
            tcp_ms: avg_opt(chunk.iter().filter_map(|p| p.tcp_ms).collect()),
            tls_ms: avg_opt(chunk.iter().filter_map(|p| p.tls_ms).collect()),
            cold_ms: avg_opt(chunk.iter().filter_map(|p| p.cold_ms).collect()),
            warm_ms: warm_avg,
            mbps: avg_opt(chunk.iter().filter_map(|p| p.mbps).collect()),
            ok: chunk.iter().all(|p| p.ok),
        });
    }
    out
}

fn extract_degraded_bands(points: &[MetricPoint]) -> Vec<[i64; 2]> {
    let mut bands = Vec::new();
    let mut start: Option<i64> = None;
    let mut prev_ts: i64 = 0;

    for p in points {
        if p.regime == "degraded" {
            if start.is_none() {
                start = Some(p.ts);
            }
            prev_ts = p.ts;
        } else if let Some(s) = start.take() {
            bands.push([s, p.ts.max(prev_ts)]);
        }
    }
    if let Some(s) = start {
        bands.push([s, prev_ts.max(s + 60)]);
    }
    bands
}

// ── GET /api/runs & GET /api/runs/{id} ───────────────────────────────────────

#[derive(Deserialize)]
pub struct RunsQuery {
    limit: Option<usize>,
    before: Option<i64>,
}

#[derive(Serialize)]
pub struct RunsResponse {
    pub runs: Vec<RunRecord>,
    pub next_before: Option<i64>,
}

pub async fn list_runs(
    State(state): State<WebState>,
    Query(q): Query<RunsQuery>,
) -> ApiResult<RunsResponse> {
    let limit = q.limit.unwrap_or(50).clamp(1, 200);
    let runs = state
        .runtime
        .db
        .list_runs(limit, q.before)
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let next_before = if runs.len() == limit {
        runs.last().map(|r| r.id)
    } else {
        None
    };
    Ok(Json(RunsResponse { runs, next_before }))
}

#[derive(Serialize)]
pub struct RunDetailResponse {
    pub run: RunRecord,
    pub candidates: Vec<RunCandidateRecord>,
}

pub async fn get_run_detail(
    State(state): State<WebState>,
    AxumPath(id): AxumPath<i64>,
) -> ApiResult<RunDetailResponse> {
    let found = state
        .runtime
        .db
        .get_run_with_candidates(id)
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    match found {
        Some((run, candidates)) => Ok(Json(RunDetailResponse { run, candidates })),
        None => Err(err_resp(StatusCode::NOT_FOUND, format!("轮次 #{id} 不存在"))),
    }
}

// ── GET /api/pools ───────────────────────────────────────────────────────────

#[derive(Serialize)]
struct ColoStat {
    colo: String,
    count: usize,
}

pub async fn get_pools(State(state): State<WebState>) -> ApiResult<serde_json::Value> {
    let cfg = state.runtime.config.read().await.clone();
    let now = Utc::now().timestamp();

    let seeds = state
        .runtime
        .db
        .load_seeds()
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let (all_subnets, _) = load_subnets_from_path_or_default(&cfg.ip_list_path);
    let subnet_rows = state
        .runtime
        .db
        .load_subnet_scores()
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let table = SubnetScoreTable::new(all_subnets, subnet_rows);
    let subnet_summary = table.summary(20, now);

    // Aggregate CF-RAY colo distribution from recent runs' assigned colos + seeds
    let mut colo_counts: HashMap<String, usize> = HashMap::new();
    for s in &seeds {
        if let Some(c) = &s.colo {
            *colo_counts.entry(c.clone()).or_insert(0) += 1;
        }
    }
    if let Ok(runs) = state.runtime.db.list_runs(80, None) {
        for r in runs {
            if let Some(c) = r.assigned_colo {
                *colo_counts.entry(c).or_insert(0) += 1;
            }
        }
    }
    let mut colo_distribution: Vec<ColoStat> = colo_counts
        .into_iter()
        .map(|(colo, count)| ColoStat { colo, count })
        .collect();
    colo_distribution.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.colo.cmp(&b.colo)));

    Ok(Json(serde_json::json!({
        "seeds": seeds,
        "subnets": subnet_summary,
        "colo_distribution": colo_distribution,
    })))
}

// ── GET /api/events?category=&limit=100 ──────────────────────────────────────

#[derive(Deserialize)]
pub struct EventsQuery {
    category: Option<String>,
    limit: Option<usize>,
}

pub async fn get_events(
    State(state): State<WebState>,
    Query(q): Query<EventsQuery>,
) -> ApiResult<serde_json::Value> {
    let limit = q.limit.unwrap_or(100).clamp(1, 500);
    let events = state
        .runtime
        .db
        .list_events(q.category.as_deref(), limit)
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let propagations = state
        .runtime
        .db
        .list_dns_propagations(100)
        .unwrap_or_default();
    let propagation_summary = compute_propagation_summary(&propagations);

    Ok(Json(serde_json::json!({
        "events": events,
        "propagation_summary": propagation_summary,
        "recent_propagations": propagations.into_iter().take(40).collect::<Vec<_>>(),
    })))
}

// ── GET /api/logs/stream (SSE) ───────────────────────────────────────────────

pub async fn stream_logs(
    State(state): State<WebState>,
) -> Sse<impl Stream<Item = Result<SseEvent, Infallible>>> {
    let history = state.logs.recent(300);
    let rx = state.logs.subscribe();

    let replay_stream = stream::iter(history).map(|entry| {
        let data = serde_json::to_string(&entry).unwrap_or_default();
        Ok::<_, Infallible>(SseEvent::default().event("log").data(data))
    });

    let live_stream = BroadcastStream::new(rx).filter_map(|msg| async move {
        match msg {
            Ok(entry) => {
                let data = serde_json::to_string(&entry).unwrap_or_default();
                Some(Ok::<_, Infallible>(
                    SseEvent::default().event("log").data(data),
                ))
            }
            Err(_) => None,
        }
    });

    Sse::new(replay_stream.chain(live_stream)).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("ping"),
    )
}

// ── GET / PUT /api/settings ──────────────────────────────────────────────────

pub async fn get_settings(State(state): State<WebState>) -> ApiResult<serde_json::Value> {
    let cfg = state.runtime.config.read().await.clone();
    let db_overrides = state.runtime.db.get_all_settings().unwrap_or_default();

    Ok(Json(serde_json::json!({
        "values": {
            "CLOUDFLARE_API_TOKEN": cfg.cloudflare_api_token.as_deref().map(mask_secret).unwrap_or_default(),
            "CLOUDFLARE_API_TOKEN_SET": cfg.cloudflare_api_token.as_deref().is_some_and(|s| !s.is_empty()),
            "CLOUDFLARE_DOMAINS": cfg.cloudflare_domains.join(", "),
            "CLOUDFLARE_DOMAINS2": cfg.cloudflare_domains2.join(", "),
            "CLOUDFLARE_DOMAINS3": cfg.cloudflare_domains3.join(", "),
            "DNS_TTL": cfg.dns_ttl,
            "RECORD_COUNT": cfg.record_count,
            "HTTP_PROBE_URL": cfg.http_probe_url,
            "HTTP_SPEEDTEST_URL": cfg.http_speedtest_url.clone().unwrap_or_default(),
            "HTTP_PROBE_HEADERS": format_headers(&cfg.http_probe_headers),
            "HTTP_PROBE_TIMEOUT_MS": cfg.http_probe_timeout_ms,
            "HTTP_SPEEDTEST_TIMEOUT_MS": cfg.http_speedtest_timeout_ms,
            "HTTP_SPEEDTEST_IDLE_TIMEOUT_MS": cfg.http_speedtest_idle_timeout_ms,
            "MAX_IPS": cfg.max_ips,
            "TCP_THREADS": cfg.tcp_threads,
            "TCP_TIMEOUT_MS": cfg.tcp_timeout_ms,
            "EXTRA_COLD_PROBES": cfg.extra_cold_probes,
            "PROXY_ANOMALY_MS": cfg.proxy_anomaly_ms,
            "COLO_ALLOW": cfg.colo_allow.join(", "),
            "COLO_BLOCK": cfg.colo_block.join(", "),
            "MIN_SPEED_MBPS": cfg.min_speed_mbps,
            "TARGET_SPEED_MBPS": cfg.target_speed_mbps,
            "BANDWIDTH_PRIORITY": cfg.bandwidth_priority,
            "RUN_MINUTES": cfg.run_minutes,
            "DRY_RUN": cfg.dry_run,
            "HEALTH_CHECK_ENABLED": cfg.health_check_enabled,
            "DNS_PROPAGATION_ENABLED": cfg.dns_propagation_enabled,
            "DNS_PROPAGATION_POLL_SECS": cfg.dns_propagation_poll_secs,
            "DNS_PROPAGATION_MAX_WAIT_SECS": cfg.dns_propagation_max_wait_secs,
            "WEBHOOK_URL": cfg.webhook_url.as_deref().map(mask_url).unwrap_or_default(),
            "WEBHOOK_URL_SET": cfg.webhook_url.as_deref().is_some_and(|s| !s.is_empty()),
            "WEBHOOK_HEADERS": if cfg.webhook_headers.is_empty() { "" } else { "****" },
            "WEBHOOK_TEMPLATE": cfg.webhook_template.clone().unwrap_or_default(),
            "WEB_USERNAME": cfg.web_username,
            "WEB_PASSWORD_SET": cfg.web_password.as_deref().is_some_and(|s| !s.is_empty()),
        },
        "persisted_keys": db_overrides.keys().cloned().collect::<Vec<_>>(),
    })))
}

#[derive(Deserialize)]
pub struct PutSettingsPayload {
    pub settings: HashMap<String, serde_json::Value>,
}

const ALLOWED_SETTING_KEYS: &[&str] = &[
    "CLOUDFLARE_API_TOKEN",
    "CLOUDFLARE_DOMAINS",
    "CLOUDFLARE_DOMAINS2",
    "CLOUDFLARE_DOMAINS3",
    "DNS_TTL",
    "RECORD_COUNT",
    "HTTP_PROBE_URL",
    "HTTP_SPEEDTEST_URL",
    "HTTP_PROBE_HEADERS",
    "HTTP_PROBE_TIMEOUT_MS",
    "HTTP_SPEEDTEST_TIMEOUT_MS",
    "HTTP_SPEEDTEST_IDLE_TIMEOUT_MS",
    "MAX_IPS",
    "TCP_THREADS",
    "TCP_TIMEOUT_MS",
    "EXTRA_COLD_PROBES",
    "PROXY_ANOMALY_MS",
    "COLO_ALLOW",
    "COLO_BLOCK",
    "MIN_SPEED_MBPS",
    "TARGET_SPEED_MBPS",
    "BANDWIDTH_PRIORITY",
    "RUN_MINUTES",
    "DRY_RUN",
    "HEALTH_CHECK_ENABLED",
    "DNS_PROPAGATION_ENABLED",
    "DNS_PROPAGATION_POLL_SECS",
    "DNS_PROPAGATION_MAX_WAIT_SECS",
    "WEBHOOK_URL",
    "WEBHOOK_HEADERS",
    "WEBHOOK_TEMPLATE",
    "WEB_USERNAME",
    "WEB_PASSWORD",
];

const SECRET_KEYS: &[&str] = &[
    "CLOUDFLARE_API_TOKEN",
    "WEBHOOK_URL",
    "WEBHOOK_HEADERS",
    "WEB_PASSWORD",
];

pub async fn put_settings(
    State(state): State<WebState>,
    Json(payload): Json<PutSettingsPayload>,
) -> ApiResult<serde_json::Value> {
    let mut to_upsert: Vec<(String, String)> = Vec::new();
    let mut to_delete: Vec<String> = Vec::new();

    for (raw_key, val) in payload.settings {
        let key = raw_key.trim().to_ascii_uppercase();
        if !ALLOWED_SETTING_KEYS.contains(&key.as_str()) {
            continue;
        }
        let val_str = match val {
            serde_json::Value::String(s) => s.trim().to_string(),
            serde_json::Value::Bool(b) => b.to_string(),
            serde_json::Value::Number(n) => n.to_string(),
            serde_json::Value::Null => String::new(),
            other => other.to_string(),
        };

        // Keep existing secret untouched if client submitted blank or masked placeholder
        if SECRET_KEYS.contains(&key.as_str())
            && (val_str.is_empty() || val_str.contains("****"))
        {
            continue;
        }

        if val_str.is_empty() {
            to_delete.push(key);
        } else {
            to_upsert.push((key, val_str));
        }
    }

    // Validate candidate config before persisting!
    let mut candidate_map = state
        .runtime
        .db
        .get_all_settings()
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    for k in &to_delete {
        candidate_map.remove(k);
    }
    for (k, v) in &to_upsert {
        candidate_map.insert(k.clone(), v.clone());
    }
    let mut test_cfg = AppConfig::from_env();
    test_cfg.apply_db_overrides(&candidate_map);
    if let Err(errs) = test_cfg.validate() {
        return Err(err_resp(StatusCode::BAD_REQUEST, errs.join("；")));
    }

    let now = Utc::now().timestamp();
    for k in &to_delete {
        let _ = state.runtime.db.delete_setting(k);
    }
    if !to_upsert.is_empty() {
        state
            .runtime
            .db
            .set_settings_batch(&to_upsert, now)
            .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    }

    state
        .runtime
        .reload_config_from_db()
        .await
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    tracing::info!(
        updated = to_upsert.len(),
        cleared = to_delete.len(),
        "Web 配置已保存并热生效"
    );

    Ok(Json(serde_json::json!({
        "ok": true,
        "updated": to_upsert.len(),
        "cleared": to_delete.len()
    })))
}

// ── POST /api/actions/* ──────────────────────────────────────────────────────

pub async fn action_select(State(state): State<WebState>) -> ApiResult<serde_json::Value> {
    let busy = state.runtime.status.read().await.running_action;
    if busy {
        return Err(err_resp(
            StatusCode::CONFLICT,
            "当前已有任务正在执行中，请等待本轮完成",
        ));
    }
    state
        .runtime
        .cmd_tx
        .try_send(SchedulerCommand::RunSelection {
            trigger: "manual".into(),
        })
        .map_err(|_| err_resp(StatusCode::SERVICE_UNAVAILABLE, "调度队列繁忙，请稍后重试"))?;

    Ok(Json(serde_json::json!({
        "ok": true,
        "message": "已触发全量优选，请关注实时状态与日志"
    })))
}

pub async fn action_revalidate(State(state): State<WebState>) -> ApiResult<serde_json::Value> {
    let busy = state.runtime.status.read().await.running_action;
    if busy {
        return Err(err_resp(
            StatusCode::CONFLICT,
            "当前已有任务正在执行中，请等待本轮完成",
        ));
    }
    state
        .runtime
        .cmd_tx
        .try_send(SchedulerCommand::RevalidateCurrent)
        .map_err(|_| err_resp(StatusCode::SERVICE_UNAVAILABLE, "调度队列繁忙，请稍后重试"))?;

    Ok(Json(serde_json::json!({
        "ok": true,
        "message": "已触发当前 IP 复检"
    })))
}

#[derive(Deserialize, Default)]
pub struct TestCfPayload {
    pub token: Option<String>,
    pub domains: Option<Vec<String>>,
}

pub async fn action_test_cf(
    State(state): State<WebState>,
    Json(payload): Json<TestCfPayload>,
) -> ApiResult<serde_json::Value> {
    let cfg = state.runtime.config.read().await.clone();
    let token = payload
        .token
        .filter(|t| !t.trim().is_empty() && !t.contains("****"))
        .or(cfg.cloudflare_api_token.clone())
        .ok_or_else(|| err_resp(StatusCode::BAD_REQUEST, "请先填写或保存 CLOUDFLARE_API_TOKEN"))?;

    let cf = CloudflareDnsProvider::new(token)
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let status = cf
        .verify_token()
        .await
        .map_err(|e| err_resp(StatusCode::BAD_REQUEST, format!("Token 校验失败: {e:#}")))?;

    let domains = payload
        .domains
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| cfg.all_domains());

    let mut zone_checks = Vec::new();
    for d in domains {
        match cf.resolve_zone(&d).await {
            Ok(Some(z)) => zone_checks.push(serde_json::json!({
                "domain": d,
                "ok": true,
                "zone": z.name,
                "zone_id": z.id
            })),
            Ok(None) => zone_checks.push(serde_json::json!({
                "domain": d,
                "ok": false,
                "error": "未找到对应 Zone"
            })),
            Err(e) => zone_checks.push(serde_json::json!({
                "domain": d,
                "ok": false,
                "error": e.to_string()
            })),
        }
    }

    Ok(Json(serde_json::json!({
        "ok": true,
        "token_status": status,
        "zones": zone_checks
    })))
}

#[derive(Deserialize, Default)]
pub struct TestWebhookPayload {
    pub url: Option<String>,
    pub template: Option<String>,
}

pub async fn action_test_webhook(
    State(state): State<WebState>,
    Json(payload): Json<TestWebhookPayload>,
) -> ApiResult<serde_json::Value> {
    let cfg = state.runtime.config.read().await.clone();
    let url = payload
        .url
        .filter(|u| !u.trim().is_empty() && !u.contains("****"))
        .or(cfg.webhook_url.clone())
        .ok_or_else(|| err_resp(StatusCode::BAD_REQUEST, "请先填写或保存 WEBHOOK_URL"))?;

    let template = payload.template.or(cfg.webhook_template.clone());
    let ev = WebhookEvent::new(
        WebhookEventKind::Test,
        concat!(
            "这是一条来自 cf-smart-dns v",
            env!("CARGO_PKG_VERSION"),
            " 的 Webhook 连通性测试消息。"
        ),
    );

    state
        .runtime
        .notifier
        .send(&url, &cfg.webhook_headers, template.as_deref(), &ev)
        .await
        .map_err(|e| err_resp(StatusCode::BAD_REQUEST, format!("Webhook 推送失败: {e:#}")))?;

    Ok(Json(serde_json::json!({
        "ok": true,
        "message": "测试消息已成功推送"
    })))
}

#[derive(Deserialize, Default)]
pub struct ImportLegacyPayload {
    pub dir_path: Option<String>,
    pub seed_pool_json: Option<String>,
    pub subnet_scores_json: Option<String>,
    pub switch_state_json: Option<String>,
}

pub async fn action_import_legacy(
    State(state): State<WebState>,
    Json(payload): Json<ImportLegacyPayload>,
) -> ApiResult<LegacyImportReport> {
    let report = if let Some(dir) = payload.dir_path.filter(|s| !s.trim().is_empty()) {
        import_legacy_dir(&state.runtime.db, Path::new(dir.trim()))
            .map_err(|e| err_resp(StatusCode::BAD_REQUEST, format!("{e:#}")))?
    } else {
        import_legacy_payloads(
            &state.runtime.db,
            payload.seed_pool_json.as_deref(),
            payload.subnet_scores_json.as_deref(),
            payload.switch_state_json.as_deref(),
        )
        .map_err(|e| err_resp(StatusCode::BAD_REQUEST, format!("{e:#}")))?
    };

    tracing::info!(
        seeds = report.seeds_imported,
        subnets = report.subnets_imported,
        "Web 端导入旧版数据成功"
    );

    Ok(Json(report))
}

// ── GET /api/changelog ───────────────────────────────────────────────────────

pub async fn get_changelog() -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "current": env!("CARGO_PKG_VERSION"),
        "releases": [
            {
                "version": "1.1.0",
                "date": "2027-01-02",
                "title": "机房拓扑感知筛选漏斗与同窗并发精测",
                "highlights": [
                    "机房拓扑感知筛选漏斗：80/20 聚焦多主机抽样（单 /24 最多 4 主机）、网段 colo 记忆与 SQLite v2 历史自动回填，粗筛/精测/种子池全链路启用两趟单机房软配额",
                    "4 路同窗并发精测与防横跳切换守卫：单轮优选耗时压缩约 5 倍（~530s → ~90s），新增同/跨机房差异化切换门槛（同机房平稳态 ≥25%/35分、劣化态 ≥35%/60分）抑制赢家诅咒",
                    "下载测速首 128 KB 慢启动预热扣除与低速轮异机房代表补测：还原长肥管道真实稳态吞吐，最多追加 2 个异机房榜首补测并免除 HTTP 合格网段的测速超时重罚",
                    "状态机边界收口与看板升级：快切 5 种子并发探测、小大盘水位双向同步与目标慢阈值校验，修复主循环 regime 并发写回竞态，优质 /24 网段榜新增机房三字码徽章"
                ]
            },
            {
                "version": "1.0.1",
                "date": "2026-12-26",
                "title": "种子池僵尸种子修复与健康监测 TLS 会话复用",
                "highlights": [
                    "修复种子池「僵尸种子」锁死问题：本轮精测过的已有种子即使未进入 Top 5 下载测速或被带宽软淘汰，也会回写最新真实评分并按序更新，避免劣化节点长期霸占种子槽位挤出优质节点",
                    "优化独立健康监测复用 rustls::ClientConfig TLS 会话缓存，消除每 3 分钟重建证书库开销并对齐主优选的冷启动 TLS 观测口径"
                ]
            },
            {
                "version": "1.0.0",
                "date": "2026-12-26",
                "title": "Rust 全栈单二进制架构 · 大盘态势感知与动态自适应引擎",
                "highlights": [
                    "全新 Rust + SQLite (WAL) + React 19 单二进制全栈架构，镜像仅 ~15MB、常驻内存 ~8MB，无需 NET_RAW 权限",
                    "hyper 1.x + tokio-rustls 显式单连接精测：一次精测精确拆解 TCP / TLS / TTFB / 稳态 / 下载吞吐与 CF-RAY 机房三字码",
                    "不看时钟只看大盘的环境态势引擎：EMA (α=0.5) + 迟滞回差两档态（平稳 / 劣化），精准覆盖早高峰、晚高峰与突发性全天拥堵",
                    "零滞后动态带宽门槛 + 连续带宽罚分（最高 +45%）+ 未测速尾部反超 Bug 彻底修复",
                    "稳态健康监测（1 冷 + 2 热）+ 5 种子实时小大盘快切：精准区分单点故障与全网刚劣化，杜绝连环误切",
                    "网段表采用轮内相对分 [180..420] 学习，叠加强制直连 + 透明代理防呆（TCP 中位 < 5ms 自动熔断写库）",
                    "Cloudflare DNS 更新显式指定 TTL=60（可配 60..3600 或 Auto）并支持多 A 记录容灾与端到端传播延迟追踪",
                    "全新暗色曜石玻璃质感 Web 看板、SSE 零延迟实时日志、24h/7d/30d 趋势图表与旧版 /data 一键无缝迁移"
                ]
            }
        ]
    }))
}

fn format_headers(headers: &[(String, String)]) -> String {
    headers
        .iter()
        .map(|(k, v)| format!("{k}:{v}"))
        .collect::<Vec<_>>()
        .join("; ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use base64::Engine as _;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    use crate::db::Database;
    use crate::logs::LogHub;
    use crate::scheduler::{AppRuntime, SchedulerTimings};
    use crate::web::{CSRF_ACTION_HEADER, build_router};

    fn make_test_state(password: Option<&str>) -> WebState {
        let db = Database::open_in_memory().unwrap();
        let cfg = AppConfig {
            web_password: password.map(|s| s.to_string()),
            ..AppConfig::default()
        };
        let (runtime, _rx) = AppRuntime::new(db, cfg, SchedulerTimings::fast());
        WebState {
            runtime,
            logs: LogHub::new(),
        }
    }

    #[tokio::test]
    async fn api_overview_changelog_csrf_and_basic_auth_work() {
        let state = make_test_state(Some("secret123"));
        let app = build_router(state);

        // 1. Missing Basic Auth -> 401
        let r_unauth = app
            .clone()
            .oneshot(Request::builder().uri("/api/overview").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(r_unauth.status(), StatusCode::UNAUTHORIZED);

        let auth_hdr = format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode("admin:secret123")
        );

        // 2. Valid Basic Auth -> 200 overview JSON
        let r_ok = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/overview")
                    .header("authorization", &auth_hdr)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(r_ok.status(), StatusCode::OK);
        let bytes = r_ok.into_body().collect().await.unwrap().to_bytes();
        let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(v["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(v["runtime"]["regime"], "normal");

        // 3. Mutating PUT without CSRF header -> 403
        let r_csrf = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/api/settings")
                    .header("authorization", &auth_hdr)
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"settings":{"DNS_TTL":120}}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(r_csrf.status(), StatusCode::FORBIDDEN);

        // 4. Mutating PUT with CSRF header -> 200 and hot-updates config
        let r_put = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/api/settings")
                    .header("authorization", &auth_hdr)
                    .header(CSRF_ACTION_HEADER, "1")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"settings":{"DNS_TTL":120}}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(r_put.status(), StatusCode::OK);

        // 5. Changelog endpoint returns current version and latest 1.1.0 release entry
        let r_cl = app
            .oneshot(
                Request::builder()
                    .uri("/api/changelog")
                    .header("authorization", &auth_hdr)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(r_cl.status(), StatusCode::OK);
        let cl_bytes = r_cl.into_body().collect().await.unwrap().to_bytes();
        let cl: serde_json::Value = serde_json::from_slice(&cl_bytes).unwrap();
        assert_eq!(cl["current"], env!("CARGO_PKG_VERSION"));
        assert_eq!(cl["releases"][0]["version"], "1.1.0");
    }
}
