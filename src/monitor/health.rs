use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use rustls::ClientConfig;
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, RwLock};

use crate::config::AppConfig;
use crate::db::{Database, MetricPoint, NewEventRecord};
use crate::dns::{CloudflareDnsProvider, DnsProvider, PropagationTracker};
use crate::monitor::notify::{WebhookEvent, WebhookEventKind, WebhookNotifier};
use crate::probe::{ColoFilter, HttpProber, default_tls_config};
use crate::strategy::regime::{Regime, RegimeEngine};
use crate::strategy::score::ProbeScore;
use crate::strategy::seed::SeedPool;
use crate::strategy::switch::{
    QuickSwitchDecision, SeedQuickProbe, compute_health_slow_threshold, evaluate_quick_switch,
};

pub const HEALTH_NORMAL_INTERVAL: Duration = Duration::from_secs(180);
pub const HEALTH_YELLOW_INTERVAL: Duration = Duration::from_secs(60);
pub const HEALTH_BAD_THRESHOLD: u32 = 3;
pub const HEALTH_PROBE_COUNT: usize = 3; // 1 cold + 2 warm on single reused connection
pub const HEALTH_PROBE_INTERVAL: Duration = Duration::from_millis(300);
pub const QUICK_SWITCH_SEED_COUNT: usize = 5;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HealthCheckSnapshot {
    pub enabled: bool,
    pub last_check_at: Option<i64>,
    pub bad_streak: u32,
    pub yellow_card: bool,
    pub last_warm_ms: Option<f64>,
    pub last_threshold_ms: Option<f64>,
    pub last_status: String,
}

#[derive(Clone)]
pub struct HealthMonitorDeps {
    pub db: Database,
    pub config: Arc<RwLock<AppConfig>>,
    pub switch_lock: Arc<Mutex<()>>,
    pub propagation: PropagationTracker,
    pub notifier: WebhookNotifier,
    pub snapshot: Arc<RwLock<HealthCheckSnapshot>>,
}

/// Independent steady-state health monitor + 5-seed small-cohort quick switcher (Spec §3.3).
pub struct HealthMonitor {
    deps: HealthMonitorDeps,
    /// Shared TLS client config to reuse rustls's TLS 1.3 session cache and embedded
    /// `webpki-roots` store across periodic health ticks.
    tls_config: Option<Arc<ClientConfig>>,
}

impl HealthMonitor {
    pub fn new(deps: HealthMonitorDeps) -> Self {
        let tls_config = match default_tls_config() {
            Ok(cfg) => Some(cfg),
            Err(e) => {
                tracing::warn!(error = %e, "初始化健康监测共享 TLS 配置失败，将在探测时回退重建");
                None
            }
        };
        Self { deps, tls_config }
    }

    /// Run continuously until `shutdown` signal triggers.
    pub async fn run_loop(&self, mut shutdown: tokio::sync::watch::Receiver<bool>) {
        let mut bad_streak: u32 = 0;

        loop {
            let interval = if bad_streak > 0 {
                HEALTH_YELLOW_INTERVAL
            } else {
                HEALTH_NORMAL_INTERVAL
            };

            tokio::select! {
                _ = shutdown.changed() => {
                    if *shutdown.borrow() {
                        tracing::info!("独立健康监测已停止");
                        break;
                    }
                }
                _ = tokio::time::sleep(interval) => {
                    bad_streak = self.tick(bad_streak).await;
                }
            }
        }
    }

    /// Execute one health check cycle. Returns updated `bad_streak`.
    pub async fn tick(&self, mut bad_streak: u32) -> u32 {
        let cfg = self.deps.config.read().await.clone();
        if !cfg.health_check_enabled {
            let mut snap = self.deps.snapshot.write().await;
            snap.enabled = false;
            snap.last_status = "已禁用".to_string();
            return 0;
        }

        let state = match self.deps.db.get_runtime_state() {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!(error = %e, "健康监测读取 runtime_state 失败");
                return bad_streak;
            }
        };

        let Some(cur_ip_str) = state.current_ip.as_deref() else {
            let mut snap = self.deps.snapshot.write().await;
            snap.enabled = true;
            snap.last_status = "等待首次优选分配 IP".to_string();
            return 0;
        };
        let Ok(cur_ip) = cur_ip_str.parse::<IpAddr>() else {
            return 0;
        };

        let Ok(probe_url) = cfg.probe_uri() else {
            return bad_streak;
        };
        let timeout = Duration::from_millis(cfg.http_probe_timeout_ms);
        let colo_filter = ColoFilter::new(cfg.colo_allow.clone(), cfg.colo_block.clone());
        let prober = match &self.tls_config {
            Some(tls_config) => HttpProber::with_shared_tls(
                probe_url,
                timeout,
                cfg.http_probe_headers.clone(),
                colo_filter,
                Arc::clone(tls_config),
            ),
            None => match HttpProber::new(
                probe_url,
                timeout,
                cfg.http_probe_headers.clone(),
                colo_filter,
            ) {
                Ok(p) => p,
                Err(_) => return bad_streak,
            },
        };

        let threshold_ms = compute_health_slow_threshold(state.env_warm_ms);
        let now = Utc::now().timestamp();

        // Single reused connection: 1 cold + 2 warm (~3s), judge ONLY by steady warm latency & hard failure
        let stats = prober
            .probe_connection(
                cur_ip,
                HEALTH_PROBE_COUNT,
                HEALTH_PROBE_INTERVAL,
                HEALTH_PROBE_INTERVAL,
                2,
            )
            .await;
        let scored = ProbeScore::compute(&stats);
        let hard_failed = stats.skip_node || stats.success < 2 || !scored.valid;
        let is_slow = !hard_failed && scored.warm_ms > threshold_ms;
        let is_bad = hard_failed || is_slow;

        let _ = self.deps.db.insert_metric(&MetricPoint {
            ts: now,
            source: "health".to_string(),
            ip: cur_ip.to_string(),
            colo: stats.colo.clone().or(state.current_colo.clone()),
            regime: state.regime.clone(),
            tcp_ms: stats.tcp_ms,
            tls_ms: stats.tls_ms,
            cold_ms: if scored.cold_ms > 0.0 {
                Some(scored.cold_ms)
            } else {
                None
            },
            warm_ms: scored.warm_ms,
            mbps: state.current_mbps,
            ok: !hard_failed,
        });

        if !is_bad {
            if bad_streak > 0 {
                let msg = format!(
                    "当前 IP {cur_ip} 恢复正常（稳态 {:.1}ms ≤ 阈值 {:.0}ms），解除黄牌",
                    scored.warm_ms, threshold_ms
                );
                tracing::info!("{msg}");
                let _ = self.deps.db.insert_event(&NewEventRecord {
                    ts: now,
                    category: "health".into(),
                    level: "info".into(),
                    ip: Some(cur_ip.to_string()),
                    target_ip: None,
                    metric_ms: Some(scored.warm_ms),
                    threshold: Some(threshold_ms),
                    message: msg,
                });
            }
            let mut snap = self.deps.snapshot.write().await;
            snap.enabled = true;
            snap.last_check_at = Some(now);
            snap.bad_streak = 0;
            snap.yellow_card = false;
            snap.last_warm_ms = Some(scored.warm_ms);
            snap.last_threshold_ms = Some(threshold_ms);
            snap.last_status = format!("正常 ({:.1}ms ≤ {:.0}ms)", scored.warm_ms, threshold_ms);
            return 0;
        }

        bad_streak += 1;
        let reason = if hard_failed {
            format!(
                "健康探测硬失败 ({}/{}): {}",
                stats.success,
                stats.total,
                stats.error.as_deref().unwrap_or("连接异常")
            )
        } else {
            format!(
                "稳态延迟偏慢 {:.1}ms > 动态阈值 {:.0}ms",
                scored.warm_ms, threshold_ms
            )
        };

        let warn_msg = format!(
            "当前 IP {cur_ip} 黄牌 {bad_streak}/{HEALTH_BAD_THRESHOLD}：{reason}"
        );
        tracing::warn!("{warn_msg}");
        let _ = self.deps.db.insert_event(&NewEventRecord {
            ts: now,
            category: "health".into(),
            level: "warn".into(),
            ip: Some(cur_ip.to_string()),
            target_ip: None,
            metric_ms: if hard_failed { None } else { Some(scored.warm_ms) },
            threshold: Some(threshold_ms),
            message: warn_msg,
        });

        {
            let mut snap = self.deps.snapshot.write().await;
            snap.enabled = true;
            snap.last_check_at = Some(now);
            snap.bad_streak = bad_streak;
            snap.yellow_card = true;
            snap.last_warm_ms = if hard_failed { None } else { Some(scored.warm_ms) };
            snap.last_threshold_ms = Some(threshold_ms);
            snap.last_status = format!("黄牌 {bad_streak}/{HEALTH_BAD_THRESHOLD} ({reason})");
        }

        if bad_streak < HEALTH_BAD_THRESHOLD {
            return bad_streak;
        }

        // 3 consecutive bad checks -> execute 5-seed real-time small-cohort quick switch!
        self.execute_quick_switch(
            &cfg,
            &prober,
            cur_ip,
            hard_failed,
            if hard_failed { None } else { Some(scored.warm_ms) },
            threshold_ms,
        )
        .await;

        // Reset streak after quick-switch decision so we don't thrash every 60s
        let mut snap = self.deps.snapshot.write().await;
        snap.bad_streak = 0;
        snap.yellow_card = false;
        0
    }

    async fn execute_quick_switch(
        &self,
        cfg: &AppConfig,
        prober: &HttpProber,
        expected_ip: IpAddr,
        current_hard_failed: bool,
        current_warm_ms: Option<f64>,
        threshold_ms: f64,
    ) {
        let now = Utc::now().timestamp();
        let seed_rows = self.deps.db.load_seeds().unwrap_or_default();
        let pool = SeedPool::from_rows(&seed_rows);
        let candidates = pool.candidates_for_quick_switch(Some(expected_ip), QUICK_SWITCH_SEED_COUNT);

        if candidates.is_empty() {
            let msg = format!("快切跳过：种子库无除 {expected_ip} 外的可用候选");
            tracing::warn!("{msg}");
            let _ = self.deps.db.insert_event(&NewEventRecord {
                ts: now,
                category: "health".into(),
                level: "warn".into(),
                ip: Some(expected_ip.to_string()),
                target_ip: None,
                metric_ms: current_warm_ms,
                threshold: Some(threshold_ms),
                message: msg,
            });
            return;
        }

        tracing::info!(
            current_ip = %expected_ip,
            seed_count = candidates.len(),
            "触发快切：开始对 Top 5 种子执行并发实时小大盘稳态探测"
        );

        let mut handles = Vec::with_capacity(candidates.len());
        for seed in candidates {
            let prober = prober.clone();
            handles.push(tokio::spawn(async move {
                let stats = prober
                    .probe_connection(
                        seed.ip,
                        HEALTH_PROBE_COUNT,
                        HEALTH_PROBE_INTERVAL,
                        HEALTH_PROBE_INTERVAL,
                        2,
                    )
                    .await;
                let scored = ProbeScore::compute(&stats);
                if !stats.skip_node && stats.success >= 2 && scored.valid {
                    Some(SeedQuickProbe {
                        ip: seed.ip,
                        colo: stats.colo.or(seed.colo),
                        warm_ms: scored.warm_ms,
                        cold_ms: scored.cold_ms,
                        score: scored.score,
                        mbps: seed.mbps,
                    })
                } else {
                    None
                }
            }));
        }

        let mut measured = Vec::new();
        for handle in handles {
            if let Ok(Some(probe)) = handle.await {
                measured.push(probe);
            }
        }

        if measured.is_empty() {
            let msg = format!("快切跳过：5 种子实时探测全部不可用（当前 {expected_ip}）");
            tracing::warn!("{msg}");
            let _ = self.deps.db.insert_event(&NewEventRecord {
                ts: now,
                category: "health".into(),
                level: "warn".into(),
                ip: Some(expected_ip.to_string()),
                target_ip: None,
                metric_ms: current_warm_ms,
                threshold: Some(threshold_ms),
                message: msg,
            });
            return;
        }

        let mut pending_webhooks: Vec<WebhookEvent> = Vec::new();
        {
            let _guard = self.deps.switch_lock.lock().await;
            let Ok(mut st) = self.deps.db.get_runtime_state() else {
                return;
            };

            // Whenever >=3 seeds responded, ALWAYS sync RegimeEngine (whether switching or skipping!)
            if measured.len() >= 3 {
                let mut engine = RegimeEngine::from_persisted(
                    Regime::from_db_str(&st.regime),
                    st.env_warm_ms,
                    st.env_speed_mbps,
                    st.regime_since,
                );
                let warm_samples: Vec<f64> = measured.iter().map(|m| m.warm_ms).collect();
                let reg_up = engine.update_from_health_cohort(&warm_samples, now);
                st.env_warm_ms = reg_up.env_warm_ms;
                st.regime = reg_up.current.as_str().to_string();
                st.regime_since = engine.regime_since;
                let _ = self.deps.db.save_runtime_state(&st);

                if reg_up.transitioned {
                    let rmsg = format!(
                        "小大盘主动感知环境态势切换：{} → {}（env_warm={:.1}ms）",
                        reg_up.previous.label_zh(),
                        reg_up.current.label_zh(),
                        reg_up.env_warm_ms
                    );
                    let _ = self.deps.db.insert_event(&NewEventRecord {
                        ts: now,
                        category: "regime".into(),
                        level: "info".into(),
                        ip: Some(expected_ip.to_string()),
                        target_ip: None,
                        metric_ms: Some(reg_up.env_warm_ms),
                        threshold: None,
                        message: rmsg.clone(),
                    });
                    let mut ev = WebhookEvent::new(WebhookEventKind::RegimeChanged, rmsg);
                    ev.regime = Some(reg_up.current.as_str().into());
                    ev.ip = Some(expected_ip.to_string());
                    pending_webhooks.push(ev);
                }
            }

            let eff_threshold = compute_health_slow_threshold(st.env_warm_ms);
            let decision = evaluate_quick_switch(
                current_hard_failed,
                current_warm_ms,
                &measured,
                eff_threshold,
            );

            match decision {
                QuickSwitchDecision::SkipNoHealthySeeds => {}
                QuickSwitchDecision::NetworkDegradedSkip {
                    cohort_warm_median,
                    best_seed_ip,
                    best_seed_warm_ms,
                    current_warm_ms: cur_ms,
                } => {
                    let detail = if best_seed_warm_ms > eff_threshold {
                        format!(
                            "最优种子 {best_seed_ip} ({:.1}ms) 亦超动态慢阈值 {:.0}ms",
                            best_seed_warm_ms, eff_threshold
                        )
                    } else {
                        format!(
                            "最优种子 {best_seed_ip} ({:.1}ms) 未较当前 {expected_ip} ({:.1}ms) 快 ≥25%",
                            best_seed_warm_ms, cur_ms
                        )
                    };
                    let msg = format!(
                        "快切跳过（判定全网刚劣化）：种子稳态中位 {:.1}ms，{detail}，当前大盘水位 {:.1}ms",
                        cohort_warm_median, st.env_warm_ms
                    );
                    tracing::info!("{msg}");
                    let _ = self.deps.db.insert_event(&NewEventRecord {
                        ts: now,
                        category: "health".into(),
                        level: "info".into(),
                        ip: Some(expected_ip.to_string()),
                        target_ip: Some(best_seed_ip.to_string()),
                        metric_ms: Some(cohort_warm_median),
                        threshold: Some(eff_threshold),
                        message: msg,
                    });
                }
                QuickSwitchDecision::Switch { target, reason, .. } => {
                    if st.current_ip.as_deref() != Some(&expected_ip.to_string()) {
                        tracing::info!(
                            expected = %expected_ip,
                            actual = ?st.current_ip,
                            "快切取消：主流程已变更当前 IP"
                        );
                    } else {
                        let dns_ok = sync_rank0_dns(
                            cfg,
                            &[target.ip],
                            &self.deps.propagation,
                            &self.deps.db,
                            &self.deps.notifier,
                            "快切",
                        )
                        .await;
                        if dns_ok {
                            // Spec §3.3: write the seed's REAL steady-state score (never 0!)
                            st.current_ip = Some(target.ip.to_string());
                            st.current_colo = target.colo.clone();
                            st.current_score = target.score;
                            st.current_warm_ms = target.warm_ms;
                            st.current_cold_ms = target.cold_ms;
                            st.current_mbps = target.mbps;
                            st.last_switch_at = Some(now);
                            st.consec_failures = 0;
                            let _ = self.deps.db.save_runtime_state(&st);

                            let msg = format!(
                                "快切完成：{expected_ip} → {}（机房 {}，稳态 {:.1}ms，评分 {:.1}；{reason}）",
                                target.ip,
                                target.colo.as_deref().unwrap_or("?"),
                                target.warm_ms,
                                target.score
                            );
                            tracing::warn!("{msg}");
                            let _ = self.deps.db.insert_event(&NewEventRecord {
                                ts: now,
                                category: "switch".into(),
                                level: "warn".into(),
                                ip: Some(expected_ip.to_string()),
                                target_ip: Some(target.ip.to_string()),
                                metric_ms: Some(target.warm_ms),
                                threshold: Some(eff_threshold),
                                message: msg.clone(),
                            });

                            let mut ev = WebhookEvent::new(WebhookEventKind::FailoverSwitch, msg);
                            ev.ip = Some(expected_ip.to_string());
                            ev.target_ip = Some(target.ip.to_string());
                            ev.regime = Some(st.regime);
                            pending_webhooks.push(ev);
                        }
                    }
                }
            }
        }

        for ev in pending_webhooks {
            self.deps.notifier.send_if_configured(cfg, &ev).await;
        }
    }
}

pub(crate) async fn sync_rank0_dns(
    cfg: &AppConfig,
    target_ips: &[IpAddr],
    propagation: &PropagationTracker,
    db: &Database,
    notifier: &WebhookNotifier,
    tag: &str,
) -> bool {
    let domains = cfg.domains_for_rank(0);
    if domains.is_empty() {
        tracing::info!("[{tag}] 未配置 CLOUDFLARE_DOMAINS，跳过 DNS 写入（本地状态照常更新）");
        return true;
    }

    if cfg.dry_run {
        for domain in domains {
            tracing::info!(
                "[演练模式 DRY_RUN][{tag}] 本应更新 Cloudflare {domain} → {:?} (TTL={})，已跳过",
                target_ips,
                cfg.dns_ttl
            );
        }
        return true;
    }

    let Some(token) = cfg
        .cloudflare_api_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        tracing::error!("[{tag}] 缺少 CLOUDFLARE_API_TOKEN，无法更新 DNS");
        return false;
    };

    let provider = match CloudflareDnsProvider::new(token) {
        Ok(p) => p,
        Err(e) => {
            tracing::error!("[{tag}] 初始化 Cloudflare 客户端失败: {e:#}");
            return false;
        }
    };

    let mut all_ok = true;
    let now = Utc::now().timestamp();
    for domain in domains {
        match provider.sync_a_records(domain, target_ips, cfg.dns_ttl).await {
            Ok(res) => {
                tracing::info!(
                    "[{tag}] Cloudflare {domain} → {:?} (TTL={}, updated={}, +{} ~{} -{} ={})",
                    target_ips,
                    cfg.dns_ttl,
                    res.updated,
                    res.created,
                    res.modified,
                    res.deleted,
                    res.unchanged
                );
                if res.updated && cfg.dns_propagation_enabled {
                    propagation.notify_updated(
                        provider.provider_name().to_string(),
                        domain.clone(),
                        target_ips[0],
                        cfg.dns_ttl,
                        Duration::from_secs(cfg.dns_propagation_poll_secs),
                        Duration::from_secs(cfg.dns_propagation_max_wait_secs),
                    );
                }
            }
            Err(e) => {
                all_ok = false;
                let msg = format!("[{tag}] Cloudflare 更新 {domain} → {:?} 失败: {e:#}", target_ips);
                tracing::error!("{msg}");
                let _ = db.insert_event(&NewEventRecord {
                    ts: now,
                    category: "dns".into(),
                    level: "error".into(),
                    ip: None,
                    target_ip: target_ips.first().map(|ip| ip.to_string()),
                    metric_ms: None,
                    threshold: None,
                    message: msg.clone(),
                });
                let mut ev = WebhookEvent::new(WebhookEventKind::DnsUpdateFailed, msg);
                ev.target_ip = target_ips.first().map(|ip| ip.to_string());
                notifier.send_if_configured(cfg, &ev).await;
            }
        }
    }

    all_ok
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    use bytes::Bytes;
    use http::{Response, StatusCode};
    use http_body_util::Full;
    use hyper::body::Incoming;
    use hyper::service::service_fn;
    use hyper_util::rt::{TokioExecutor, TokioIo};
    use tokio::net::TcpListener;
    use tokio_rustls::TlsAcceptor;
    use url::Url;

    use crate::db::SeedRow;
    use crate::probe::http::test_support::make_test_tls_pair;

    #[tokio::test]
    async fn quick_switch_concurrent_probes_sync_regime_even_when_switching() {
        let (srv_cfg, cli_cfg) = make_test_tls_pair("edge.health.local", vec![b"h2".to_vec()]);
        let acceptor = TlsAcceptor::from(srv_cfg);
        let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();

        // Simulate evening ramp-up: 127.0.0.2 (NRT) is fast (~15ms), while 127.0.0.3..=5 (SIN) are ~180ms
        // so cohort median >= 150ms -> triggers Normal -> Degraded transition AND still switches to 127.0.0.2!
        let server = tokio::spawn(async move {
            loop {
                let Ok((tcp, _)) = listener.accept().await else {
                    break;
                };
                let local_oct = match tcp.local_addr().map(|a| a.ip()) {
                    Ok(IpAddr::V4(v4)) => v4.octets()[3],
                    _ => 2,
                };
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    let Ok(tls) = acceptor.accept(tcp).await else {
                        return;
                    };
                    let io = TokioIo::new(tls);
                    let svc = service_fn(move |_req: hyper::Request<Incoming>| async move {
                        let (delay_ms, colo) = if local_oct == 2 {
                            (15u64, "NRT")
                        } else {
                            (185u64, "SIN")
                        };
                        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                        let resp = Response::builder()
                            .status(StatusCode::OK)
                            .header("cf-ray", format!("1234567890abcdef-{colo}"))
                            .body(Full::new(Bytes::from_static(b"ok")))
                            .unwrap();
                        Ok::<_, std::convert::Infallible>(resp)
                    });
                    let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                        .serve_connection(io, svc)
                        .await;
                });
            }
        });

        let db = Database::open_in_memory().unwrap();
        let mut st = db.get_runtime_state().unwrap();
        st.current_ip = Some("127.0.0.1".into());
        st.current_colo = Some("SIN".into());
        st.current_warm_ms = 340.0;
        st.regime = "normal".into();
        st.env_warm_ms = 110.0;
        db.save_runtime_state(&st).unwrap();

        db.replace_seeds(&[
            SeedRow {
                ip: "127.0.0.2".into(),
                colo: Some("NRT".into()),
                score: 115.0,
                warm_ms: 105.0,
                mbps: Some(18.0),
                consec_failures: 0,
                last_seen: 1000,
            },
            SeedRow {
                ip: "127.0.0.3".into(),
                colo: Some("SIN".into()),
                score: 105.0,
                warm_ms: 98.0,
                mbps: Some(15.0),
                consec_failures: 0,
                last_seen: 1000,
            },
            SeedRow {
                ip: "127.0.0.4".into(),
                colo: Some("SIN".into()),
                score: 108.0,
                warm_ms: 100.0,
                mbps: Some(15.0),
                consec_failures: 0,
                last_seen: 1000,
            },
            SeedRow {
                ip: "127.0.0.5".into(),
                colo: Some("SIN".into()),
                score: 110.0,
                warm_ms: 102.0,
                mbps: Some(14.0),
                consec_failures: 0,
                last_seen: 1000,
            },
        ])
        .unwrap();

        let cfg = AppConfig {
            dry_run: true,
            ..AppConfig::default()
        };
        let monitor = HealthMonitor::new(HealthMonitorDeps {
            db: db.clone(),
            config: Arc::new(RwLock::new(cfg.clone())),
            switch_lock: Arc::new(Mutex::new(())),
            propagation: PropagationTracker::new(db.clone()),
            notifier: WebhookNotifier::new(),
            snapshot: Arc::new(RwLock::new(HealthCheckSnapshot::default())),
        });

        let url = Url::parse(&format!("https://edge.health.local:{port}/")).unwrap();
        let prober = HttpProber::with_shared_tls(
            url,
            Duration::from_secs(3),
            vec![],
            ColoFilter::default(),
            cli_cfg,
        )
        .with_port_override(port);

        monitor
            .execute_quick_switch(
                &cfg,
                &prober,
                IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)),
                false,
                Some(340.0),
                220.0,
            )
            .await;

        let after = db.get_runtime_state().unwrap();
        assert_eq!(after.current_ip.as_deref(), Some("127.0.0.2"));
        assert_eq!(after.current_colo.as_deref(), Some("NRT"));
        assert_eq!(
            after.regime, "degraded",
            "RegimeEngine MUST sync to degraded even when quick-switch succeeds!"
        );
        assert!(after.env_warm_ms >= 150.0);

        let regime_events = db.list_events(Some("regime"), 10).unwrap();
        assert_eq!(regime_events.len(), 1);
        let switch_events = db.list_events(Some("switch"), 10).unwrap();
        assert_eq!(switch_events.len(), 1);

        server.abort();
    }
}
