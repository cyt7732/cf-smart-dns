use std::net::{IpAddr, Ipv4Addr};
use std::time::Duration;

use anyhow::Result;
use serde::Deserialize;

use crate::config::AppConfig;
use crate::db::Database;
use crate::probe::{ColoFilter, HttpProber, TcpPingConfig, run_tcp_screen};
use crate::strategy::score::ProbeScore;
use crate::strategy::subnet::load_subnets_from_path_or_default;

#[derive(Debug, Default)]
pub struct CheckReport {
    pub passed: usize,
    pub warnings: usize,
    pub failed: usize,
}

impl CheckReport {
    pub fn ok(&self) -> bool {
        self.failed == 0
    }

    fn pass(&mut self, section: &str, detail: impl AsRef<str>) {
        self.passed += 1;
        println!("  [PASS] {section}: {}", detail.as_ref());
    }

    fn warn(&mut self, section: &str, detail: impl AsRef<str>) {
        self.warnings += 1;
        println!("  [WARN] {section}: {}", detail.as_ref());
    }

    fn fail(&mut self, section: &str, detail: impl AsRef<str>) {
        self.failed += 1;
        println!("  [FAIL] {section}: {}", detail.as_ref());
    }
}

/// Execute `cf-smart-dns --check` (Spec B5):
/// validates config, SQLite WAL R/W, CIDR subnet list, direct TCP/HTTPS+CF-RAY probe, and Cloudflare token permissions.
pub async fn run_self_check(cfg: &AppConfig, offline: bool) -> Result<CheckReport> {
    let mut report = CheckReport::default();
    println!("=== cf-smart-dns 自检 (--check) ===");

    // 1. Configuration validation
    match cfg.validate() {
        Ok(()) => report.pass("配置校验", "参数结构合法"),
        Err(errs) => {
            for e in errs {
                report.fail("配置校验", e);
            }
        }
    }

    // 2. SQLite WAL & R/W check
    let mut effective_cfg = cfg.clone();
    match Database::open(&cfg.db_path) {
        Ok(db) => {
            let mode = db.journal_mode().unwrap_or_else(|_| "unknown".into());
            match db.verify_rw() {
                Ok(()) => {
                    report.pass(
                        "SQLite 读写",
                        format!(
                            "{} (journal_mode={}, 读写回环正常)",
                            cfg.db_path.display(),
                            mode
                        ),
                    );
                }
                Err(e) => report.fail("SQLite 读写", format!("{e:#}")),
            }

            if let Ok(db_settings) = db.get_all_settings()
                && !db_settings.is_empty()
            {
                effective_cfg.apply_db_overrides(&db_settings);
                report.pass(
                    "DB 配置覆盖",
                    format!("已加载 {} 条持久化配置项", db_settings.len()),
                );
            }

            if let Ok(state) = db.get_runtime_state() {
                report.pass(
                    "运行状态表",
                    format!(
                        "regime={}, env_warm={:.1}ms, env_speed={:.1}Mbps, current_ip={}",
                        state.regime,
                        state.env_warm_ms,
                        state.env_speed_mbps,
                        state.current_ip.as_deref().unwrap_or("(未分配)")
                    ),
                );
            }
        }
        Err(e) => report.fail("SQLite 打开", format!("{e:#}")),
    }

    // 3. IP CIDR list check
    let (subnets, used_builtin) = load_subnets_from_path_or_default(&effective_cfg.ip_list_path);
    if subnets.is_empty() {
        report.fail("网段清单", "展开后 /24 网段数为 0");
    } else {
        let src = if used_builtin {
            "内置默认 Cloudflare IPv4 清单".to_string()
        } else {
            effective_cfg.ip_list_path.display().to_string()
        };
        report.pass("网段清单", format!("{src} -> {} 个 /24 网段", subnets.len()));
    }

    // 4. Direct TCP + HTTPS probe + CF-RAY + Proxy guard check
    if offline {
        report.warn("直连探测", "已指定 --offline，跳过外网直连探测与 CF API 校验");
    } else {
        check_direct_probe(&effective_cfg, &mut report).await;
        check_cloudflare_api(&effective_cfg, &mut report).await;
    }

    println!();
    println!("当前生效配置摘要（敏感字段已掩码）：");
    for (k, v) in effective_cfg.masked_summary() {
        println!("  {k:24} = {v}");
    }
    println!();
    println!(
        "自检结果：PASS {} / WARN {} / FAIL {}",
        report.passed, report.warnings, report.failed
    );

    Ok(report)
}

async fn check_direct_probe(cfg: &AppConfig, report: &mut CheckReport) {
    let sample_ips = [
        IpAddr::V4(Ipv4Addr::new(104, 18, 10, 10)),
        IpAddr::V4(Ipv4Addr::new(172, 67, 10, 10)),
        IpAddr::V4(Ipv4Addr::new(104, 21, 10, 10)),
    ];
    let tcp_cfg = TcpPingConfig {
        port: 443,
        ping_count: 3,
        concurrency: 3,
        connect_timeout: Duration::from_millis(cfg.tcp_timeout_ms),
        proxy_anomaly_ms: cfg.proxy_anomaly_ms,
    };

    let tcp = run_tcp_screen(&sample_ips, &tcp_cfg).await;
    if tcp.responded_count == 0 {
        report.fail(
            "直连 TCP 443",
            "无法直连任何示例 Cloudflare 边缘 IP (:443)",
        );
        return;
    }

    let best_tcp = &tcp.results[0];
    let med = tcp.median_ms.unwrap_or(best_tcp.avg_ms);
    if tcp.proxy_anomaly {
        report.warn(
            "代理防呆告警",
            format!(
                "TCP 中位仅 {:.2}ms (< {:.1}ms)，疑似宿主机开启透明代理/回环，将跳过写入网段表！",
                med, cfg.proxy_anomaly_ms
            ),
        );
    } else {
        report.pass(
            "直连 TCP 443",
            format!(
                "{}/{} 响应，最优 {}:443 平均 {:.1}ms（中位 {:.1}ms，无透明代理异常）",
                tcp.responded_count,
                tcp.total_sampled,
                best_tcp.ip,
                best_tcp.avg_ms,
                med
            ),
        );
    }

    let Ok(probe_url) = cfg.probe_uri() else {
        report.fail("直连 HTTPS 精测", "HTTP_PROBE_URL 无效");
        return;
    };

    let colo_filter = ColoFilter::new(cfg.colo_allow.clone(), cfg.colo_block.clone());
    let Ok(prober) = HttpProber::new(
        probe_url,
        Duration::from_millis(cfg.http_probe_timeout_ms),
        cfg.http_probe_headers.clone(),
        colo_filter,
    ) else {
        report.fail("直连 HTTPS 精测", "初始化 TLS 客户端失败");
        return;
    };

    let mut last_failure = String::new();
    for r in &tcp.results {
        let stats = prober
            .probe_connection(
                r.ip,
                3,
                Duration::from_millis(300),
                Duration::from_millis(300),
                2,
            )
            .await;
        let scored = ProbeScore::compute(&stats);

        if scored.valid && stats.success >= 2 && !stats.skip_node {
            report.pass(
                "直连 HTTPS 精测",
                format!(
                    "{} 机房={} TCP={:.1}ms TLS={:.1}ms TTFB={:.1}ms 冷={:.1}ms 稳={:.1}ms 评分={:.1}",
                    r.ip,
                    stats.colo.as_deref().unwrap_or("?"),
                    stats.tcp_ms.unwrap_or(0.0),
                    stats.tls_ms.unwrap_or(0.0),
                    stats.ttfb_ms.unwrap_or(0.0),
                    scored.cold_ms,
                    scored.warm_ms,
                    scored.score
                ),
            );
            return;
        }
        last_failure = format!(
            "{} (机房={}, {}/{}): {}",
            r.ip,
            stats.colo.as_deref().unwrap_or("?"),
            stats.success,
            stats.total,
            stats.error.as_deref().unwrap_or("Unknown")
        );
    }

    report.fail("直连 HTTPS 精测", last_failure);
}

#[derive(Deserialize)]
struct CfApiEnvelope<T> {
    success: bool,
    result: Option<T>,
    #[serde(default)]
    errors: Vec<CfApiError>,
}

#[derive(Deserialize)]
struct CfApiError {
    code: i64,
    message: String,
}

#[derive(Deserialize)]
struct CfTokenVerifyResult {
    status: String,
}

#[derive(Deserialize)]
struct CfZoneItem {
    id: String,
    name: String,
}

async fn check_cloudflare_api(cfg: &AppConfig, report: &mut CheckReport) {
    let Some(token) = cfg
        .cloudflare_api_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        report.warn("Cloudflare API", "未配置 CLOUDFLARE_API_TOKEN，跳过令牌与 Zone 校验");
        return;
    };

    let Ok(client) = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .no_proxy()
        .build()
    else {
        report.fail("Cloudflare API", "初始化 HTTP 客户端失败");
        return;
    };

    let verify_res = client
        .get("https://api.cloudflare.com/client/v4/user/tokens/verify")
        .bearer_auth(token)
        .send()
        .await;

    match verify_res {
        Ok(resp) => match resp.json::<CfApiEnvelope<CfTokenVerifyResult>>().await {
            Ok(body) if body.success => {
                let status = body
                    .result
                    .map(|r| r.status)
                    .unwrap_or_else(|| "active".into());
                report.pass("Cloudflare Token", format!("令牌验证通过 (status={status})"));
            }
            Ok(body) => {
                let msg = body
                    .errors
                    .first()
                    .map(|e| format!("[{}] {}", e.code, e.message))
                    .unwrap_or_else(|| "unknown error".into());
                report.fail("Cloudflare Token", format!("令牌校验失败: {msg}"));
                return;
            }
            Err(e) => {
                report.fail("Cloudflare Token", format!("解析响应失败: {e}"));
                return;
            }
        },
        Err(e) => {
            report.fail("Cloudflare Token", format!("请求失败: {e}"));
            return;
        }
    }

    let domains = cfg.all_domains();
    if domains.is_empty() {
        report.warn("Cloudflare Zone", "未配置 CLOUDFLARE_DOMAINS*，跳过 Zone 权限检查");
        return;
    }

    for domain in domains {
        match resolve_cf_zone(&client, token, &domain).await {
            Ok(Some(zone)) => report.pass(
                "Cloudflare Zone",
                format!("{domain} -> Zone {} ({})", zone.name, zone.id),
            ),
            Ok(None) => report.fail(
                "Cloudflare Zone",
                format!("{domain} 未找到匹配 Zone（请检查令牌 Zone:Read 权限与域名拼写）"),
            ),
            Err(e) => report.fail("Cloudflare Zone", format!("{domain} 查询异常: {e}")),
        }
    }
}

async fn resolve_cf_zone(
    client: &reqwest::Client,
    token: &str,
    domain: &str,
) -> Result<Option<CfZoneItem>> {
    let labels: Vec<&str> = domain.trim().trim_end_matches('.').split('.').collect();
    if labels.len() < 2 {
        return Ok(None);
    }

    for start in 0..=(labels.len() - 2) {
        let candidate = labels[start..].join(".");
        let resp = client
            .get("https://api.cloudflare.com/client/v4/zones")
            .query(&[("name", candidate.as_str())])
            .bearer_auth(token)
            .send()
            .await?;
        let body: CfApiEnvelope<Vec<CfZoneItem>> = resp.json().await?;
        if body.success
            && let Some(zone) = body.result.and_then(|mut v| v.pop())
        {
            return Ok(Some(zone));
        }
    }

    Ok(None)
}
