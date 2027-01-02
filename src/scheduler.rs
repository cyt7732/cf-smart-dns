use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use chrono::Utc;
use rand::SeedableRng;
use rand::rngs::StdRng;
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, RwLock, Semaphore, mpsc};

use crate::config::AppConfig;
use crate::db::{
    Database, MetricPoint, NewEventRecord, NewRunCandidateRecord, NewRunRecord, RuntimeStateRow,
};
use crate::dns::{CloudflareDnsProvider, DnsProvider, PropagationTracker};
use crate::monitor::{
    HealthCheckSnapshot, HealthMonitor, HealthMonitorDeps, WebhookEvent, WebhookEventKind,
    WebhookNotifier,
};
use crate::probe::{
    CoarseProbeResult, ColoFilter, HttpProber, ProbeStats, SpeedTestOutcome, SpeedTester,
    TcpPingConfig, run_tcp_screen,
};
use crate::strategy::analyze_samples;
use crate::strategy::regime::{Regime, RegimeEngine, RegimeUpdate};
use crate::strategy::score::ProbeScore;
use crate::strategy::seed::{
    SEED_POOL_CAPACITY, SeedPool, normalize_colo_key, select_with_soft_colo_cap,
};
use crate::strategy::speed_gate::{
    SPEED_PENALTY_MAX_WEIGHT, ScoredCandidate, SpeedCandidateInput, SpeedGateConfig,
    apply_speed_gate,
};
use crate::strategy::subnet::{SubnetScoreTable, load_subnets_from_path_or_default, subnet_key};
use crate::strategy::switch::{SwitchEvalInput, evaluate_switch};

const TCP_PING_COUNT: usize = 4;
const TCP_MIN_RECEIVED: usize = 3;
const COARSE_CANDIDATE_COUNT: usize = 60;
const COARSE_INPUT_MAX_PER_COLO: usize = 24;
const COARSE_CONCURRENCY: usize = 6;
const COARSE_PASS_COUNT: usize = 8;
const COARSE_WINNERS_MAX_PER_COLO: usize = 4;
const SEED_REFINE_COUNT: usize = 4;
const REFINE_MAX_PER_SUBNET24: usize = 2;
const REFINE_CONCURRENCY: usize = 4;
const REFINE_PROBE_COUNT: usize = 5;
const REFINE_MIN_SUCCESS: usize = 4;
const SPEED_TEST_TARGET_COUNT: usize = 5;
const SPEED_TEST_MAX_ATTEMPTS: usize = 8;
const SPEED_TEST_SECONDARY_COLO_TOPUP: usize = 2;

#[derive(Debug, Clone)]
pub struct SchedulerTimings {
    pub coarse_probe_interval: Duration,
    pub refine_probe_min_interval: Duration,
    pub refine_probe_max_interval: Duration,
    pub refine_candidate_min_interval: Duration,
    pub refine_candidate_max_interval: Duration,
    pub extra_cold_interval: Duration,
    pub backoff_pause: Duration,
}

impl Default for SchedulerTimings {
    fn default() -> Self {
        Self {
            coarse_probe_interval: Duration::from_secs(2),
            refine_probe_min_interval: Duration::from_millis(1200),
            refine_probe_max_interval: Duration::from_millis(2000),
            refine_candidate_min_interval: Duration::ZERO,
            refine_candidate_max_interval: Duration::ZERO,
            extra_cold_interval: Duration::from_secs(2),
            backoff_pause: Duration::from_secs(60),
        }
    }
}

impl SchedulerTimings {
    /// Fast non-throttled timings for `--once --fast` local dry runs and automated tests.
    pub fn fast() -> Self {
        Self {
            coarse_probe_interval: Duration::from_millis(200),
            refine_probe_min_interval: Duration::from_millis(250),
            refine_probe_max_interval: Duration::from_millis(350),
            refine_candidate_min_interval: Duration::ZERO,
            refine_candidate_max_interval: Duration::ZERO,
            extra_cold_interval: Duration::from_millis(200),
            backoff_pause: Duration::from_secs(5),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TimingBreakdown {
    pub tcp_ms: Option<f64>,
    pub tls_ms: Option<f64>,
    pub ttfb_ms: Option<f64>,
    pub cold_ms: Option<f64>,
    pub warm_ms: Option<f64>,
    pub mbps: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonStatus {
    pub phase: String,
    pub detail: String,
    pub started_at: i64,
    pub next_run_at: Option<i64>,
    pub last_run_id: Option<i64>,
    pub running_action: bool,
    pub latest_breakdown: Option<TimingBreakdown>,
    pub eff_min_speed_mbps: Option<f64>,
    pub eff_target_mbps: Option<f64>,
}

impl DaemonStatus {
    pub fn new(now_ts: i64) -> Self {
        Self {
            phase: "idle".to_string(),
            detail: "正在初始化".to_string(),
            started_at: now_ts,
            next_run_at: None,
            last_run_id: None,
            running_action: false,
            latest_breakdown: None,
            eff_min_speed_mbps: None,
            eff_target_mbps: None,
        }
    }
}

#[derive(Debug, Clone)]
pub enum SchedulerCommand {
    RunSelection { trigger: String },
    RevalidateCurrent,
    ConfigReloaded,
}

#[derive(Debug, Clone)]
pub struct RoundOutcome {
    pub run_id: i64,
    pub assigned_ip: Option<IpAddr>,
    pub switched: bool,
    pub had_passed_candidates: bool,
    pub proxy_anomaly: bool,
}

/// Shared runtime handle accessed by scheduler, health monitor, and axum web API.
#[derive(Clone)]
pub struct AppRuntime {
    pub db: Database,
    pub config: Arc<RwLock<AppConfig>>,
    pub switch_lock: Arc<Mutex<()>>,
    pub propagation: PropagationTracker,
    pub notifier: WebhookNotifier,
    pub status: Arc<RwLock<DaemonStatus>>,
    pub health_snapshot: Arc<RwLock<HealthCheckSnapshot>>,
    pub cmd_tx: mpsc::Sender<SchedulerCommand>,
    pub timings: SchedulerTimings,
}

impl AppRuntime {
    pub fn new(
        db: Database,
        config: AppConfig,
        timings: SchedulerTimings,
    ) -> (Self, mpsc::Receiver<SchedulerCommand>) {
        let now = Utc::now().timestamp();
        let (cmd_tx, cmd_rx) = mpsc::channel(16);
        let propagation = PropagationTracker::new(db.clone());
        let notifier = WebhookNotifier::new();
        let runtime = Self {
            db,
            config: Arc::new(RwLock::new(config)),
            switch_lock: Arc::new(Mutex::new(())),
            propagation,
            notifier,
            status: Arc::new(RwLock::new(DaemonStatus::new(now))),
            health_snapshot: Arc::new(RwLock::new(HealthCheckSnapshot::default())),
            cmd_tx,
            timings,
        };
        (runtime, cmd_rx)
    }

    pub fn health_monitor(&self) -> HealthMonitor {
        HealthMonitor::new(HealthMonitorDeps {
            db: self.db.clone(),
            config: Arc::clone(&self.config),
            switch_lock: Arc::clone(&self.switch_lock),
            propagation: self.propagation.clone(),
            notifier: self.notifier.clone(),
            snapshot: Arc::clone(&self.health_snapshot),
        })
    }

    pub async fn reload_config_from_db(&self) -> Result<AppConfig> {
        let mut cfg = AppConfig::from_env();
        let db_map = self.db.get_all_settings()?;
        cfg.apply_db_overrides(&db_map);
        {
            let mut guard = self.config.write().await;
            *guard = cfg.clone();
        }
        let _ = self.cmd_tx.try_send(SchedulerCommand::ConfigReloaded);
        Ok(cfg)
    }

    async fn set_phase(&self, phase: &str, detail: impl Into<String>) {
        let mut st = self.status.write().await;
        st.phase = phase.to_string();
        st.detail = detail.into();
    }

    /// Run the daemon main loop until `shutdown` signals true.
    pub async fn run_scheduler_loop(
        &self,
        mut cmd_rx: mpsc::Receiver<SchedulerCommand>,
        mut shutdown: tokio::sync::watch::Receiver<bool>,
    ) {
        // Hydrate latest run breakdown on startup if history exists
        if let Ok(runs) = self.db.list_runs(1, None)
            && let Some(last) = runs.first()
        {
            let mut st = self.status.write().await;
            st.last_run_id = Some(last.id);
            st.eff_min_speed_mbps = last.eff_min_speed_mbps;
            st.eff_target_mbps = last.eff_target_mbps;
            st.latest_breakdown = Some(TimingBreakdown {
                tcp_ms: None,
                tls_ms: None,
                ttfb_ms: None,
                cold_ms: last.assigned_cold_ms,
                warm_ms: last.assigned_warm_ms,
                mbps: last.assigned_mbps,
            });
        }

        // Initial check or full selection
        let cfg_init = self.config.read().await.clone();
        if cfg_init.update_ip_list {
            try_update_ip_list(&cfg_init).await;
        }

        let skip_initial = if cfg_init.force_initial_full_selection {
            false
        } else {
            self.try_initial_domain_baseline(&cfg_init).await
        };

        let mut last_had_passed = true;
        if !skip_initial {
            match self.run_selection_round("scheduled").await {
                Ok(out) => last_had_passed = out.had_passed_candidates,
                Err(e) => {
                    tracing::error!(error = %e, "首次全量优选异常");
                    last_had_passed = false;
                }
            }
        }

        loop {
            let cfg = self.config.read().await.clone();
            let wait_dur = if cfg.run_minutes == 0 {
                if last_had_passed {
                    Duration::from_secs(5)
                } else {
                    Duration::from_secs(60)
                }
            } else {
                Duration::from_secs(cfg.run_minutes.saturating_mul(60))
            };

            let next_ts = Utc::now().timestamp() + wait_dur.as_secs() as i64;
            {
                let mut st = self.status.write().await;
                st.phase = "waiting".to_string();
                st.detail = format!("等待下一轮定时优选（周期 {} 分钟）", cfg.run_minutes);
                st.next_run_at = Some(next_ts);
                st.running_action = false;
            }

            let sleep = tokio::time::sleep(wait_dur);
            tokio::pin!(sleep);

            tokio::select! {
                _ = shutdown.changed() => {
                    if *shutdown.borrow() {
                        tracing::info!("主优选调度器已停止");
                        break;
                    }
                }
                _ = &mut sleep => {
                    match self.run_selection_round("scheduled").await {
                        Ok(out) => last_had_passed = out.had_passed_candidates,
                        Err(e) => {
                            tracing::error!(error = %e, "定时优选执行异常");
                            last_had_passed = false;
                        }
                    }
                }
                Some(cmd) = cmd_rx.recv() => {
                    match cmd {
                        SchedulerCommand::RunSelection { trigger } => {
                            match self.run_selection_round(&trigger).await {
                                Ok(out) => last_had_passed = out.had_passed_candidates,
                                Err(e) => {
                                    tracing::error!(error = %e, "手动优选执行异常");
                                    last_had_passed = false;
                                }
                            }
                        }
                        SchedulerCommand::RevalidateCurrent => {
                            if let Err(e) = self.revalidate_current_ip().await {
                                tracing::error!(error = %e, "当前 IP 复检异常");
                            }
                        }
                        SchedulerCommand::ConfigReloaded => {
                            tracing::info!("配置已热重载，刷新调度等待计时");
                        }
                    }
                }
            }
        }
    }

    /// Revalidate currently assigned IP (5 probes on 1 connection) and refresh baseline.
    pub async fn revalidate_current_ip(&self) -> Result<bool> {
        let cfg = self.config.read().await.clone();
        let st = self.db.get_runtime_state()?;
        let Some(cur_ip_str) = st.current_ip.clone() else {
            tracing::warn!("复检跳过：当前尚无已分配 IP");
            return Ok(false);
        };
        let cur_ip: IpAddr = cur_ip_str.parse()?;

        {
            let mut ds = self.status.write().await;
            ds.running_action = true;
            ds.phase = "revalidating".to_string();
            ds.detail = format!("正在复检当前 IP {cur_ip}");
        }

        let probe_url = cfg.probe_uri()?;
        let prober = HttpProber::new(
            probe_url,
            Duration::from_millis(cfg.http_probe_timeout_ms),
            cfg.http_probe_headers.clone(),
            ColoFilter::new(cfg.colo_allow.clone(), cfg.colo_block.clone()),
        )?;

        let stats = prober
            .probe_connection(
                cur_ip,
                REFINE_PROBE_COUNT,
                self.timings.refine_probe_min_interval,
                self.timings.refine_probe_max_interval,
                REFINE_MIN_SUCCESS,
            )
            .await;
        let scored = ProbeScore::compute(&stats);
        let ok = !stats.skip_node && stats.success >= REFINE_MIN_SUCCESS && scored.valid;
        let now = Utc::now().timestamp();

        let _ = self.db.insert_metric(&MetricPoint {
            ts: now,
            source: "heartbeat".into(),
            ip: cur_ip.to_string(),
            colo: stats.colo.clone().or(st.current_colo.clone()),
            regime: st.regime.clone(),
            tcp_ms: stats.tcp_ms,
            tls_ms: stats.tls_ms,
            cold_ms: if scored.cold_ms > 0.0 {
                Some(scored.cold_ms)
            } else {
                None
            },
            warm_ms: scored.warm_ms,
            mbps: st.current_mbps,
            ok,
        });

        if ok {
            let _guard = self.switch_lock.lock().await;
            let mut live = self.db.get_runtime_state()?;
            if live.current_ip.as_deref() == Some(cur_ip_str.as_str()) {
                live.current_score = scored.score;
                live.current_warm_ms = scored.warm_ms;
                if scored.cold_ms > 0.0 {
                    live.current_cold_ms = scored.cold_ms;
                }
                if stats.colo.is_some() {
                    live.current_colo = stats.colo.clone();
                }
                live.consec_failures = 0;
                self.db.save_runtime_state(&live)?;
            }

            {
                let mut ds = self.status.write().await;
                ds.latest_breakdown = Some(TimingBreakdown {
                    tcp_ms: stats.tcp_ms,
                    tls_ms: stats.tls_ms,
                    ttfb_ms: stats.ttfb_ms,
                    cold_ms: Some(scored.cold_ms),
                    warm_ms: Some(scored.warm_ms),
                    mbps: live.current_mbps,
                });
            }

            let msg = format!(
                "手动复检通过：{cur_ip} 机房={} 稳态 {:.1}ms 冷启动 {:.1}ms 评分 {:.1}",
                stats.colo.as_deref().unwrap_or("?"),
                scored.warm_ms,
                scored.cold_ms,
                scored.score
            );
            tracing::info!("{msg}");
            let _ = self.db.insert_event(&NewEventRecord {
                ts: now,
                category: "health".into(),
                level: "info".into(),
                ip: Some(cur_ip.to_string()),
                target_ip: None,
                metric_ms: Some(scored.warm_ms),
                threshold: None,
                message: msg,
            });
        } else {
            let msg = format!(
                "手动复检失败：{cur_ip} ({}/{}): {}",
                stats.success,
                stats.total,
                stats.error.as_deref().unwrap_or("Unknown")
            );
            tracing::warn!("{msg}");
            let _ = self.db.insert_event(&NewEventRecord {
                ts: now,
                category: "health".into(),
                level: "warn".into(),
                ip: Some(cur_ip.to_string()),
                target_ip: None,
                metric_ms: None,
                threshold: None,
                message: msg,
            });
        }

        {
            let mut ds = self.status.write().await;
            ds.running_action = false;
        }
        Ok(ok)
    }

    async fn try_initial_domain_baseline(&self, cfg: &AppConfig) -> bool {
        let st = match self.db.get_runtime_state() {
            Ok(s) => s,
            Err(_) => return false,
        };
        if st.current_ip.is_some() {
            return false;
        }
        let Some(token) = cfg
            .cloudflare_api_token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return false;
        };
        let Some(first_domain) = cfg.domains_for_rank(0).first() else {
            return false;
        };

        self.set_phase("initial_check", format!("查询现有 DNS 记录 {first_domain}"))
            .await;
        let Ok(cf) = CloudflareDnsProvider::new(token) else {
            return false;
        };
        let Ok(ips) = cf.get_a_records(first_domain).await else {
            return false;
        };
        let Some(&ip) = ips.first() else {
            return false;
        };

        let Ok(probe_url) = cfg.probe_uri() else {
            return false;
        };
        let Ok(prober) = HttpProber::new(
            probe_url,
            Duration::from_millis(cfg.http_probe_timeout_ms),
            cfg.http_probe_headers.clone(),
            ColoFilter::new(cfg.colo_allow.clone(), cfg.colo_block.clone()),
        ) else {
            return false;
        };

        self.set_phase("initial_check", format!("预检现有 IP {ip}")).await;
        let stats = prober
            .probe_connection(
                ip,
                REFINE_PROBE_COUNT,
                self.timings.refine_probe_min_interval,
                self.timings.refine_probe_max_interval,
                REFINE_MIN_SUCCESS,
            )
            .await;
        let scored = ProbeScore::compute(&stats);
        if stats.skip_node || stats.success < REFINE_MIN_SUCCESS || !scored.valid {
            tracing::warn!(
                ip = %ip,
                domain = %first_domain,
                "首次域名预检失败，转入全量优选"
            );
            return false;
        }

        let _guard = self.switch_lock.lock().await;
        if let Ok(mut live) = self.db.get_runtime_state() {
            live.current_ip = Some(ip.to_string());
            live.current_colo = stats.colo.clone();
            live.current_score = scored.score;
            live.current_warm_ms = scored.warm_ms;
            live.current_cold_ms = scored.cold_ms;
            let _ = self.db.save_runtime_state(&live);
        }

        let mut ds = self.status.write().await;
        ds.latest_breakdown = Some(TimingBreakdown {
            tcp_ms: stats.tcp_ms,
            tls_ms: stats.tls_ms,
            ttfb_ms: stats.ttfb_ms,
            cold_ms: Some(scored.cold_ms),
            warm_ms: Some(scored.warm_ms),
            mbps: None,
        });

        tracing::info!(
            ip = %ip,
            colo = stats.colo.as_deref().unwrap_or("?"),
            warm_ms = format!("{:.1}", scored.warm_ms),
            score = format!("{:.1}", scored.score),
            "首次域名预检健康，已建立基准并跳过首次全量优选"
        );
        true
    }

    /// Execute one complete end-to-end selection round (Spec §2 & §3).
    pub async fn run_selection_round(&self, trigger: &str) -> Result<RoundOutcome> {
        let started_at = Utc::now().timestamp();
        let cfg = self.config.read().await.clone();

        {
            let mut ds = self.status.write().await;
            ds.running_action = true;
            ds.phase = "sampling".to_string();
            ds.detail = format!("开始优选（触发：{trigger}）");
        }

        let res = self.execute_selection_inner(&cfg, trigger, started_at).await;

        {
            let mut ds = self.status.write().await;
            ds.running_action = false;
            if let Ok(ref out) = res {
                ds.last_run_id = Some(out.run_id);
            }
        }

        // Periodic retention pruning
        let _ = self.db.prune_expired(Utc::now().timestamp());
        res
    }

    async fn execute_selection_inner(
        &self,
        cfg: &AppConfig,
        trigger: &str,
        started_at: i64,
    ) -> Result<RoundOutcome> {
        let now = Utc::now().timestamp();
        let (subnets, _) = load_subnets_from_path_or_default(&cfg.ip_list_path);
        let subnet_rows = self.db.load_subnet_scores()?;
        let mut subnet_table = SubnetScoreTable::new(subnets, subnet_rows);

        let seed_rows = self.db.load_seeds()?;
        let mut seed_pool = SeedPool::from_rows(&seed_rows);

        let initial_state = self.db.get_runtime_state()?;

        // 1. Hybrid Sampling (80% subnet weighted [<=4 hosts per /24] + 20% uniform patrol)
        let mut rng = StdRng::from_entropy();
        let sampled_ips = subnet_table.sample_hybrid(cfg.max_ips, now, &mut rng);
        tracing::info!(
            trigger,
            sampled = sampled_ips.len(),
            total_subnets = subnet_table.total_subnets(),
            recorded_subnets = subnet_table.recorded_count(),
            seeds = seed_pool.len(),
            regime = initial_state.regime.as_str(),
            "开始新一轮优选"
        );

        // 2. TCP 443 Fast Screen + Proxy Anomaly Guard
        self.set_phase("tcp_screen", format!("TCP 443 快筛（{} 个 IP）", sampled_ips.len()))
            .await;
        let tcp_outcome = run_tcp_screen(
            &sampled_ips,
            &TcpPingConfig {
                port: 443,
                ping_count: TCP_PING_COUNT,
                concurrency: cfg.tcp_threads,
                connect_timeout: Duration::from_millis(cfg.tcp_timeout_ms),
                proxy_anomaly_ms: cfg.proxy_anomaly_ms,
            },
        )
        .await;

        let tcp_passed: Vec<IpAddr> = tcp_outcome
            .passed(TCP_MIN_RECEIVED)
            .into_iter()
            .map(|r| r.ip)
            .collect();

        if tcp_outcome.proxy_anomaly {
            let med = tcp_outcome.median_ms.unwrap_or(0.0);
            let msg = format!(
                "代理防呆告警：本轮 TCP 443 中位仅 {:.2}ms (< {:.1}ms)，疑似宿主机开启透明代理，已跳过更新网段分数表！",
                med, cfg.proxy_anomaly_ms
            );
            tracing::warn!("{msg}");
            let _ = self.db.insert_event(&NewEventRecord {
                ts: Utc::now().timestamp(),
                category: "system".into(),
                level: "warn".into(),
                ip: None,
                target_ip: None,
                metric_ms: Some(med),
                threshold: Some(cfg.proxy_anomaly_ms),
                message: msg.clone(),
            });
            let ev = WebhookEvent::new(WebhookEventKind::ProxyAnomaly, msg);
            self.notifier.send_if_configured(cfg, &ev).await;
        } else {
            let updated_tcp = subnet_table.record_tcp_round(&sampled_ips, &tcp_outcome, now);
            if !updated_tcp {
                tracing::warn!(
                    responded = tcp_outcome.responded_count,
                    sampled = sampled_ips.len(),
                    "TCP 响应率不足 10%，疑似本机断网，跳过写入网段表"
                );
            }
        }

        tracing::info!(
            responded = tcp_outcome.responded_count,
            passed = tcp_passed.len(),
            median_ms = format!("{:.1}", tcp_outcome.median_ms.unwrap_or(0.0)),
            elapsed_s = format!("{:.1}", tcp_outcome.elapsed.as_secs_f64()),
            "TCP 快筛完成"
        );

        if tcp_passed.is_empty() {
            if !tcp_outcome.proxy_anomaly {
                let _ = self.db.upsert_subnet_scores(&subnet_table.all_rows());
            }
            let cur_st = self.db.get_runtime_state().unwrap_or(initial_state);
            let run_id = self.db.insert_run_with_candidates(
                &NewRunRecord {
                    started_at,
                    finished_at: Utc::now().timestamp(),
                    trigger: trigger.to_string(),
                    regime: cur_st.regime.clone(),
                    env_warm_ms: Some(cur_st.env_warm_ms),
                    env_speed_mbps: Some(cur_st.env_speed_mbps),
                    eff_min_speed_mbps: None,
                    eff_target_mbps: None,
                    sampled_count: sampled_ips.len(),
                    tcp_passed: 0,
                    coarse_passed: 0,
                    refine_total: 0,
                    refine_passed: 0,
                    assigned_ip: cur_st.current_ip.clone(),
                    assigned_colo: cur_st.current_colo.clone(),
                    assigned_warm_ms: Some(cur_st.current_warm_ms),
                    assigned_cold_ms: Some(cur_st.current_cold_ms),
                    assigned_mbps: cur_st.current_mbps,
                    switched: false,
                    switch_reason: Some("无 IP 通过 TCP 443 快筛，保持原状".into()),
                    dns_ok: true,
                },
                &[],
            )?;
            return Ok(RoundOutcome {
                run_id,
                assigned_ip: cur_st.current_ip.as_deref().and_then(|s| s.parse().ok()),
                switched: false,
                had_passed_candidates: false,
                proxy_anomaly: tcp_outcome.proxy_anomaly,
            });
        }

        // 3. Concurrent Coarse Screen (Top 60 w/ soft cap 24/colo -> Top 8 w/ soft cap 4/colo)
        let probe_url = cfg.probe_uri()?;
        let prober = HttpProber::new(
            probe_url,
            Duration::from_millis(cfg.http_probe_timeout_ms),
            cfg.http_probe_headers.clone(),
            ColoFilter::new(cfg.colo_allow.clone(), cfg.colo_block.clone()),
        )?;

        let coarse_input = select_tcp_for_coarse(
            &tcp_passed,
            &subnet_table,
            COARSE_CANDIDATE_COUNT,
            COARSE_INPUT_MAX_PER_COLO,
        );
        self.set_phase(
            "coarse_screen",
            format!("并发粗筛（{} 候选，{} 路）", coarse_input.len(), COARSE_CONCURRENCY),
        )
        .await;
        let coarse_passed = prober
            .coarse_screen(
                &coarse_input,
                COARSE_CONCURRENCY,
                self.timings.coarse_probe_interval,
            )
            .await;
        let coarse_passed_count = coarse_passed.len();
        for item in &coarse_passed {
            subnet_table.record_colo(item.ip, item.colo.as_deref());
        }
        tracing::info!(
            passed = coarse_passed_count,
            total = coarse_input.len(),
            "HTTP 并发粗筛完成"
        );

        let coarse_winners = select_coarse_winners(
            &coarse_passed,
            &tcp_passed,
            &subnet_table,
            COARSE_PASS_COUNT,
            COARSE_WINNERS_MAX_PER_COLO,
        );

        // 4. Assemble concurrent refine cohort: Seeds Top 4 + Coarse Top 8 (<=2 per /24) + Current IP
        let initial_cur_ip = initial_state
            .current_ip
            .as_deref()
            .and_then(|s| s.parse::<IpAddr>().ok());
        let refine_seeds = seed_pool.select_for_refine(SEED_REFINE_COUNT);
        let refine_list = assemble_refine_cohort(
            &refine_seeds,
            &coarse_winners,
            initial_cur_ip,
            REFINE_MAX_PER_SUBNET24,
        );

        let refine_total = refine_list.len();
        let tested_set: HashSet<IpAddr> = refine_list.iter().map(|(ip, _)| *ip).collect();
        tracing::info!(
            refine_total,
            concurrency = REFINE_CONCURRENCY,
            "进入并发精测阶段"
        );

        // 5. 4-Way Concurrent Refine (hyper single-connection 5 probes + optional extra cold observation)
        struct RefinedItem {
            ip: IpAddr,
            source: &'static str,
            stats: ProbeStats,
            raw_score: f64,
            warm_ms: f64,
            warm_cv: f64,
            cold_median_ms: f64,
            passed_http: bool,
            reject_note: Option<String>,
        }

        self.set_phase(
            "refine",
            format!("并发精测（{refine_total} 候选，{REFINE_CONCURRENCY} 路）"),
        )
        .await;

        let sem = Arc::new(Semaphore::new(REFINE_CONCURRENCY));
        let mut refine_handles = Vec::with_capacity(refine_total);
        let timings_snapshot = self.timings.clone();
        let extra_cold_probes = cfg.extra_cold_probes;

        for &(ip, source) in &refine_list {
            let prober = prober.clone();
            let permit_sem = Arc::clone(&sem);
            let timings = timings_snapshot.clone();
            refine_handles.push(tokio::spawn(async move {
                let _permit = permit_sem.acquire_owned().await.ok();
                let stats = prober
                    .probe_connection(
                        ip,
                        REFINE_PROBE_COUNT,
                        timings.refine_probe_min_interval,
                        timings.refine_probe_max_interval,
                        REFINE_MIN_SUCCESS,
                    )
                    .await;

                let scored = ProbeScore::compute(&stats);
                let passed_http =
                    !stats.skip_node && stats.success >= REFINE_MIN_SUCCESS && scored.valid;
                let mut cold_median_ms = scored.cold_ms;

                if passed_http && extra_cold_probes > 0 {
                    let mut cold_samples = Vec::with_capacity(1 + extra_cold_probes);
                    if stats.cold_succeeded && stats.cold_ms > 0.0 {
                        cold_samples.push(stats.cold_ms);
                    }
                    let extra = prober
                        .cold_probe(ip, extra_cold_probes, timings.extra_cold_interval)
                        .await;
                    cold_samples.extend(extra.samples_ms);
                    let (c_med, _) = analyze_samples(&cold_samples);
                    if c_med > 0.0 {
                        cold_median_ms = c_med;
                    }
                }

                (ip, source, stats, scored, cold_median_ms, passed_http)
            }));
        }

        let mut refined_all: Vec<RefinedItem> = Vec::with_capacity(refine_total);
        let mut any_refine_backoff = false;

        for (idx, handle) in refine_handles.into_iter().enumerate() {
            let Ok((ip, source, stats, scored, cold_median_ms, passed_http)) = handle.await else {
                continue;
            };

            subnet_table.record_colo(ip, stats.colo.as_deref());
            if stats.should_backoff {
                any_refine_backoff = true;
            }

            if passed_http {
                tracing::info!(
                    idx = idx + 1,
                    ip = %ip,
                    source,
                    colo = stats.colo.as_deref().unwrap_or("?"),
                    tcp_ms = format!("{:.1}", stats.tcp_ms.unwrap_or(0.0)),
                    tls_ms = format!("{:.1}", stats.tls_ms.unwrap_or(0.0)),
                    warm_ms = format!("{:.1}", scored.warm_ms),
                    cold_ms = format!("{:.1}", cold_median_ms),
                    score = format!("{:.1}", scored.score),
                    "精测通过"
                );
            } else {
                let err_txt = stats
                    .error
                    .clone()
                    .unwrap_or_else(|| format!("成功次数不足 {}/{}", stats.success, stats.total));
                tracing::info!(idx = idx + 1, ip = %ip, source, reason = %err_txt, "精测未通过");
                if seed_pool.contains(ip) {
                    seed_pool.record_failure(ip, true, Utc::now().timestamp());
                }
                if !tcp_outcome.proxy_anomaly {
                    subnet_table.record_http_failure(ip, Utc::now().timestamp());
                }
            }

            let reject_note = if passed_http {
                None
            } else {
                Some(
                    stats
                        .error
                        .clone()
                        .unwrap_or_else(|| format!("HTTP 失败 ({}/{})", stats.success, stats.total)),
                )
            };

            refined_all.push(RefinedItem {
                ip,
                source,
                stats,
                raw_score: scored.score,
                warm_ms: scored.warm_ms,
                warm_cv: scored.cv_warm,
                cold_median_ms,
                passed_http,
                reject_note,
            });
        }

        if any_refine_backoff {
            tracing::warn!(
                pause_s = self.timings.backoff_pause.as_secs(),
                "并发精测命中 429 限流，批次完成后退避暂停"
            );
            tokio::time::sleep(self.timings.backoff_pause).await;
        }

        let mut http_passed: Vec<&RefinedItem> =
            refined_all.iter().filter(|r| r.passed_http).collect();
        http_passed.sort_by(|a, b| a.raw_score.total_cmp(&b.raw_score));

        // 6. Dynamic Speed Test Gate (Zero-lag round cohort thresholds + tail protection)
        let mut speed_inputs: Vec<SpeedCandidateInput> = http_passed
            .iter()
            .map(|r| SpeedCandidateInput {
                ip: r.ip,
                colo: r.stats.colo.clone(),
                raw_score: r.raw_score,
                warm_ms: r.warm_ms,
                cold_ms: r.cold_median_ms,
                tcp_ms: r.stats.tcp_ms,
                tls_ms: r.stats.tls_ms,
                speed_tested: false,
                speed_ok: false,
                mbps: None,
                speed_error: None,
            })
            .collect();

        let mut eff_min_speed: Option<f64> = None;
        let mut eff_target_speed: Option<f64> = None;
        let final_ranked: Vec<ScoredCandidate>;
        let seed_eligible: Vec<ScoredCandidate>;
        let mut reject_notes_by_ip: HashMap<IpAddr, String> = HashMap::new();
        let mut speed_rejected_hard_by_ip: HashMap<IpAddr, bool> = HashMap::new();
        let mut measured_mbps_by_ip: HashMap<IpAddr, f64> = HashMap::new();
        let mut final_scores_by_ip: HashMap<IpAddr, f64> = HashMap::new();

        if cfg.is_speed_test_enabled() && !speed_inputs.is_empty() {
            let speed_url = cfg.speedtest_uri()?;
            let tester = SpeedTester::new(
                speed_url.clone(),
                Duration::from_millis(cfg.http_speedtest_timeout_ms),
                Duration::from_millis(cfg.http_speedtest_idle_timeout_ms),
                cfg.http_probe_headers.clone(),
            )?;

            let mut missing_aborted = false;
            let mut positive_collected = 0usize;
            let max_attempts = speed_inputs.len().min(SPEED_TEST_MAX_ATTEMPTS);

            for (idx, item) in speed_inputs.iter_mut().enumerate().take(max_attempts) {
                if positive_collected >= SPEED_TEST_TARGET_COUNT {
                    break;
                }
                let ip = item.ip;
                self.set_phase(
                    "speedtest",
                    format!("下载测速 {}/{} {ip}", idx + 1, max_attempts),
                )
                .await;

                match tester.run(ip).await {
                    SpeedTestOutcome::Success {
                        mbps,
                        bytes_read,
                        duration,
                        colo,
                    } => {
                        let rounded = (mbps * 100.0).round() / 100.0;
                        item.speed_tested = true;
                        item.speed_ok = true;
                        item.mbps = Some(rounded);
                        if item.colo.is_none() {
                            item.colo = colo.clone();
                        }
                        subnet_table.record_colo(ip, colo.as_deref());
                        measured_mbps_by_ip.insert(ip, rounded);
                        positive_collected += 1;
                        tracing::info!(
                            ip = %ip,
                            mbps = format!("{rounded:.2}"),
                            kb = bytes_read / 1024,
                            secs = format!("{:.2}", duration.as_secs_f64()),
                            "下载测速完成"
                        );
                    }
                    SpeedTestOutcome::Missing { reason } => {
                        tracing::warn!(url = %speed_url, reason = %reason, "测速载荷不可用，本轮自动回退延迟优先");
                        missing_aborted = true;
                        break;
                    }
                    SpeedTestOutcome::Failed {
                        reason,
                        should_backoff,
                    } => {
                        item.speed_tested = true;
                        item.speed_ok = false;
                        item.speed_error = Some(reason.clone());
                        tracing::warn!(ip = %ip, reason = %reason, "下载测速失败");
                        if should_backoff {
                            tokio::time::sleep(self.timings.backoff_pause).await;
                        }
                    }
                }
            }

            // Secondary-colo top-up: if top-5 max speed < target_speed_mbps, test up to 2 best
            // untested candidates from colos not yet speed-tested in this round!
            if !missing_aborted {
                let topup_indices = select_secondary_colo_speedtest_indices(
                    &speed_inputs,
                    cfg.target_speed_mbps,
                    SPEED_TEST_SECONDARY_COLO_TOPUP,
                );
                for idx in topup_indices {
                    let ip = speed_inputs[idx].ip;
                    let colo_label = speed_inputs[idx]
                        .colo
                        .clone()
                        .unwrap_or_else(|| "?".to_string());
                    self.set_phase(
                        "speedtest",
                        format!("异机房代表补测 {ip} ({colo_label})"),
                    )
                    .await;

                    match tester.run(ip).await {
                        SpeedTestOutcome::Success {
                            mbps,
                            bytes_read,
                            duration,
                            colo,
                        } => {
                            let rounded = (mbps * 100.0).round() / 100.0;
                            speed_inputs[idx].speed_tested = true;
                            speed_inputs[idx].speed_ok = true;
                            speed_inputs[idx].mbps = Some(rounded);
                            if speed_inputs[idx].colo.is_none() {
                                speed_inputs[idx].colo = colo.clone();
                            }
                            subnet_table.record_colo(ip, colo.as_deref());
                            measured_mbps_by_ip.insert(ip, rounded);
                            tracing::info!(
                                ip = %ip,
                                colo = %colo_label,
                                mbps = format!("{rounded:.2}"),
                                kb = bytes_read / 1024,
                                secs = format!("{:.2}", duration.as_secs_f64()),
                                "异机房代表下载补测完成"
                            );
                        }
                        SpeedTestOutcome::Missing { reason } => {
                            tracing::warn!(url = %speed_url, reason = %reason, "异机房补测发现测速文件缺失，回退延迟优先");
                            missing_aborted = true;
                            break;
                        }
                        SpeedTestOutcome::Failed {
                            reason,
                            should_backoff,
                        } => {
                            speed_inputs[idx].speed_tested = true;
                            speed_inputs[idx].speed_ok = false;
                            speed_inputs[idx].speed_error = Some(reason.clone());
                            tracing::warn!(ip = %ip, colo = %colo_label, reason = %reason, "异机房代表下载补测失败");
                            if should_backoff {
                                tokio::time::sleep(self.timings.backoff_pause).await;
                            }
                        }
                    }
                }
            }

            // Ensure current IP is also speed-tested if it passed HTTP so switch comparison is apples-to-apples
            if !missing_aborted
                && let Some(cur_ip) = initial_state
                    .current_ip
                    .as_deref()
                    .and_then(|s| s.parse::<IpAddr>().ok())
                && let Some(cur_idx) = speed_inputs
                    .iter()
                    .position(|c| c.ip == cur_ip && !c.speed_tested)
            {
                self.set_phase("speedtest", format!("补测当前 IP {cur_ip} 带宽"))
                    .await;
                match tester.run(cur_ip).await {
                    SpeedTestOutcome::Success { mbps, .. } => {
                        let rounded = (mbps * 100.0).round() / 100.0;
                        speed_inputs[cur_idx].speed_tested = true;
                        speed_inputs[cur_idx].speed_ok = true;
                        speed_inputs[cur_idx].mbps = Some(rounded);
                        measured_mbps_by_ip.insert(cur_ip, rounded);
                    }
                    SpeedTestOutcome::Missing { reason } => {
                        tracing::warn!(reason = %reason, "补测当前 IP 发现测速文件缺失，回退延迟优先");
                        missing_aborted = true;
                    }
                    SpeedTestOutcome::Failed { reason, .. } => {
                        speed_inputs[cur_idx].speed_tested = true;
                        speed_inputs[cur_idx].speed_ok = false;
                        speed_inputs[cur_idx].speed_error = Some(reason);
                    }
                }
            }

            if !missing_aborted {
                let live_env_speed = self
                    .db
                    .get_runtime_state()
                    .map(|s| s.env_speed_mbps)
                    .unwrap_or(initial_state.env_speed_mbps);
                let gate_cfg = SpeedGateConfig {
                    bandwidth_priority: cfg.bandwidth_priority,
                    min_speed_mbps: cfg.min_speed_mbps,
                    target_speed_mbps: cfg.target_speed_mbps,
                };
                let gate = apply_speed_gate(&speed_inputs, live_env_speed, &gate_cfg);
                eff_min_speed = Some(gate.eff_min_speed_mbps);
                eff_target_speed = Some(gate.eff_target_mbps);

                for rej in &gate.rejected {
                    reject_notes_by_ip.insert(rej.ip, rej.reason.clone());
                    speed_rejected_hard_by_ip.insert(rej.ip, rej.is_hard_error);
                    // v1.1: Candidates in `speed_inputs` already passed HTTP refine; do NOT call
                    // `subnet_table.record_http_failure` on speed-test failure so top subnets are
                    // never penalized during evening bandwidth congestion!
                }

                if !gate.tested_passed.is_empty() {
                    seed_eligible = gate.tested_passed.clone();
                } else if gate.all_speed_tests_failed {
                    seed_eligible = Vec::new();
                } else {
                    seed_eligible = gate.all_survivors();
                }
                final_ranked = gate.all_survivors();
                for s in &final_ranked {
                    final_scores_by_ip.insert(s.ip, s.final_score);
                }
            } else {
                // Missing speedtest asset -> latency-only fallback
                final_ranked = latency_only_candidates(&speed_inputs);
                seed_eligible = final_ranked.clone();
                for s in &final_ranked {
                    final_scores_by_ip.insert(s.ip, s.final_score);
                }
            }
        } else {
            final_ranked = latency_only_candidates(&speed_inputs);
            seed_eligible = final_ranked.clone();
            for s in &final_ranked {
                final_scores_by_ip.insert(s.ip, s.final_score);
            }
        }

        // 7. Prepare round warm & speed cohorts (RegimeEngine advances inside SwitchLock in Step 9!)
        let now_end = Utc::now().timestamp();
        let warm_cohort: Vec<f64> = http_passed.iter().map(|r| r.warm_ms).collect();
        let speed_cohort: Vec<f64> = measured_mbps_by_ip.values().copied().collect();

        // 8. Update SeedPool (refresh refined existing seeds, then upsert Top 10 winners)
        //    & SubnetScoreTable (Relative HTTP Score)
        let seed_observations: Vec<SeedRoundObservation> = refined_all
            .iter()
            .map(|r| SeedRoundObservation {
                ip: r.ip,
                colo: r.stats.colo.clone(),
                raw_score: r.raw_score,
                warm_ms: r.warm_ms,
                passed_http: r.passed_http,
            })
            .collect();
        reconcile_seed_pool(
            &mut seed_pool,
            &SeedRoundReconcileInput {
                refined: &seed_observations,
                seed_eligible: &seed_eligible,
                speed_rejected_hard_by_ip: &speed_rejected_hard_by_ip,
                measured_mbps_by_ip: &measured_mbps_by_ip,
                final_scores_by_ip: &final_scores_by_ip,
                now_ts: now_end,
            },
        );
        self.db.replace_seeds(&seed_pool.to_rows())?;

        if !tcp_outcome.proxy_anomaly {
            let hit_pairs: Vec<(IpAddr, f64)> = seed_eligible
                .iter()
                .map(|c| (c.ip, c.final_score))
                .collect();
            subnet_table.record_http_hits(&hit_pairs, now_end);
            self.db.upsert_subnet_scores(&subnet_table.all_rows())?;
        }

        // Build candidate records for SQLite run_candidates table
        let candidate_rows: Vec<NewRunCandidateRecord> = refined_all
            .iter()
            .map(|r| {
                let speed_rej = reject_notes_by_ip.get(&r.ip).cloned();
                let passed = r.passed_http && speed_rej.is_none();
                NewRunCandidateRecord {
                    ip: r.ip.to_string(),
                    source: r.source.to_string(),
                    colo: r.stats.colo.clone(),
                    http_ok: r.stats.success,
                    http_total: r.stats.total,
                    tcp_ms: r.stats.tcp_ms,
                    tls_ms: r.stats.tls_ms,
                    cold_ms: if r.cold_median_ms > 0.0 {
                        Some(r.cold_median_ms)
                    } else {
                        None
                    },
                    warm_ms: if r.warm_ms > 0.0 { Some(r.warm_ms) } else { None },
                    warm_cv: Some(r.warm_cv),
                    mbps: measured_mbps_by_ip.get(&r.ip).copied(),
                    raw_score: if r.raw_score > 0.0 {
                        Some(r.raw_score)
                    } else {
                        None
                    },
                    final_score: final_scores_by_ip.get(&r.ip).copied(),
                    passed,
                    reject_note: r.reject_note.clone().or(speed_rej),
                }
            })
            .collect();

        // 9. Advance RegimeEngine from fresh live_state, evaluate same/cross-colo switch & update DNS under SwitchLock
        let mut switched = false;
        let switch_reason: Option<String>;
        let mut dns_ok = true;
        let mut assigned_candidate: Option<ScoredCandidate> = None;
        let regime_engine: RegimeEngine;
        let mut pending_regime_webhook: Option<WebhookEvent> = None;

        {
            let _guard = self.switch_lock.lock().await;
            let mut live_state = self.db.get_runtime_state()?;
            let (updated_engine, reg_update) = advance_regime_from_live_state(
                &mut live_state,
                &warm_cohort,
                &speed_cohort,
                now_end,
            );
            regime_engine = updated_engine;

            if reg_update.transitioned {
                let msg = format!(
                    "环境态势切换：{} → {}（大盘稳态 {:.1}ms，吞吐 {:.2} Mbps）",
                    reg_update.previous.label_zh(),
                    reg_update.current.label_zh(),
                    reg_update.env_warm_ms,
                    reg_update.env_speed_mbps
                );
                tracing::warn!("{msg}");
                let _ = self.db.insert_event(&NewEventRecord {
                    ts: now_end,
                    category: "regime".into(),
                    level: "info".into(),
                    ip: live_state.current_ip.clone(),
                    target_ip: None,
                    metric_ms: Some(reg_update.env_warm_ms),
                    threshold: None,
                    message: msg.clone(),
                });
                let mut ev = WebhookEvent::new(WebhookEventKind::RegimeChanged, msg);
                ev.regime = Some(reg_update.current.as_str().into());
                ev.ip = live_state.current_ip.clone();
                pending_regime_webhook = Some(ev);
            }

            if let Some(top) = final_ranked.first() {
                let live_cur_ip = live_state
                    .current_ip
                    .as_deref()
                    .and_then(|s| s.parse::<IpAddr>().ok());
                let current_rank = live_cur_ip.and_then(|cur| {
                    final_ranked
                        .iter()
                        .position(|c| c.ip == cur)
                        .map(|idx| idx + 1)
                });
                let current_was_tested = live_cur_ip.is_some_and(|cur| tested_set.contains(&cur));
                let current_round_score =
                    current_rank.map(|r| final_ranked[r - 1].final_score);
                let current_colo = current_rank
                    .and_then(|r| final_ranked[r - 1].colo.clone())
                    .or_else(|| live_state.current_colo.clone())
                    .or_else(|| {
                        live_cur_ip
                            .and_then(|ip| subnet_table.subnet_colo(ip).map(str::to_string))
                    });
                let candidate_colo = top
                    .colo
                    .clone()
                    .or_else(|| subnet_table.subnet_colo(top.ip).map(str::to_string));

                let decision = evaluate_switch(&SwitchEvalInput {
                    current_ip: live_cur_ip,
                    current_colo,
                    current_baseline_score: live_state.current_score,
                    candidate_ip: top.ip,
                    candidate_colo,
                    candidate_score: top.final_score,
                    current_rank,
                    current_was_tested,
                    candidate_count: final_ranked.len(),
                    current_round_score,
                    regime: regime_engine.regime,
                });

                tracing::info!(
                    should_switch = decision.should_switch,
                    reason = %decision.reason,
                    "切换判定完成"
                );
                switch_reason = Some(decision.reason.clone());

                if decision.should_switch {
                    self.set_phase("updating_dns", format!("更新 Cloudflare DNS → {}", top.ip))
                        .await;
                    let rank0_ips: Vec<IpAddr> = final_ranked
                        .iter()
                        .take(cfg.record_count.max(1))
                        .map(|c| c.ip)
                        .collect();
                    let ok0 = self
                        .sync_rank_domains(cfg, 0, &rank0_ips, "主优选")
                        .await;
                    dns_ok = ok0;

                    if ok0 {
                        switched = true;
                        let prev_ip = live_state.current_ip.clone();
                        apply_winner_to_state(&mut live_state, top, now_end, true);
                        assigned_candidate = Some(top.clone());

                        let _ = self.db.insert_event(&NewEventRecord {
                            ts: now_end,
                            category: "switch".into(),
                            level: "info".into(),
                            ip: prev_ip,
                            target_ip: Some(top.ip.to_string()),
                            metric_ms: Some(top.warm_ms),
                            threshold: None,
                            message: format!("切换至 {}（{}）", top.ip, decision.reason),
                        });
                    }
                } else if let Some(cur_ip) = live_cur_ip {
                    // Keep current IP, refresh its real baseline from this round if measured
                    if let Some(cur_meas) = final_ranked.iter().find(|c| c.ip == cur_ip) {
                        apply_winner_to_state(&mut live_state, cur_meas, now_end, false);
                        assigned_candidate = Some(cur_meas.clone());
                    }
                }

                // Sync rank 1 / rank 2 domain groups if configured (CLOUDFLARE_DOMAINS2 / DOMAINS3)
                for rank in 1..=2 {
                    if cfg.domains_for_rank(rank).is_empty() {
                        continue;
                    }
                    let start = rank.min(final_ranked.len() - 1);
                    let mut group_ips: Vec<IpAddr> = final_ranked[start..]
                        .iter()
                        .take(cfg.record_count.max(1))
                        .map(|c| c.ip)
                        .collect();
                    if group_ips.is_empty() {
                        group_ips.push(top.ip);
                    }
                    let ok_r = self
                        .sync_rank_domains(cfg, rank, &group_ips, &format!("Top{}", rank + 1))
                        .await;
                    dns_ok = dns_ok && ok_r;
                }
            } else {
                switch_reason = Some("本轮无候选通过精测，保持当前 IP".into());
            }

            self.db.save_runtime_state(&live_state)?;
        }

        if let Some(ev) = pending_regime_webhook {
            self.notifier.send_if_configured(cfg, &ev).await;
        }

        // 10. Persist run summary, metric series, and live UI status snapshot
        let active_ip_str = assigned_candidate
            .as_ref()
            .map(|c| c.ip.to_string())
            .or_else(|| self.db.get_runtime_state().ok().and_then(|s| s.current_ip));
        let active_colo = assigned_candidate
            .as_ref()
            .and_then(|c| c.colo.clone())
            .or_else(|| self.db.get_runtime_state().ok().and_then(|s| s.current_colo));
        let active_warm = assigned_candidate.as_ref().map(|c| c.warm_ms);
        let active_cold = assigned_candidate.as_ref().map(|c| c.cold_ms);
        let active_mbps = assigned_candidate.as_ref().and_then(|c| c.mbps);

        if let Some(ref c) = assigned_candidate {
            let _ = self.db.insert_metric(&MetricPoint {
                ts: now_end,
                source: "selection".into(),
                ip: c.ip.to_string(),
                colo: c.colo.clone(),
                regime: regime_engine.regime.as_str().to_string(),
                tcp_ms: c.tcp_ms,
                tls_ms: c.tls_ms,
                cold_ms: Some(c.cold_ms),
                warm_ms: c.warm_ms,
                mbps: c.mbps,
                ok: true,
            });
            let mut ds = self.status.write().await;
            ds.latest_breakdown = Some(TimingBreakdown {
                tcp_ms: c.tcp_ms,
                tls_ms: c.tls_ms,
                ttfb_ms: refined_all
                    .iter()
                    .find(|r| r.ip == c.ip)
                    .and_then(|r| r.stats.ttfb_ms),
                cold_ms: Some(c.cold_ms),
                warm_ms: Some(c.warm_ms),
                mbps: c.mbps,
            });
            ds.eff_min_speed_mbps = eff_min_speed;
            ds.eff_target_mbps = eff_target_speed;
        }

        let run_id = self.db.insert_run_with_candidates(
            &NewRunRecord {
                started_at,
                finished_at: now_end,
                trigger: trigger.to_string(),
                regime: regime_engine.regime.as_str().to_string(),
                env_warm_ms: Some(regime_engine.env_warm_ms),
                env_speed_mbps: Some(regime_engine.env_speed_mbps),
                eff_min_speed_mbps: eff_min_speed,
                eff_target_mbps: eff_target_speed,
                sampled_count: sampled_ips.len(),
                tcp_passed: tcp_passed.len(),
                coarse_passed: coarse_passed_count,
                refine_total,
                refine_passed: final_ranked.len(),
                assigned_ip: active_ip_str.clone(),
                assigned_colo: active_colo,
                assigned_warm_ms: active_warm,
                assigned_cold_ms: active_cold,
                assigned_mbps: active_mbps,
                switched,
                switch_reason,
                dns_ok,
            },
            &candidate_rows,
        )?;

        tracing::info!(
            run_id,
            assigned_ip = active_ip_str.as_deref().unwrap_or("(无)"),
            switched,
            regime = regime_engine.regime.as_str(),
            env_warm_ms = format!("{:.1}", regime_engine.env_warm_ms),
            env_speed_mbps = format!("{:.2}", regime_engine.env_speed_mbps),
            "本轮优选已完成并入库"
        );

        Ok(RoundOutcome {
            run_id,
            assigned_ip: active_ip_str.as_deref().and_then(|s| s.parse().ok()),
            switched,
            had_passed_candidates: !final_ranked.is_empty(),
            proxy_anomaly: tcp_outcome.proxy_anomaly,
        })
    }

    async fn sync_rank_domains(
        &self,
        cfg: &AppConfig,
        rank: usize,
        target_ips: &[IpAddr],
        tag: &str,
    ) -> bool {
        let domains = cfg.domains_for_rank(rank);
        if domains.is_empty() {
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
                        self.propagation.notify_updated(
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
                    let msg = format!(
                        "[{tag}] Cloudflare 更新 {domain} → {:?} 失败: {e:#}",
                        target_ips
                    );
                    tracing::error!("{msg}");
                    let _ = self.db.insert_event(&NewEventRecord {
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
                    self.notifier.send_if_configured(cfg, &ev).await;
                }
            }
        }
        all_ok
    }
}

fn latency_only_candidates(inputs: &[SpeedCandidateInput]) -> Vec<ScoredCandidate> {
    let mut out: Vec<ScoredCandidate> = inputs
        .iter()
        .map(|c| ScoredCandidate {
            ip: c.ip,
            colo: c.colo.clone(),
            raw_score: c.raw_score,
            final_score: c.raw_score,
            warm_ms: c.warm_ms,
            cold_ms: c.cold_ms,
            tcp_ms: c.tcp_ms,
            tls_ms: c.tls_ms,
            mbps: c.mbps,
            speed_verified: false,
        })
        .collect();
    out.sort_by(|a, b| a.final_score.total_cmp(&b.final_score));
    out
}

fn apply_winner_to_state(
    state: &mut RuntimeStateRow,
    winner: &ScoredCandidate,
    now_ts: i64,
    switched: bool,
) {
    state.current_ip = Some(winner.ip.to_string());
    state.current_colo = winner.colo.clone();
    state.current_score = winner.final_score;
    state.current_warm_ms = winner.warm_ms;
    state.current_cold_ms = winner.cold_ms;
    state.current_mbps = winner.mbps;
    state.consec_failures = 0;
    if switched {
        state.last_switch_at = Some(now_ts);
    }
}

async fn try_update_ip_list(cfg: &AppConfig) {
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
    {
        Ok(c) => c,
        Err(_) => return,
    };
    match client
        .get("https://www.cloudflare-cn.com/ips-v4/")
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => {
            if let Ok(text) = resp.text().await {
                let parsed = crate::strategy::subnet::parse_cidrs_to_subnets(&text);
                if parsed.len() >= 100 && std::fs::write(&cfg.ip_list_path, &text).is_ok() {
                    tracing::info!(
                        path = %cfg.ip_list_path.display(),
                        subnets = parsed.len(),
                        "已更新官方 Cloudflare IPv4 网段清单"
                    );
                }
            }
        }
        Err(e) => tracing::warn!(error = %e, "更新官方 Cloudflare IPv4 网段清单失败，继续使用本地列表"),
        _ => {}
    }
}

fn select_tcp_for_coarse(
    tcp_passed: &[IpAddr],
    subnet_table: &SubnetScoreTable,
    target_count: usize,
    max_per_colo: usize,
) -> Vec<IpAddr> {
    select_with_soft_colo_cap(tcp_passed.to_vec(), target_count, max_per_colo, |&ip| {
        subnet_table.subnet_colo(ip).map(str::to_string)
    })
}

fn select_coarse_winners(
    coarse_passed: &[CoarseProbeResult],
    tcp_fallback: &[IpAddr],
    subnet_table: &SubnetScoreTable,
    target_count: usize,
    max_per_colo: usize,
) -> Vec<IpAddr> {
    if !coarse_passed.is_empty() {
        select_with_soft_colo_cap(
            coarse_passed.to_vec(),
            target_count,
            max_per_colo,
            |c| {
                c.colo
                    .clone()
                    .or_else(|| subnet_table.subnet_colo(c.ip).map(str::to_string))
            },
        )
        .into_iter()
        .map(|c| c.ip)
        .collect()
    } else {
        select_with_soft_colo_cap(tcp_fallback.to_vec(), target_count, max_per_colo, |&ip| {
            subnet_table.subnet_colo(ip).map(str::to_string)
        })
    }
}

fn assemble_refine_cohort(
    seeds: &[IpAddr],
    coarse_winners: &[IpAddr],
    current_ip: Option<IpAddr>,
    max_per_subnet24: usize,
) -> Vec<(IpAddr, &'static str)> {
    let cap = max_per_subnet24.max(1);
    let mut refine_list: Vec<(IpAddr, &'static str)> = Vec::new();
    let mut seen_refine = HashSet::new();
    let mut subnet_counts: HashMap<String, usize> = HashMap::new();

    for (&ip, source) in seeds
        .iter()
        .map(|ip| (ip, "seed"))
        .chain(coarse_winners.iter().map(|ip| (ip, "coarse")))
    {
        if seen_refine.contains(&ip) {
            continue;
        }
        let sub = subnet_key(ip);
        let cnt = subnet_counts.entry(sub).or_insert(0);
        if *cnt < cap {
            *cnt += 1;
            seen_refine.insert(ip);
            refine_list.push((ip, source));
        }
    }

    if let Some(cur_ip) = current_ip
        && seen_refine.insert(cur_ip)
    {
        refine_list.push((cur_ip, "current"));
    }

    refine_list
}

fn select_secondary_colo_speedtest_indices(
    speed_inputs: &[SpeedCandidateInput],
    target_speed_mbps: f64,
    max_topup: usize,
) -> Vec<usize> {
    if max_topup == 0 || target_speed_mbps <= 0.0 || speed_inputs.is_empty() {
        return Vec::new();
    }
    let max_measured = speed_inputs
        .iter()
        .filter(|c| c.speed_ok)
        .filter_map(|c| c.mbps)
        .fold(0.0_f64, f64::max);
    if max_measured >= target_speed_mbps {
        return Vec::new();
    }

    let mut tested_colos: HashSet<String> = speed_inputs
        .iter()
        .filter(|c| c.speed_tested)
        .filter_map(|c| normalize_colo_key(c.colo.as_deref()))
        .collect();

    let mut picked = Vec::with_capacity(max_topup);
    for (idx, item) in speed_inputs.iter().enumerate() {
        if item.speed_tested {
            continue;
        }
        if let Some(colo_key) = normalize_colo_key(item.colo.as_deref())
            && tested_colos.insert(colo_key)
        {
            picked.push(idx);
            if picked.len() >= max_topup {
                break;
            }
        }
    }
    picked
}

fn advance_regime_from_live_state(
    live_state: &mut RuntimeStateRow,
    warm_cohort: &[f64],
    speed_cohort: &[f64],
    now_ts: i64,
) -> (RegimeEngine, RegimeUpdate) {
    let mut engine = RegimeEngine::from_persisted(
        Regime::from_db_str(&live_state.regime),
        live_state.env_warm_ms,
        live_state.env_speed_mbps,
        live_state.regime_since,
    );
    let update = engine.update_from_round(warm_cohort, speed_cohort, now_ts);
    live_state.regime = engine.regime.as_str().to_string();
    live_state.env_warm_ms = engine.env_warm_ms;
    live_state.env_speed_mbps = engine.env_speed_mbps;
    live_state.regime_since = engine.regime_since;
    (engine, update)
}

struct SeedRoundObservation {
    ip: IpAddr,
    colo: Option<String>,
    raw_score: f64,
    warm_ms: f64,
    passed_http: bool,
}

struct SeedRoundReconcileInput<'a> {
    refined: &'a [SeedRoundObservation],
    seed_eligible: &'a [ScoredCandidate],
    speed_rejected_hard_by_ip: &'a HashMap<IpAddr, bool>,
    measured_mbps_by_ip: &'a HashMap<IpAddr, f64>,
    final_scores_by_ip: &'a HashMap<IpAddr, f64>,
    now_ts: i64,
}

/// Step 8 SeedPool reconciliation:
/// 1) Existing seeds tested in this round that failed speed-gate with a hard error record a hard
///    failure; soft low-speed rejections refresh with a max-penalized score instead of hard-evicting;
///    untested tail seeds (outside Top-N winners) refresh their score and clear stale `mbps`.
/// 2) Verified `seed_eligible` winners (up to `SEED_POOL_CAPACITY`) are then upserted, sorting
///    ascending by score and truncating so fresher winners naturally evict degraded zombie seeds.
fn reconcile_seed_pool(seed_pool: &mut SeedPool, input: &SeedRoundReconcileInput<'_>) {
    let upsert_winners = &input.seed_eligible[..input.seed_eligible.len().min(SEED_POOL_CAPACITY)];
    let winner_ips: HashSet<IpAddr> = upsert_winners.iter().map(|c| c.ip).collect();

    for obs in input.refined {
        if !obs.passed_http || !seed_pool.contains(obs.ip) {
            // HTTP hard failures already called `seed_pool.record_failure(ip, true, ...)` in Step 5;
            // non-seed candidates outside `seed_eligible` must never be admitted.
            continue;
        }

        if let Some(&is_hard_error) = input.speed_rejected_hard_by_ip.get(&obs.ip) {
            if is_hard_error {
                seed_pool.record_failure(obs.ip, true, input.now_ts);
            } else {
                let penalized_score = obs.raw_score * (1.0 + SPEED_PENALTY_MAX_WEIGHT);
                let measured_mbps = input.measured_mbps_by_ip.get(&obs.ip).copied();
                seed_pool.update_existing(
                    obs.ip,
                    obs.colo.clone(),
                    penalized_score,
                    obs.warm_ms,
                    measured_mbps,
                    input.now_ts,
                );
            }
        } else if !winner_ips.contains(&obs.ip) {
            let score = input
                .final_scores_by_ip
                .get(&obs.ip)
                .copied()
                .unwrap_or(obs.raw_score);
            seed_pool.update_existing(
                obs.ip,
                obs.colo.clone(),
                score,
                obs.warm_ms,
                None,
                input.now_ts,
            );
        }
    }

    for item in upsert_winners {
        seed_pool.add_or_update(
            item.ip,
            item.colo.clone(),
            item.final_score,
            item.warm_ms,
            item.mbps,
            input.now_ts,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    fn ip(octet3: u8, octet4: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(104, 16, octet3, octet4))
    }

    fn speed_input(
        ip: IpAddr,
        colo: &str,
        raw_score: f64,
        warm_ms: f64,
        speed_tested: bool,
        mbps: Option<f64>,
    ) -> SpeedCandidateInput {
        SpeedCandidateInput {
            ip,
            colo: Some(colo.into()),
            raw_score,
            warm_ms,
            cold_ms: warm_ms + 120.0,
            tcp_ms: Some(40.0),
            tls_ms: Some(90.0),
            speed_tested,
            speed_ok: mbps.is_some(),
            mbps,
            speed_error: if speed_tested && mbps.is_none() {
                Some("timeout".into())
            } else {
                None
            },
        }
    }

    fn run_gate_and_reconcile(
        seed_pool: &mut SeedPool,
        candidates: &[SpeedCandidateInput],
        env_speed_mbps: f64,
        cfg: &SpeedGateConfig,
        now_ts: i64,
    ) {
        let gate = apply_speed_gate(candidates, env_speed_mbps, cfg);

        let mut speed_rejected_hard_by_ip = HashMap::new();
        for rej in &gate.rejected {
            speed_rejected_hard_by_ip.insert(rej.ip, rej.is_hard_error);
        }

        let mut measured_mbps_by_ip = HashMap::new();
        for c in candidates {
            if let Some(m) = c.mbps {
                measured_mbps_by_ip.insert(c.ip, m);
            }
        }

        let seed_eligible = if !gate.tested_passed.is_empty() {
            gate.tested_passed.clone()
        } else if gate.all_speed_tests_failed {
            Vec::new()
        } else {
            gate.all_survivors()
        };

        let mut final_scores_by_ip = HashMap::new();
        for s in gate.all_survivors() {
            final_scores_by_ip.insert(s.ip, s.final_score);
        }

        let refined: Vec<SeedRoundObservation> = candidates
            .iter()
            .map(|c| SeedRoundObservation {
                ip: c.ip,
                colo: c.colo.clone(),
                raw_score: c.raw_score,
                warm_ms: c.warm_ms,
                passed_http: true,
            })
            .collect();

        reconcile_seed_pool(
            seed_pool,
            &SeedRoundReconcileInput {
                refined: &refined,
                seed_eligible: &seed_eligible,
                speed_rejected_hard_by_ip: &speed_rejected_hard_by_ip,
                measured_mbps_by_ip: &measured_mbps_by_ip,
                final_scores_by_ip: &final_scores_by_ip,
                now_ts,
            },
        );
    }

    #[test]
    fn reconcile_refreshes_and_evicts_zombie_seed_without_admitting_unverified_tail() {
        let zombie = ip(1, 1);
        let non_seed_tail = ip(9, 9);

        // Full 10-seed pool: zombie frozen at stale morning score 125.0 + 9 afternoon seeds
        let mut full_pool = SeedPool::default();
        full_pool.add_or_update(zombie, Some("HKG".into()), 125.0, 110.0, Some(18.0), 1000);
        for i in 2..=10u8 {
            full_pool.add_or_update(
                ip(1, i),
                Some("SIN".into()),
                250.0 + i as f64 * 10.0,
                240.0,
                Some(12.0),
                1500,
            );
        }

        let mut candidates = Vec::new();
        // 5 fresh speed-verified winners (scores 240..280)
        for i in 1..=5u8 {
            let s = 230.0 + i as f64 * 10.0;
            candidates.push(speed_input(ip(2, i), "HKG", s, s - 10.0, true, Some(14.0)));
        }
        // Zombie seed passes HTTP outside Top-5 with terrible score 520.0 (untested tail)
        candidates.push(speed_input(zombie, "NRT", 520.0, 490.0, false, None));
        // Non-seed tail candidate also passes HTTP outside Top-5
        candidates.push(speed_input(non_seed_tail, "NRT", 410.0, 390.0, false, None));

        run_gate_and_reconcile(
            &mut full_pool,
            &candidates,
            12.0,
            &SpeedGateConfig::default(),
            2000,
        );

        assert_eq!(full_pool.len(), SEED_POOL_CAPACITY);
        assert!(!full_pool.contains(zombie));
        assert!(!full_pool.contains(non_seed_tail));
        for i in 1..=5u8 {
            assert!(full_pool.contains(ip(2, i)));
        }

        // Non-full pool: zombie stays enrolled but is refreshed (no stale 125 / stale mbps)
        let mut partial_pool = SeedPool::default();
        partial_pool.add_or_update(zombie, Some("HKG".into()), 125.0, 110.0, Some(18.0), 1000);
        run_gate_and_reconcile(
            &mut partial_pool,
            &candidates,
            12.0,
            &SpeedGateConfig::default(),
            2000,
        );
        assert_eq!(partial_pool.len(), 6);
        assert!(!partial_pool.contains(non_seed_tail));
        let zombie_entry = partial_pool
            .entries()
            .iter()
            .find(|e| e.ip == zombie)
            .expect("zombie kept in non-full pool");
        assert!((zombie_entry.score - 520.0).abs() < 1e-6);
        assert!((zombie_entry.warm_ms - 490.0).abs() < 1e-6);
        assert_eq!(zombie_entry.colo.as_deref(), Some("NRT"));
        assert_eq!(zombie_entry.mbps, None);
        assert_eq!(zombie_entry.consec_failures, 0);
        assert_eq!(zombie_entry.last_seen, 2000);
        assert_eq!(partial_pool.entries().last().unwrap().ip, zombie);
    }

    #[test]
    fn reconcile_penalizes_soft_rejected_existing_seed_without_hard_eviction() {
        let slow_seed = ip(1, 1);
        let mut pool = SeedPool::default();
        pool.add_or_update(slow_seed, Some("HKG".into()), 125.0, 110.0, Some(16.0), 1000);

        let cfg = SpeedGateConfig::default(); // min=4.0, target=10.0
        let candidates = vec![
            speed_input(slow_seed, "SIN", 200.0, 185.0, true, Some(1.5)), // below eff_min -> soft reject
            speed_input(ip(2, 1), "HKG", 220.0, 210.0, true, Some(12.0)),
            speed_input(ip(2, 2), "HKG", 230.0, 220.0, true, Some(14.0)),
            speed_input(ip(2, 3), "HKG", 240.0, 230.0, true, Some(15.0)),
            speed_input(ip(2, 4), "HKG", 250.0, 240.0, true, Some(16.0)),
        ];

        // Even across two consecutive soft rejections, existing seed is penalized, not hard-evicted
        run_gate_and_reconcile(&mut pool, &candidates, 12.0, &cfg, 2000);
        run_gate_and_reconcile(&mut pool, &candidates, 12.0, &cfg, 2600);

        let entry = pool
            .entries()
            .iter()
            .find(|e| e.ip == slow_seed)
            .expect("soft-rejected seed must not be hard-evicted");
        let expected_score = 200.0 * (1.0 + SPEED_PENALTY_MAX_WEIGHT);
        assert!((entry.score - expected_score).abs() < 1e-6);
        assert!((entry.warm_ms - 185.0).abs() < 1e-6);
        assert_eq!(entry.colo.as_deref(), Some("SIN"));
        assert_eq!(entry.mbps, Some(1.5));
        assert_eq!(entry.consec_failures, 0);
        assert_eq!(entry.last_seen, 2600);
        // Penalized score (290.0) ranks behind the four verified winners (220..250)
        assert_eq!(pool.entries().last().unwrap().ip, slow_seed);
    }

    #[test]
    fn reconcile_hard_error_increments_failures_and_evicts_on_second_failure() {
        let broken_seed = ip(1, 1);
        let mut pool = SeedPool::default();
        pool.add_or_update(broken_seed, Some("HKG".into()), 125.0, 110.0, Some(16.0), 1000);

        let cfg = SpeedGateConfig::default();
        let candidates = vec![
            speed_input(broken_seed, "HKG", 150.0, 140.0, true, None), // hard speedtest error
            speed_input(ip(2, 1), "HKG", 220.0, 210.0, true, Some(12.0)),
            speed_input(ip(2, 2), "HKG", 230.0, 220.0, true, Some(14.0)),
            speed_input(ip(2, 3), "HKG", 240.0, 230.0, true, Some(15.0)),
        ];

        // 1st hard failure -> consec_failures = 1, still kept
        run_gate_and_reconcile(&mut pool, &candidates, 12.0, &cfg, 2000);
        let entry = pool
            .entries()
            .iter()
            .find(|e| e.ip == broken_seed)
            .expect("kept after 1st hard failure");
        assert_eq!(entry.consec_failures, 1);
        assert_eq!(entry.last_seen, 2000);

        // 2nd consecutive hard failure -> evicted
        run_gate_and_reconcile(&mut pool, &candidates, 12.0, &cfg, 2600);
        assert!(!pool.contains(broken_seed));

        // Also verify all_speed_tests_failed fallback (seed_eligible empty) does not resurrect
        // a hard-failed seed via latency fallback
        let solo_seed = ip(1, 9);
        let mut solo_pool = SeedPool::default();
        solo_pool.add_or_update(solo_seed, Some("HKG".into()), 125.0, 110.0, Some(16.0), 1000);
        let solo_failed = vec![speed_input(solo_seed, "HKG", 150.0, 140.0, true, None)];

        run_gate_and_reconcile(&mut solo_pool, &solo_failed, 12.0, &cfg, 3000);
        assert_eq!(solo_pool.entries()[0].consec_failures, 1);
        run_gate_and_reconcile(&mut solo_pool, &solo_failed, 12.0, &cfg, 3600);
        assert!(!solo_pool.contains(solo_seed));
    }

    #[test]
    fn funnel_soft_colo_quotas_and_refine_subnet_dedup_work_with_single_colo_fallback() {
        use crate::strategy::subnet::parse_cidrs_to_subnets;

        let subnets = parse_cidrs_to_subnets("104.16.0.0/16\n172.64.0.0/16");
        let mut table = SubnetScoreTable::new(subnets, vec![]);

        // 50 fast SIN subnets + 20 NRT subnets + 10 unknown-colo subnets
        let mut tcp_passed = Vec::new();
        for i in 1..=50u8 {
            let addr = IpAddr::V4(Ipv4Addr::new(104, 16, i, 10));
            table.record_colo(addr, Some("SIN"));
            tcp_passed.push(addr);
        }
        for i in 1..=20u8 {
            let addr = IpAddr::V4(Ipv4Addr::new(172, 64, i, 10));
            table.record_colo(addr, Some("NRT"));
            tcp_passed.push(addr);
        }
        for i in 60..=69u8 {
            tcp_passed.push(IpAddr::V4(Ipv4Addr::new(104, 16, i, 10))); // unknown colo
        }

        // Multi-colo TCP -> Coarse (60 slots, soft cap 24/colo): SIN capped at 24, NRT 20 + 10 unknown = 54,
        // Pass 2 backfills 6 deferred SIN -> 30 SIN + 20 NRT + 10 unknown = 60!
        let coarse_in = select_tcp_for_coarse(
            &tcp_passed,
            &table,
            COARSE_CANDIDATE_COUNT,
            COARSE_INPUT_MAX_PER_COLO,
        );
        assert_eq!(coarse_in.len(), 60);
        let nrt_in = coarse_in
            .iter()
            .filter(|&&ip| table.subnet_colo(ip) == Some("NRT"))
            .count();
        assert_eq!(nrt_in, 20, "all 20 NRT candidates must survive SIN TCP flood");

        // Single-colo COLO_ALLOW setup (70 SIN only): Pass 2 backfills to full 60 slots!
        let sin_only: Vec<IpAddr> = (1..=70u8)
            .map(|i| {
                let addr = IpAddr::V4(Ipv4Addr::new(104, 16, 100 + i, 1));
                table.record_colo(addr, Some("SIN"));
                addr
            })
            .collect();
        let sin_coarse_in = select_tcp_for_coarse(
            &sin_only,
            &table,
            COARSE_CANDIDATE_COUNT,
            COARSE_INPUT_MAX_PER_COLO,
        );
        assert_eq!(sin_coarse_in.len(), 60);

        // Coarse -> Refine (8 slots, soft cap 4/colo)
        let mut coarse_passed = Vec::new();
        for i in 1..=6u8 {
            coarse_passed.push(CoarseProbeResult {
                ip: IpAddr::V4(Ipv4Addr::new(104, 16, i, 10)),
                colo: Some("SIN".into()),
                warm_score: 90.0 + i as f64,
                warm_ms: 85.0,
                cold_ms: 210.0,
                tcp_ms: Some(65.0),
                tls_ms: Some(80.0),
            });
        }
        for i in 1..=5u8 {
            coarse_passed.push(CoarseProbeResult {
                ip: IpAddr::V4(Ipv4Addr::new(172, 64, 53, i)), // same /24!
                colo: Some("NRT".into()),
                warm_score: 110.0 + i as f64,
                warm_ms: 105.0,
                cold_ms: 230.0,
                tcp_ms: Some(55.0),
                tls_ms: Some(70.0),
            });
        }
        let winners = select_coarse_winners(
            &coarse_passed,
            &tcp_passed,
            &table,
            COARSE_PASS_COUNT,
            COARSE_WINNERS_MAX_PER_COLO,
        );
        assert_eq!(winners.len(), 8);
        assert_eq!(
            winners
                .iter()
                .filter(|ip| ip.to_string().starts_with("172.64.53."))
                .count(),
            4
        );

        // Refine list assembly: seed + coarse capped at <= 2 IPs per /24, current_ip always appended!
        let seeds = vec![IpAddr::V4(Ipv4Addr::new(172, 64, 53, 99))];
        let cur_ip = IpAddr::V4(Ipv4Addr::new(172, 64, 53, 200));
        let cohort = assemble_refine_cohort(&seeds, &winners, Some(cur_ip), REFINE_MAX_PER_SUBNET24);

        let seed_and_coarse_53 = cohort
            .iter()
            .filter(|(ip, src)| *src != "current" && subnet_key(*ip) == "172.64.53.0/24")
            .count();
        assert_eq!(
            seed_and_coarse_53, 2,
            "seed + coarse must cap duplicate /24 at 2 distinct IPs"
        );
        assert!(
            cohort.contains(&(cur_ip, "current")),
            "current_ip must always be appended even if /24 already reached 2"
        );
    }

    #[test]
    fn secondary_colo_speedtest_topup_picks_best_untested_colos_only_when_below_target() {
        let inputs_slow = vec![
            speed_input(ip(1, 1), "SIN", 110.0, 100.0, true, Some(3.2)),
            speed_input(ip(1, 2), "SIN", 112.0, 102.0, true, Some(4.5)),
            speed_input(ip(1, 3), "SIN", 115.0, 105.0, true, Some(3.8)),
            speed_input(ip(1, 4), "SIN", 118.0, 108.0, true, Some(2.9)),
            speed_input(ip(1, 5), "SIN", 120.0, 110.0, true, Some(4.1)),
            speed_input(ip(1, 6), "SIN", 122.0, 112.0, false, None), // already-tested colo SIN -> skip
            speed_input(ip(2, 1), "NRT", 130.0, 120.0, false, None), // best NRT -> pick!
            speed_input(ip(2, 2), "NRT", 135.0, 125.0, false, None), // 2nd NRT -> skip
            speed_input(ip(3, 1), "HKG", 140.0, 130.0, false, None), // best HKG -> pick!
            speed_input(ip(4, 1), "LAX", 150.0, 140.0, false, None), // 3rd untested colo -> capped at 2
        ];

        let topup = select_secondary_colo_speedtest_indices(&inputs_slow, 10.0, 2);
        assert_eq!(topup, vec![6, 8]);

        // When top-5 already achieved >= target_speed_mbps (10.0), zero extra speedtests are run
        let mut inputs_fast = inputs_slow;
        inputs_fast[1].mbps = Some(14.5);
        assert!(select_secondary_colo_speedtest_indices(&inputs_fast, 10.0, 2).is_empty());
    }

    #[test]
    fn live_state_regime_advance_preserves_mid_run_health_degraded_transition() {
        let db = Database::open_in_memory().unwrap();

        // Round starts at t=1000 in Normal (105ms, 14 Mbps)
        let mut start_st = db.get_runtime_state().unwrap();
        start_st.regime = "normal".into();
        start_st.env_warm_ms = 105.0;
        start_st.env_speed_mbps = 14.0;
        start_st.regime_since = 1000;
        db.save_runtime_state(&start_st).unwrap();

        // Mid-run (t=1040): HealthMonitor 5-seed cohort senses evening congestion -> Degraded (210ms)
        let mut mid_st = db.get_runtime_state().unwrap();
        mid_st.regime = "degraded".into();
        mid_st.env_warm_ms = 210.0;
        mid_st.regime_since = 1040;
        db.save_runtime_state(&mid_st).unwrap();

        // Step 9 acquires SwitchLock at t=1085 and loads fresh live_state with boundary cohort (128ms, 7.2Mbps)
        // Hysteresis check: from Degraded(210ms), EMA warm = 0.5*210 + 0.5*128 = 169ms (> 130ms) -> MUST stay Degraded!
        let mut live_state = db.get_runtime_state().unwrap();
        let (engine, reg_up) = advance_regime_from_live_state(
            &mut live_state,
            &[122.0, 125.0, 128.0, 130.0, 135.0],
            &[7.0, 7.2, 7.5],
            1085,
        );
        db.save_runtime_state(&live_state).unwrap();

        assert_eq!(engine.regime, Regime::Degraded);
        assert!(!reg_up.transitioned);
        assert_eq!(live_state.regime, "degraded");
        assert_eq!(live_state.regime_since, 1040);
        assert!((live_state.env_warm_ms - 169.0).abs() < 1e-6);
    }
}
