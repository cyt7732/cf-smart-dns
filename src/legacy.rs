use std::net::IpAddr;
use std::path::Path;

use anyhow::{Context, Result};
use chrono::{Local, NaiveDateTime, TimeZone, Utc};
use serde::{Deserialize, Serialize};

use crate::db::{Database, SeedRow, SubnetScoreRow};
use crate::strategy::seed::SEED_POOL_CAPACITY;
use crate::strategy::subnet::{
    DEFAULT_SUBNET_SCORE, HTTP_REL_BASE, HTTP_REL_MAX, HTTP_REL_MIN, MAX_EFFECTIVE_SCORE,
    MIN_EFFECTIVE_SCORE,
};

#[derive(Debug, Deserialize)]
struct LegacySeedRecord {
    #[serde(alias = "Ip", alias = "ip")]
    ip: String,
    #[serde(alias = "Score", alias = "score", default)]
    score: f64,
    #[serde(alias = "DelayMs", alias = "delayMs", alias = "warm_ms", default)]
    delay_ms: f64,
    #[serde(alias = "ConsecutiveFailures", alias = "consecutiveFailures", default)]
    consecutive_failures: u32,
    #[serde(alias = "LastSeen", alias = "lastSeen", default)]
    last_seen: String,
}

#[derive(Debug, Deserialize)]
struct LegacySubnetRecord {
    #[serde(alias = "Subnet", alias = "subnet")]
    subnet: String,
    #[serde(alias = "BestScore", alias = "bestScore", default)]
    best_score: f64,
    #[serde(alias = "HttpScore", alias = "httpScore", default)]
    http_score: f64,
    #[serde(alias = "Hits", alias = "hits", default)]
    hits: u32,
    #[serde(alias = "Failures", alias = "failures", default)]
    failures: u32,
    #[serde(alias = "TcpScore", alias = "tcpScore", default)]
    tcp_score: f64,
    #[serde(alias = "TcpSamples", alias = "tcpSamples", default)]
    tcp_samples: u32,
    #[serde(alias = "LastSeen", alias = "lastSeen", default)]
    last_seen: String,
}

#[derive(Debug, Deserialize)]
struct LegacySwitchState {
    #[serde(alias = "CurrentIp", alias = "currentIp", default)]
    current_ip: String,
    #[serde(alias = "CurrentScore", alias = "currentScore", default)]
    current_score: f64,
    #[serde(alias = "CurrentDelayMs", alias = "currentDelayMs", default)]
    current_delay_ms: f64,
    #[serde(alias = "CurrentColdMs", alias = "currentColdMs", default)]
    current_cold_ms: f64,
    #[serde(alias = "LastSwitchAt", alias = "lastSwitchAt", default)]
    last_switch_at: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LegacyImportReport {
    pub seeds_imported: usize,
    pub subnets_imported: usize,
    pub subnets_with_http_hits: usize,
    pub current_ip_imported: Option<String>,
    pub notes: Vec<String>,
}

/// Import legacy CloudflareFastCDN `/data` files (`seed_pool.json`, `subnet_scores.json`,
/// optional `switch_state.json`) into SQLite, rescaling legacy HTTP scores to the v1.0 relative `[180..420]` scale.
pub fn import_legacy_dir(db: &Database, dir: &Path) -> Result<LegacyImportReport> {
    if !dir.exists() || !dir.is_dir() {
        anyhow::bail!("旧版数据目录不存在或不是文件夹: {}", dir.display());
    }

    let seed_json = read_optional_file(&dir.join("seed_pool.json"))?;
    let subnet_json = read_optional_file(&dir.join("subnet_scores.json"))?;
    let switch_json = read_optional_file(&dir.join("switch_state.json"))?;

    import_legacy_payloads(
        db,
        seed_json.as_deref(),
        subnet_json.as_deref(),
        switch_json.as_deref(),
    )
}

/// Core JSON payload importer (shared by CLI `import-legacy` and Web API upload endpoint).
pub fn import_legacy_payloads(
    db: &Database,
    seed_pool_json: Option<&str>,
    subnet_scores_json: Option<&str>,
    switch_state_json: Option<&str>,
) -> Result<LegacyImportReport> {
    let now = Utc::now().timestamp();
    let mut report = LegacyImportReport::default();

    // 1. Seed pool
    if let Some(raw) = seed_pool_json.filter(|s| !s.trim().is_empty()) {
        let legacy_seeds: Vec<LegacySeedRecord> =
            serde_json::from_str(raw).context("解析旧版 seed_pool.json 失败")?;
        let mut rows: Vec<SeedRow> = legacy_seeds
            .into_iter()
            .filter_map(|s| {
                let ip = s.ip.trim().parse::<IpAddr>().ok()?;
                if s.score <= 0.0 || !s.score.is_finite() {
                    return None;
                }
                let warm_ms = if s.delay_ms > 0.0 { s.delay_ms } else { s.score };
                Some(SeedRow {
                    ip: ip.to_string(),
                    colo: None,
                    score: s.score,
                    warm_ms,
                    mbps: None,
                    consec_failures: s.consecutive_failures,
                    last_seen: parse_legacy_ts(&s.last_seen, now),
                })
            })
            .collect();
        rows.sort_by(|a, b| a.score.total_cmp(&b.score));
        rows.truncate(SEED_POOL_CAPACITY);
        report.seeds_imported = rows.len();
        db.replace_seeds(&rows)?;
        report.notes.push(format!("已导入 {} 个种子 IP", rows.len()));
    } else {
        report.notes.push("未找到 seed_pool.json，已跳过种子导入".into());
    }

    // 2. Subnet scores (rescale legacy HTTP scores onto the relative [180..420] scale)
    if let Some(raw) = subnet_scores_json.filter(|s| !s.trim().is_empty()) {
        let legacy_subnets: Vec<LegacySubnetRecord> =
            serde_json::from_str(raw).context("解析旧版 subnet_scores.json 失败")?;

        // Find anchor minimum positive HTTP score to normalize relative ratios cleanly
        let min_http_anchor = legacy_subnets
            .iter()
            .filter(|r| r.hits > 0)
            .map(|r| if r.http_score > 0.0 { r.http_score } else { r.best_score })
            .filter(|v| v.is_finite() && *v > 0.0)
            .fold(f64::INFINITY, f64::min);
        let anchor = if min_http_anchor.is_finite() && min_http_anchor > 0.0 {
            min_http_anchor.max(80.0)
        } else {
            230.0
        };

        let mut rows = Vec::with_capacity(legacy_subnets.len());
        let mut http_hits = 0usize;

        for rec in legacy_subnets {
            let subnet = rec.subnet.trim();
            if subnet.is_empty() || !subnet.contains('/') {
                continue;
            }
            let tcp_score = if rec.tcp_score > 0.0 && rec.tcp_score.is_finite() {
                rec.tcp_score.clamp(MIN_EFFECTIVE_SCORE, MAX_EFFECTIVE_SCORE)
            } else {
                DEFAULT_SUBNET_SCORE
            };

            let (http_score, best_score) = if rec.hits > 0 {
                http_hits += 1;
                let src_http = if rec.http_score > 0.0 {
                    rec.http_score
                } else {
                    rec.best_score
                };
                let rel_http = if src_http > 0.0 {
                    (HTTP_REL_BASE * (src_http / anchor)).clamp(HTTP_REL_MIN, HTTP_REL_MAX)
                } else {
                    HTTP_REL_BASE
                };
                let src_best = if rec.best_score > 0.0 {
                    rec.best_score
                } else {
                    src_http
                };
                let rel_best = if src_best > 0.0 {
                    (HTTP_REL_BASE * (src_best / anchor)).clamp(HTTP_REL_MIN, HTTP_REL_MAX)
                } else {
                    rel_http
                };
                (rel_http, rel_best)
            } else {
                (0.0, 0.0)
            };

            rows.push(SubnetScoreRow {
                subnet: subnet.to_string(),
                colo: None,
                http_score,
                best_score,
                hits: rec.hits,
                failures: rec.failures,
                tcp_score,
                tcp_samples: rec.tcp_samples,
                last_seen: parse_legacy_ts(&rec.last_seen, now),
            });
        }

        report.subnets_imported = rows.len();
        report.subnets_with_http_hits = http_hits;
        db.upsert_subnet_scores(&rows)?;
        report.notes.push(format!(
            "已导入 {} 个网段（其中 {} 个含 HTTP 命中，按基准 {:.1} 换算至相对标尺 [180..420]）",
            rows.len(),
            http_hits,
            anchor
        ));
    } else {
        report
            .notes
            .push("未找到 subnet_scores.json，已跳过网段表导入".into());
    }

    // 3. Optional switch_state.json (only if runtime_state has no current_ip yet)
    if let Some(raw) = switch_state_json.filter(|s| !s.trim().is_empty())
        && let Ok(sw) = serde_json::from_str::<LegacySwitchState>(raw)
        && let Ok(ip) = sw.current_ip.trim().parse::<IpAddr>()
    {
        let mut st = db.get_runtime_state()?;
        if st.current_ip.is_none() {
            st.current_ip = Some(ip.to_string());
            st.current_score = sw.current_score.max(0.0);
            st.current_warm_ms = sw.current_delay_ms.max(0.0);
            st.current_cold_ms = sw.current_cold_ms.max(0.0);
            if !sw.last_switch_at.trim().is_empty() {
                st.last_switch_at = Some(parse_legacy_ts(&sw.last_switch_at, now));
            }
            db.save_runtime_state(&st)?;
            report.current_ip_imported = Some(ip.to_string());
            report
                .notes
                .push(format!("已继承当前在用 IP: {ip}（评分 {:.1}）", st.current_score));
        }
    }

    Ok(report)
}

fn read_optional_file(path: &Path) -> Result<Option<String>> {
    if !path.exists() {
        return Ok(None);
    }
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("读取文件失败: {}", path.display()))?;
    Ok(Some(text))
}

fn parse_legacy_ts(text: &str, fallback: i64) -> i64 {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return fallback;
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(trimmed) {
        return dt.timestamp();
    }
    if let Ok(naive) = NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%d %H:%M:%S") {
        if let Some(local) = Local.from_local_datetime(&naive).earliest() {
            return local.timestamp();
        }
        return naive.and_utc().timestamp();
    }
    fallback
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn imports_legacy_directory_and_rescales_http_scores() {
        let dir = tempdir().unwrap();
        std::fs::write(
            dir.path().join("seed_pool.json"),
            r#"[
              {"Ip":"104.16.1.10","Score":102.5,"DelayMs":98.0,"ConsecutiveFailures":0,"LastSeen":"2026-12-20 10:00:00"},
              {"Ip":"104.16.2.20","Score":115.0,"DelayMs":108.0,"ConsecutiveFailures":1,"LastSeen":"2026-12-20 11:00:00"}
            ]"#,
        )
        .unwrap();
        std::fs::write(
            dir.path().join("subnet_scores.json"),
            r#"[
              {"Subnet":"104.16.1.0/24","BestScore":240.0,"HttpScore":240.0,"Hits":8,"Failures":0,"TcpScore":260.0,"TcpSamples":6,"LastSeen":"2026-12-20 10:00:00"},
              {"Subnet":"104.16.2.0/24","BestScore":360.0,"HttpScore":360.0,"Hits":3,"Failures":1,"TcpScore":380.0,"TcpSamples":4,"LastSeen":"2026-12-20 10:00:00"},
              {"Subnet":"104.19.78.0/24","BestScore":0,"Hits":0,"TcpScore":570.0,"TcpSamples":2,"LastSeen":"2026-11-03 14:35:22"}
            ]"#,
        )
        .unwrap();
        std::fs::write(
            dir.path().join("switch_state.json"),
            r#"{"CurrentIp":"104.16.1.10","CurrentScore":102.5,"CurrentDelayMs":98.0,"CurrentColdMs":410.0,"LastSwitchAt":"2026-12-20 10:00:00"}"#,
        )
        .unwrap();

        let db = Database::open_in_memory().unwrap();
        let report = import_legacy_dir(&db, dir.path()).unwrap();
        assert_eq!(report.seeds_imported, 2);
        assert_eq!(report.subnets_imported, 3);
        assert_eq!(report.subnets_with_http_hits, 2);
        assert_eq!(report.current_ip_imported.as_deref(), Some("104.16.1.10"));

        let subnets = db.load_subnet_scores().unwrap();
        let best = subnets.iter().find(|s| s.subnet == "104.16.1.0/24").unwrap();
        let mid = subnets.iter().find(|s| s.subnet == "104.16.2.0/24").unwrap();
        // Best subnet anchored to 200.0; 1.5x worse subnet scaled to 300.0!
        assert!((best.http_score - 200.0).abs() < 1e-6);
        assert!((mid.http_score - 300.0).abs() < 1e-6);

        let st = db.get_runtime_state().unwrap();
        assert_eq!(st.current_ip.as_deref(), Some("104.16.1.10"));
    }
}
