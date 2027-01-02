use std::collections::HashMap;

use anyhow::Result;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::Database;

const SECS_PER_DAY: i64 = 86_400;
pub const RETENTION_RUN_CANDIDATES_DAYS: i64 = 14;
pub const RETENTION_METRICS_DAYS: i64 = 30;
pub const RETENTION_EVENTS_DAYS: i64 = 30;
pub const RETENTION_DNS_PROP_DAYS: i64 = 30;
pub const RETENTION_RUNS_DAYS: i64 = 90;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RuntimeStateRow {
    pub current_ip: Option<String>,
    pub current_colo: Option<String>,
    pub current_score: f64,
    pub current_warm_ms: f64,
    pub current_cold_ms: f64,
    pub current_mbps: Option<f64>,
    pub last_switch_at: Option<i64>,
    pub consec_failures: u32,
    pub regime: String,
    pub env_warm_ms: f64,
    pub env_speed_mbps: f64,
    pub regime_since: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewRunRecord {
    pub started_at: i64,
    pub finished_at: i64,
    pub trigger: String,
    pub regime: String,
    pub env_warm_ms: Option<f64>,
    pub env_speed_mbps: Option<f64>,
    pub eff_min_speed_mbps: Option<f64>,
    pub eff_target_mbps: Option<f64>,
    pub sampled_count: usize,
    pub tcp_passed: usize,
    pub coarse_passed: usize,
    pub refine_total: usize,
    pub refine_passed: usize,
    pub assigned_ip: Option<String>,
    pub assigned_colo: Option<String>,
    pub assigned_warm_ms: Option<f64>,
    pub assigned_cold_ms: Option<f64>,
    pub assigned_mbps: Option<f64>,
    pub switched: bool,
    pub switch_reason: Option<String>,
    pub dns_ok: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunRecord {
    pub id: i64,
    pub started_at: i64,
    pub finished_at: i64,
    pub trigger: String,
    pub regime: String,
    pub env_warm_ms: Option<f64>,
    pub env_speed_mbps: Option<f64>,
    pub eff_min_speed_mbps: Option<f64>,
    pub eff_target_mbps: Option<f64>,
    pub sampled_count: usize,
    pub tcp_passed: usize,
    pub coarse_passed: usize,
    pub refine_total: usize,
    pub refine_passed: usize,
    pub assigned_ip: Option<String>,
    pub assigned_colo: Option<String>,
    pub assigned_warm_ms: Option<f64>,
    pub assigned_cold_ms: Option<f64>,
    pub assigned_mbps: Option<f64>,
    pub switched: bool,
    pub switch_reason: Option<String>,
    pub dns_ok: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewRunCandidateRecord {
    pub ip: String,
    pub source: String,
    pub colo: Option<String>,
    pub http_ok: usize,
    pub http_total: usize,
    pub tcp_ms: Option<f64>,
    pub tls_ms: Option<f64>,
    pub cold_ms: Option<f64>,
    pub warm_ms: Option<f64>,
    pub warm_cv: Option<f64>,
    pub mbps: Option<f64>,
    pub raw_score: Option<f64>,
    pub final_score: Option<f64>,
    pub passed: bool,
    pub reject_note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunCandidateRecord {
    pub id: i64,
    pub run_id: i64,
    pub ip: String,
    pub source: String,
    pub colo: Option<String>,
    pub http_ok: usize,
    pub http_total: usize,
    pub tcp_ms: Option<f64>,
    pub tls_ms: Option<f64>,
    pub cold_ms: Option<f64>,
    pub warm_ms: Option<f64>,
    pub warm_cv: Option<f64>,
    pub mbps: Option<f64>,
    pub raw_score: Option<f64>,
    pub final_score: Option<f64>,
    pub passed: bool,
    pub reject_note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MetricPoint {
    pub ts: i64,
    pub source: String,
    pub ip: String,
    pub colo: Option<String>,
    pub regime: String,
    pub tcp_ms: Option<f64>,
    pub tls_ms: Option<f64>,
    pub cold_ms: Option<f64>,
    pub warm_ms: f64,
    pub mbps: Option<f64>,
    pub ok: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SeedRow {
    pub ip: String,
    pub colo: Option<String>,
    pub score: f64,
    pub warm_ms: f64,
    pub mbps: Option<f64>,
    pub consec_failures: u32,
    pub last_seen: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SubnetScoreRow {
    pub subnet: String,
    #[serde(default)]
    pub colo: Option<String>,
    pub http_score: f64,
    pub best_score: f64,
    pub hits: u32,
    pub failures: u32,
    pub tcp_score: f64,
    pub tcp_samples: u32,
    pub last_seen: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewEventRecord {
    pub ts: i64,
    pub category: String,
    pub level: String,
    pub ip: Option<String>,
    pub target_ip: Option<String>,
    pub metric_ms: Option<f64>,
    pub threshold: Option<f64>,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventRecord {
    pub id: i64,
    pub ts: i64,
    pub category: String,
    pub level: String,
    pub ip: Option<String>,
    pub target_ip: Option<String>,
    pub metric_ms: Option<f64>,
    pub threshold: Option<f64>,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewDnsPropagationRecord {
    pub ts: i64,
    pub provider: String,
    pub domain: String,
    pub target_ip: String,
    pub ttl: u32,
    pub delay_ms: Option<i64>,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DnsPropagationRecord {
    pub id: i64,
    pub ts: i64,
    pub provider: String,
    pub domain: String,
    pub target_ip: String,
    pub ttl: u32,
    pub delay_ms: Option<i64>,
    pub status: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PruneStats {
    pub run_candidates_deleted: usize,
    pub runs_deleted: usize,
    pub metrics_deleted: usize,
    pub events_deleted: usize,
    pub dns_propagations_deleted: usize,
}

impl Database {
    // ── Settings ─────────────────────────────────────────────────────────────

    pub fn get_all_settings(&self) -> Result<HashMap<String, String>> {
        let conn = self.lock();
        let mut stmt = conn.prepare("SELECT key, value FROM settings")?;
        let mut map = HashMap::new();
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        for row in rows {
            let (k, v) = row?;
            map.insert(k, v);
        }
        Ok(map)
    }

    pub fn set_settings_batch(&self, items: &[(String, String)], now_ts: i64) -> Result<()> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO settings (key, value, updated_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
            )?;
            for (k, v) in items {
                stmt.execute(params![k, v, now_ts])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn delete_setting(&self, key: &str) -> Result<bool> {
        let conn = self.lock();
        let n = conn.execute("DELETE FROM settings WHERE key = ?1", [key])?;
        Ok(n > 0)
    }

    // ── Runtime State ────────────────────────────────────────────────────────

    pub fn get_runtime_state(&self) -> Result<RuntimeStateRow> {
        let conn = self.lock();
        let row = conn.query_row(
            "SELECT current_ip, current_colo, current_score, current_warm_ms, current_cold_ms,
                    current_mbps, last_switch_at, consec_failures, regime, env_warm_ms,
                    env_speed_mbps, regime_since
             FROM runtime_state WHERE id = 1",
            [],
            |r| {
                Ok(RuntimeStateRow {
                    current_ip: r.get(0)?,
                    current_colo: r.get(1)?,
                    current_score: r.get(2)?,
                    current_warm_ms: r.get(3)?,
                    current_cold_ms: r.get(4)?,
                    current_mbps: r.get(5)?,
                    last_switch_at: r.get(6)?,
                    consec_failures: r.get::<_, i64>(7)?.max(0) as u32,
                    regime: r.get(8)?,
                    env_warm_ms: r.get(9)?,
                    env_speed_mbps: r.get(10)?,
                    regime_since: r.get(11)?,
                })
            },
        )?;
        Ok(row)
    }

    pub fn save_runtime_state(&self, state: &RuntimeStateRow) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "UPDATE runtime_state SET
                current_ip = ?1,
                current_colo = ?2,
                current_score = ?3,
                current_warm_ms = ?4,
                current_cold_ms = ?5,
                current_mbps = ?6,
                last_switch_at = ?7,
                consec_failures = ?8,
                regime = ?9,
                env_warm_ms = ?10,
                env_speed_mbps = ?11,
                regime_since = ?12
             WHERE id = 1",
            params![
                state.current_ip,
                state.current_colo,
                state.current_score,
                state.current_warm_ms,
                state.current_cold_ms,
                state.current_mbps,
                state.last_switch_at,
                state.consec_failures as i64,
                state.regime,
                state.env_warm_ms,
                state.env_speed_mbps,
                state.regime_since,
            ],
        )?;
        Ok(())
    }

    // ── Runs & Candidates ────────────────────────────────────────────────────

    pub fn insert_run_with_candidates(
        &self,
        run: &NewRunRecord,
        candidates: &[NewRunCandidateRecord],
    ) -> Result<i64> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO runs (
                started_at, finished_at, trigger, regime,
                env_warm_ms, env_speed_mbps, eff_min_speed_mbps, eff_target_mbps,
                sampled_count, tcp_passed, coarse_passed, refine_total, refine_passed,
                assigned_ip, assigned_colo, assigned_warm_ms, assigned_cold_ms, assigned_mbps,
                switched, switch_reason, dns_ok
            ) VALUES (
                ?1, ?2, ?3, ?4,
                ?5, ?6, ?7, ?8,
                ?9, ?10, ?11, ?12, ?13,
                ?14, ?15, ?16, ?17, ?18,
                ?19, ?20, ?21
            )",
            params![
                run.started_at,
                run.finished_at,
                run.trigger,
                run.regime,
                run.env_warm_ms,
                run.env_speed_mbps,
                run.eff_min_speed_mbps,
                run.eff_target_mbps,
                run.sampled_count as i64,
                run.tcp_passed as i64,
                run.coarse_passed as i64,
                run.refine_total as i64,
                run.refine_passed as i64,
                run.assigned_ip,
                run.assigned_colo,
                run.assigned_warm_ms,
                run.assigned_cold_ms,
                run.assigned_mbps,
                if run.switched { 1_i64 } else { 0_i64 },
                run.switch_reason,
                if run.dns_ok { 1_i64 } else { 0_i64 },
            ],
        )?;
        let run_id = tx.last_insert_rowid();

        {
            let mut stmt = tx.prepare(
                "INSERT INTO run_candidates (
                    run_id, ip, source, colo, http_ok, http_total,
                    tcp_ms, tls_ms, cold_ms, warm_ms, warm_cv, mbps,
                    raw_score, final_score, passed, reject_note
                ) VALUES (
                    ?1, ?2, ?3, ?4, ?5, ?6,
                    ?7, ?8, ?9, ?10, ?11, ?12,
                    ?13, ?14, ?15, ?16
                )",
            )?;
            for c in candidates {
                stmt.execute(params![
                    run_id,
                    c.ip,
                    c.source,
                    c.colo,
                    c.http_ok as i64,
                    c.http_total as i64,
                    c.tcp_ms,
                    c.tls_ms,
                    c.cold_ms,
                    c.warm_ms,
                    c.warm_cv,
                    c.mbps,
                    c.raw_score,
                    c.final_score,
                    if c.passed { 1_i64 } else { 0_i64 },
                    c.reject_note,
                ])?;
            }
        }

        tx.commit()?;
        Ok(run_id)
    }

    pub fn list_runs(&self, limit: usize, before_id: Option<i64>) -> Result<Vec<RunRecord>> {
        let conn = self.lock();
        let limit = limit.clamp(1, 200) as i64;
        let map_row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<RunRecord> {
            Ok(RunRecord {
                id: r.get(0)?,
                started_at: r.get(1)?,
                finished_at: r.get(2)?,
                trigger: r.get(3)?,
                regime: r.get(4)?,
                env_warm_ms: r.get(5)?,
                env_speed_mbps: r.get(6)?,
                eff_min_speed_mbps: r.get(7)?,
                eff_target_mbps: r.get(8)?,
                sampled_count: r.get::<_, i64>(9)?.max(0) as usize,
                tcp_passed: r.get::<_, i64>(10)?.max(0) as usize,
                coarse_passed: r.get::<_, i64>(11)?.max(0) as usize,
                refine_total: r.get::<_, i64>(12)?.max(0) as usize,
                refine_passed: r.get::<_, i64>(13)?.max(0) as usize,
                assigned_ip: r.get(14)?,
                assigned_colo: r.get(15)?,
                assigned_warm_ms: r.get(16)?,
                assigned_cold_ms: r.get(17)?,
                assigned_mbps: r.get(18)?,
                switched: r.get::<_, i64>(19)? != 0,
                switch_reason: r.get(20)?,
                dns_ok: r.get::<_, i64>(21)? != 0,
            })
        };

        let mut out = Vec::new();
        if let Some(before) = before_id {
            let mut stmt = conn.prepare(
                "SELECT id, started_at, finished_at, trigger, regime,
                        env_warm_ms, env_speed_mbps, eff_min_speed_mbps, eff_target_mbps,
                        sampled_count, tcp_passed, coarse_passed, refine_total, refine_passed,
                        assigned_ip, assigned_colo, assigned_warm_ms, assigned_cold_ms, assigned_mbps,
                        switched, switch_reason, dns_ok
                 FROM runs WHERE id < ?1 ORDER BY id DESC LIMIT ?2",
            )?;
            for row in stmt.query_map(params![before, limit], map_row)? {
                out.push(row?);
            }
        } else {
            let mut stmt = conn.prepare(
                "SELECT id, started_at, finished_at, trigger, regime,
                        env_warm_ms, env_speed_mbps, eff_min_speed_mbps, eff_target_mbps,
                        sampled_count, tcp_passed, coarse_passed, refine_total, refine_passed,
                        assigned_ip, assigned_colo, assigned_warm_ms, assigned_cold_ms, assigned_mbps,
                        switched, switch_reason, dns_ok
                 FROM runs ORDER BY id DESC LIMIT ?1",
            )?;
            for row in stmt.query_map(params![limit], map_row)? {
                out.push(row?);
            }
        }
        Ok(out)
    }

    pub fn get_run_with_candidates(
        &self,
        run_id: i64,
    ) -> Result<Option<(RunRecord, Vec<RunCandidateRecord>)>> {
        let conn = self.lock();
        let run = conn
            .query_row(
                "SELECT id, started_at, finished_at, trigger, regime,
                        env_warm_ms, env_speed_mbps, eff_min_speed_mbps, eff_target_mbps,
                        sampled_count, tcp_passed, coarse_passed, refine_total, refine_passed,
                        assigned_ip, assigned_colo, assigned_warm_ms, assigned_cold_ms, assigned_mbps,
                        switched, switch_reason, dns_ok
                 FROM runs WHERE id = ?1",
                [run_id],
                |r| {
                    Ok(RunRecord {
                        id: r.get(0)?,
                        started_at: r.get(1)?,
                        finished_at: r.get(2)?,
                        trigger: r.get(3)?,
                        regime: r.get(4)?,
                        env_warm_ms: r.get(5)?,
                        env_speed_mbps: r.get(6)?,
                        eff_min_speed_mbps: r.get(7)?,
                        eff_target_mbps: r.get(8)?,
                        sampled_count: r.get::<_, i64>(9)?.max(0) as usize,
                        tcp_passed: r.get::<_, i64>(10)?.max(0) as usize,
                        coarse_passed: r.get::<_, i64>(11)?.max(0) as usize,
                        refine_total: r.get::<_, i64>(12)?.max(0) as usize,
                        refine_passed: r.get::<_, i64>(13)?.max(0) as usize,
                        assigned_ip: r.get(14)?,
                        assigned_colo: r.get(15)?,
                        assigned_warm_ms: r.get(16)?,
                        assigned_cold_ms: r.get(17)?,
                        assigned_mbps: r.get(18)?,
                        switched: r.get::<_, i64>(19)? != 0,
                        switch_reason: r.get(20)?,
                        dns_ok: r.get::<_, i64>(21)? != 0,
                    })
                },
            )
            .optional()?;

        let Some(run) = run else {
            return Ok(None);
        };

        let mut stmt = conn.prepare(
            "SELECT id, run_id, ip, source, colo, http_ok, http_total,
                    tcp_ms, tls_ms, cold_ms, warm_ms, warm_cv, mbps,
                    raw_score, final_score, passed, reject_note
             FROM run_candidates WHERE run_id = ?1 ORDER BY id ASC",
        )?;
        let mut cands = Vec::new();
        let rows = stmt.query_map([run_id], |r| {
            Ok(RunCandidateRecord {
                id: r.get(0)?,
                run_id: r.get(1)?,
                ip: r.get(2)?,
                source: r.get(3)?,
                colo: r.get(4)?,
                http_ok: r.get::<_, i64>(5)?.max(0) as usize,
                http_total: r.get::<_, i64>(6)?.max(0) as usize,
                tcp_ms: r.get(7)?,
                tls_ms: r.get(8)?,
                cold_ms: r.get(9)?,
                warm_ms: r.get(10)?,
                warm_cv: r.get(11)?,
                mbps: r.get(12)?,
                raw_score: r.get(13)?,
                final_score: r.get(14)?,
                passed: r.get::<_, i64>(15)? != 0,
                reject_note: r.get(16)?,
            })
        })?;
        for row in rows {
            cands.push(row?);
        }

        Ok(Some((run, cands)))
    }

    // ── Metrics Series ───────────────────────────────────────────────────────

    pub fn insert_metric(&self, point: &MetricPoint) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO metrics_series (ts, source, ip, colo, regime, tcp_ms, tls_ms, cold_ms, warm_ms, mbps, ok)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                point.ts,
                point.source,
                point.ip,
                point.colo,
                point.regime,
                point.tcp_ms,
                point.tls_ms,
                point.cold_ms,
                point.warm_ms,
                point.mbps,
                if point.ok { 1_i64 } else { 0_i64 },
            ],
        )?;
        Ok(())
    }

    pub fn query_metrics(&self, since_ts: i64, until_ts: i64) -> Result<Vec<MetricPoint>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT ts, source, ip, colo, regime, tcp_ms, tls_ms, cold_ms, warm_ms, mbps, ok
             FROM metrics_series
             WHERE ts >= ?1 AND ts <= ?2
             ORDER BY ts ASC",
        )?;
        let mut out = Vec::new();
        let rows = stmt.query_map(params![since_ts, until_ts], |r| {
            Ok(MetricPoint {
                ts: r.get(0)?,
                source: r.get(1)?,
                ip: r.get(2)?,
                colo: r.get(3)?,
                regime: r.get(4)?,
                tcp_ms: r.get(5)?,
                tls_ms: r.get(6)?,
                cold_ms: r.get(7)?,
                warm_ms: r.get(8)?,
                mbps: r.get(9)?,
                ok: r.get::<_, i64>(10)? != 0,
            })
        })?;
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    // ── Seed Pool ────────────────────────────────────────────────────────────

    pub fn load_seeds(&self) -> Result<Vec<SeedRow>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT ip, colo, score, warm_ms, mbps, consec_failures, last_seen
             FROM seed_pool ORDER BY score ASC",
        )?;
        let mut out = Vec::new();
        let rows = stmt.query_map([], |r| {
            Ok(SeedRow {
                ip: r.get(0)?,
                colo: r.get(1)?,
                score: r.get(2)?,
                warm_ms: r.get(3)?,
                mbps: r.get(4)?,
                consec_failures: r.get::<_, i64>(5)?.max(0) as u32,
                last_seen: r.get(6)?,
            })
        })?;
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn replace_seeds(&self, seeds: &[SeedRow]) -> Result<()> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM seed_pool", [])?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO seed_pool (ip, colo, score, warm_ms, mbps, consec_failures, last_seen)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )?;
            for s in seeds {
                stmt.execute(params![
                    s.ip,
                    s.colo,
                    s.score,
                    s.warm_ms,
                    s.mbps,
                    s.consec_failures as i64,
                    s.last_seen,
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    // ── Subnet Scores ────────────────────────────────────────────────────────

    pub fn load_subnet_scores(&self) -> Result<Vec<SubnetScoreRow>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT subnet, colo, http_score, best_score, hits, failures, tcp_score, tcp_samples, last_seen
             FROM subnet_scores",
        )?;
        let mut out = Vec::new();
        let rows = stmt.query_map([], |r| {
            let colo = r
                .get::<_, Option<String>>(1)?
                .map(|s| s.trim().to_ascii_uppercase())
                .filter(|s| !s.is_empty());
            Ok(SubnetScoreRow {
                subnet: r.get(0)?,
                colo,
                http_score: r.get(2)?,
                best_score: r.get(3)?,
                hits: r.get::<_, i64>(4)?.max(0) as u32,
                failures: r.get::<_, i64>(5)?.max(0) as u32,
                tcp_score: r.get(6)?,
                tcp_samples: r.get::<_, i64>(7)?.max(0) as u32,
                last_seen: r.get(8)?,
            })
        })?;
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn upsert_subnet_scores(&self, rows: &[SubnetScoreRow]) -> Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO subnet_scores (subnet, colo, http_score, best_score, hits, failures, tcp_score, tcp_samples, last_seen)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT(subnet) DO UPDATE SET
                    colo        = COALESCE(NULLIF(TRIM(excluded.colo), ''), subnet_scores.colo),
                    http_score  = excluded.http_score,
                    best_score  = excluded.best_score,
                    hits        = excluded.hits,
                    failures    = excluded.failures,
                    tcp_score   = excluded.tcp_score,
                    tcp_samples = excluded.tcp_samples,
                    last_seen   = excluded.last_seen",
            )?;
            for r in rows {
                let norm_colo = r
                    .colo
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_ascii_uppercase);
                stmt.execute(params![
                    r.subnet,
                    norm_colo,
                    r.http_score,
                    r.best_score,
                    r.hits as i64,
                    r.failures as i64,
                    r.tcp_score,
                    r.tcp_samples as i64,
                    r.last_seen,
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    // ── Events ───────────────────────────────────────────────────────────────

    pub fn insert_event(&self, event: &NewEventRecord) -> Result<i64> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO events (ts, category, level, ip, target_ip, metric_ms, threshold, message)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                event.ts,
                event.category,
                event.level,
                event.ip,
                event.target_ip,
                event.metric_ms,
                event.threshold,
                event.message,
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    pub fn list_events(&self, category: Option<&str>, limit: usize) -> Result<Vec<EventRecord>> {
        let conn = self.lock();
        let limit = limit.clamp(1, 500) as i64;
        let map_row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<EventRecord> {
            Ok(EventRecord {
                id: r.get(0)?,
                ts: r.get(1)?,
                category: r.get(2)?,
                level: r.get(3)?,
                ip: r.get(4)?,
                target_ip: r.get(5)?,
                metric_ms: r.get(6)?,
                threshold: r.get(7)?,
                message: r.get(8)?,
            })
        };

        let mut out = Vec::new();
        if let Some(cat) = category.filter(|s| !s.trim().is_empty()) {
            let mut stmt = conn.prepare(
                "SELECT id, ts, category, level, ip, target_ip, metric_ms, threshold, message
                 FROM events WHERE category = ?1 ORDER BY ts DESC, id DESC LIMIT ?2",
            )?;
            for row in stmt.query_map(params![cat, limit], map_row)? {
                out.push(row?);
            }
        } else {
            let mut stmt = conn.prepare(
                "SELECT id, ts, category, level, ip, target_ip, metric_ms, threshold, message
                 FROM events ORDER BY ts DESC, id DESC LIMIT ?1",
            )?;
            for row in stmt.query_map(params![limit], map_row)? {
                out.push(row?);
            }
        }
        Ok(out)
    }

    // ── DNS Propagations ─────────────────────────────────────────────────────

    pub fn insert_dns_propagation(&self, rec: &NewDnsPropagationRecord) -> Result<i64> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO dns_propagations (ts, provider, domain, target_ip, ttl, delay_ms, status)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                rec.ts,
                rec.provider,
                rec.domain,
                rec.target_ip,
                rec.ttl as i64,
                rec.delay_ms,
                rec.status,
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    pub fn list_dns_propagations(&self, limit: usize) -> Result<Vec<DnsPropagationRecord>> {
        let conn = self.lock();
        let limit = limit.clamp(1, 500) as i64;
        let mut stmt = conn.prepare(
            "SELECT id, ts, provider, domain, target_ip, ttl, delay_ms, status
             FROM dns_propagations ORDER BY ts DESC, id DESC LIMIT ?1",
        )?;
        let mut out = Vec::new();
        let rows = stmt.query_map([limit], |r| {
            Ok(DnsPropagationRecord {
                id: r.get(0)?,
                ts: r.get(1)?,
                provider: r.get(2)?,
                domain: r.get(3)?,
                target_ip: r.get(4)?,
                ttl: r.get::<_, i64>(5)?.max(0) as u32,
                delay_ms: r.get(6)?,
                status: r.get(7)?,
            })
        })?;
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    // ── Retention Cleanup ────────────────────────────────────────────────────

    pub fn prune_expired(&self, now_ts: i64) -> Result<PruneStats> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;

        let cand_cutoff = now_ts - RETENTION_RUN_CANDIDATES_DAYS * SECS_PER_DAY;
        let run_cutoff = now_ts - RETENTION_RUNS_DAYS * SECS_PER_DAY;
        let metrics_cutoff = now_ts - RETENTION_METRICS_DAYS * SECS_PER_DAY;
        let events_cutoff = now_ts - RETENTION_EVENTS_DAYS * SECS_PER_DAY;
        let prop_cutoff = now_ts - RETENTION_DNS_PROP_DAYS * SECS_PER_DAY;

        let run_candidates_deleted = tx.execute(
            "DELETE FROM run_candidates WHERE run_id IN (SELECT id FROM runs WHERE finished_at < ?1)",
            [cand_cutoff],
        )?;
        let runs_deleted = tx.execute("DELETE FROM runs WHERE finished_at < ?1", [run_cutoff])?;
        let metrics_deleted =
            tx.execute("DELETE FROM metrics_series WHERE ts < ?1", [metrics_cutoff])?;
        let events_deleted = tx.execute("DELETE FROM events WHERE ts < ?1", [events_cutoff])?;
        let dns_propagations_deleted = tx.execute(
            "DELETE FROM dns_propagations WHERE ts < ?1",
            [prop_cutoff],
        )?;

        tx.commit()?;
        Ok(PruneStats {
            run_candidates_deleted,
            runs_deleted,
            metrics_deleted,
            events_deleted,
            dns_propagations_deleted,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn wal_mode_and_rw_verification_on_file_db() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("nested").join("cf-smart-dns.db");
        let db = Database::open(&db_path).unwrap();

        assert_eq!(db.journal_mode().unwrap().to_lowercase(), "wal");
        db.verify_rw().unwrap();

        // Singleton runtime_state seeded automatically
        let state = db.get_runtime_state().unwrap();
        assert_eq!(state.regime, "normal");
        assert_eq!(state.env_warm_ms, 110.0);
        assert_eq!(state.env_speed_mbps, 12.0);
    }

    #[test]
    fn crud_roundtrip_and_retention_pruning() {
        let db = Database::open_in_memory().unwrap();
        let now = 1_800_000_000_i64;

        // Settings
        db.set_settings_batch(
            &[
                ("DNS_TTL".into(), "60".into()),
                ("MIN_SPEED_MBPS".into(), "4.0".into()),
            ],
            now,
        )
        .unwrap();
        let settings = db.get_all_settings().unwrap();
        assert_eq!(settings.get("DNS_TTL").map(String::as_str), Some("60"));

        // Runtime state update
        let mut st = db.get_runtime_state().unwrap();
        st.current_ip = Some("104.16.1.1".into());
        st.current_colo = Some("HKG".into());
        st.regime = "degraded".into();
        st.env_warm_ms = 185.0;
        db.save_runtime_state(&st).unwrap();
        assert_eq!(db.get_runtime_state().unwrap(), st);

        // Insert 2 runs: one 20 days old (candidates pruned, run kept), one 100 days old (all pruned), one fresh
        let make_run = |finished_at: i64| NewRunRecord {
            started_at: finished_at - 120,
            finished_at,
            trigger: "scheduled".into(),
            regime: "normal".into(),
            env_warm_ms: Some(105.0),
            env_speed_mbps: Some(14.5),
            eff_min_speed_mbps: Some(4.0),
            eff_target_mbps: Some(10.0),
            sampled_count: 400,
            tcp_passed: 320,
            coarse_passed: 45,
            refine_total: 13,
            refine_passed: 11,
            assigned_ip: Some("104.16.1.1".into()),
            assigned_colo: Some("HKG".into()),
            assigned_warm_ms: Some(98.5),
            assigned_cold_ms: Some(410.0),
            assigned_mbps: Some(18.2),
            switched: true,
            switch_reason: Some("test".into()),
            dns_ok: true,
        };
        let cand = NewRunCandidateRecord {
            ip: "104.16.1.1".into(),
            source: "seed".into(),
            colo: Some("HKG".into()),
            http_ok: 5,
            http_total: 5,
            tcp_ms: Some(42.0),
            tls_ms: Some(110.0),
            cold_ms: Some(410.0),
            warm_ms: Some(98.5),
            warm_cv: Some(0.05),
            mbps: Some(18.2),
            raw_score: Some(103.4),
            final_score: Some(103.4),
            passed: true,
            reject_note: None,
        };

        let old_100d = db
            .insert_run_with_candidates(&make_run(now - 100 * SECS_PER_DAY), std::slice::from_ref(&cand))
            .unwrap();
        let mid_20d = db
            .insert_run_with_candidates(&make_run(now - 20 * SECS_PER_DAY), std::slice::from_ref(&cand))
            .unwrap();
        let fresh = db
            .insert_run_with_candidates(&make_run(now - 3600), std::slice::from_ref(&cand))
            .unwrap();

        // Metrics, events, dns_propagations (expired + fresh)
        for ts in [now - 40 * SECS_PER_DAY, now - 60] {
            db.insert_metric(&MetricPoint {
                ts,
                source: "selection".into(),
                ip: "104.16.1.1".into(),
                colo: Some("HKG".into()),
                regime: "normal".into(),
                tcp_ms: Some(40.0),
                tls_ms: Some(100.0),
                cold_ms: Some(390.0),
                warm_ms: 95.0,
                mbps: Some(15.0),
                ok: true,
            })
            .unwrap();
            db.insert_event(&NewEventRecord {
                ts,
                category: "regime".into(),
                level: "info".into(),
                ip: Some("104.16.1.1".into()),
                target_ip: None,
                metric_ms: Some(95.0),
                threshold: Some(150.0),
                message: "regime check".into(),
            })
            .unwrap();
            db.insert_dns_propagation(&NewDnsPropagationRecord {
                ts,
                provider: "Cloudflare".into(),
                domain: "example.com".into(),
                target_ip: "104.16.1.1".into(),
                ttl: 60,
                delay_ms: Some(12000),
                status: "success".into(),
            })
            .unwrap();
        }

        // Seeds & Subnets
        db.replace_seeds(&[SeedRow {
            ip: "104.16.1.1".into(),
            colo: Some("HKG".into()),
            score: 103.4,
            warm_ms: 98.5,
            mbps: Some(18.2),
            consec_failures: 0,
            last_seen: now,
        }])
        .unwrap();
        assert_eq!(db.load_seeds().unwrap().len(), 1);

        db.upsert_subnet_scores(&[SubnetScoreRow {
            subnet: "104.16.1.0/24".into(),
            colo: Some("HKG".into()),
            http_score: 200.0,
            best_score: 200.0,
            hits: 3,
            failures: 0,
            tcp_score: 280.0,
            tcp_samples: 5,
            last_seen: now,
        }])
        .unwrap();
        assert_eq!(db.load_subnet_scores().unwrap().len(), 1);
        assert_eq!(
            db.load_subnet_scores().unwrap()[0].colo.as_deref(),
            Some("HKG")
        );

        // Pure-TCP upsert with colo=None MUST preserve existing learned colo via COALESCE
        db.upsert_subnet_scores(&[SubnetScoreRow {
            subnet: "104.16.1.0/24".into(),
            colo: None,
            http_score: 200.0,
            best_score: 200.0,
            hits: 3,
            failures: 0,
            tcp_score: 265.0,
            tcp_samples: 6,
            last_seen: now + 60,
        }])
        .unwrap();
        assert_eq!(
            db.load_subnet_scores().unwrap()[0].colo.as_deref(),
            Some("HKG")
        );

        // Prune expired
        let pruned = db.prune_expired(now).unwrap();
        assert_eq!(pruned.run_candidates_deleted, 2); // 100d + 20d
        assert_eq!(pruned.runs_deleted, 1); // 100d only
        assert_eq!(pruned.metrics_deleted, 1);
        assert_eq!(pruned.events_deleted, 1);
        assert_eq!(pruned.dns_propagations_deleted, 1);

        assert!(db.get_run_with_candidates(old_100d).unwrap().is_none());
        let (mid_run, mid_cands) = db.get_run_with_candidates(mid_20d).unwrap().unwrap();
        assert_eq!(mid_run.id, mid_20d);
        assert!(mid_cands.is_empty());
        let (fresh_run, fresh_cands) = db.get_run_with_candidates(fresh).unwrap().unwrap();
        assert_eq!(fresh_run.id, fresh);
        assert_eq!(fresh_cands.len(), 1);
        assert_eq!(db.list_runs(10, None).unwrap().len(), 2);
        assert_eq!(db.query_metrics(0, now).unwrap().len(), 1);
        assert_eq!(db.list_events(Some("regime"), 10).unwrap().len(), 1);
        assert_eq!(db.list_dns_propagations(10).unwrap().len(), 1);
    }

    #[test]
    fn migrates_v1_database_to_v2_and_backfills_most_frequent_subnet_colo() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("legacy_v1.db");

        // Build a true Schema v1 SQLite database (no `colo` column in `subnet_scores`, user_version = 1)
        {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            conn.execute_batch(
                r#"
                CREATE TABLE runtime_state (
                    id              INTEGER PRIMARY KEY CHECK (id = 1),
                    current_ip      TEXT,
                    current_colo    TEXT,
                    current_score   REAL NOT NULL DEFAULT 0,
                    current_warm_ms REAL NOT NULL DEFAULT 0,
                    current_cold_ms REAL NOT NULL DEFAULT 0,
                    current_mbps    REAL,
                    last_switch_at  INTEGER,
                    consec_failures INTEGER NOT NULL DEFAULT 0,
                    regime          TEXT NOT NULL DEFAULT 'normal',
                    env_warm_ms     REAL NOT NULL DEFAULT 110,
                    env_speed_mbps  REAL NOT NULL DEFAULT 12,
                    regime_since    INTEGER NOT NULL
                );
                INSERT INTO runtime_state (id, regime, env_warm_ms, env_speed_mbps, regime_since)
                VALUES (1, 'normal', 110.0, 12.0, 1700000000);

                CREATE TABLE runs (
                    id                 INTEGER PRIMARY KEY AUTOINCREMENT,
                    started_at         INTEGER NOT NULL,
                    finished_at        INTEGER NOT NULL,
                    trigger            TEXT NOT NULL,
                    regime             TEXT NOT NULL,
                    sampled_count      INTEGER NOT NULL,
                    tcp_passed         INTEGER NOT NULL,
                    coarse_passed      INTEGER NOT NULL,
                    refine_total       INTEGER NOT NULL,
                    refine_passed      INTEGER NOT NULL,
                    switched           INTEGER NOT NULL DEFAULT 0,
                    dns_ok             INTEGER NOT NULL DEFAULT 1
                );
                INSERT INTO runs (started_at, finished_at, trigger, regime, sampled_count, tcp_passed, coarse_passed, refine_total, refine_passed)
                VALUES (1700000000, 1700000060, 'scheduled', 'normal', 1000, 800, 60, 12, 10);

                CREATE TABLE run_candidates (
                    id          INTEGER PRIMARY KEY AUTOINCREMENT,
                    run_id      INTEGER NOT NULL,
                    ip          TEXT NOT NULL,
                    source      TEXT NOT NULL,
                    colo        TEXT,
                    http_ok     INTEGER NOT NULL,
                    http_total  INTEGER NOT NULL,
                    passed      INTEGER NOT NULL
                );
                -- 172.64.53.0/24: NRT x3 vs SIN x1 -> NRT must win!
                INSERT INTO run_candidates (run_id, ip, source, colo, http_ok, http_total, passed) VALUES
                    (1, '172.64.53.10', 'coarse', 'NRT', 5, 5, 1),
                    (1, '172.64.53.21', 'coarse', 'SIN', 5, 5, 1),
                    (1, '172.64.53.35', 'seed',   'nrt', 5, 5, 1),
                    (1, '172.64.53.88', 'coarse', 'NRT', 5, 5, 1),
                    (1, '172.64.53.99', 'coarse', '',    0, 5, 0),
                    (1, '172.64.53.77', 'coarse', NULL,  0, 5, 0);
                -- 104.16.2.0/24: tie 2 vs 2 (SIN earlier, HKG most recent) -> HKG wins tie!
                INSERT INTO run_candidates (run_id, ip, source, colo, http_ok, http_total, passed) VALUES
                    (1, '104.16.2.10', 'coarse', 'SIN', 5, 5, 1),
                    (1, '104.16.2.11', 'coarse', 'SIN', 5, 5, 1),
                    (1, '104.16.2.20', 'coarse', 'HKG', 5, 5, 1),
                    (1, '104.16.2.21', 'coarse', 'HKG', 5, 5, 1);

                CREATE TABLE subnet_scores (
                    subnet      TEXT PRIMARY KEY,
                    http_score  REAL NOT NULL DEFAULT 0,
                    best_score  REAL NOT NULL DEFAULT 0,
                    hits        INTEGER NOT NULL DEFAULT 0,
                    failures    INTEGER NOT NULL DEFAULT 0,
                    tcp_score   REAL NOT NULL DEFAULT 500,
                    tcp_samples INTEGER NOT NULL DEFAULT 0,
                    last_seen   INTEGER NOT NULL
                );
                INSERT INTO subnet_scores (subnet, http_score, best_score, hits, failures, tcp_score, tcp_samples, last_seen) VALUES
                    ('172.64.53.0/24', 195.0, 185.0, 8, 0, 250.0, 12, 1700000060),
                    ('104.16.2.0/24',  230.0, 210.0, 4, 0, 290.0, 8,  1700000060),
                    ('104.19.99.0/24', 0.0,   0.0,   0, 0, 620.0, 3,  1700000060);
                "#,
            )
            .unwrap();
            conn.pragma_update(None, "user_version", 1_i32).unwrap();
        }

        // Open with Database::open -> triggers automatic v1 -> v2 smooth migration & backfill
        let db = Database::open(&db_path).unwrap();
        {
            let conn = db.lock();
            let ver: i32 = conn
                .pragma_query_value(None, "user_version", |r| r.get(0))
                .unwrap();
            assert_eq!(ver, crate::db::schema::SCHEMA_VERSION);
        }

        let rows = db.load_subnet_scores().unwrap();
        let by_sub: HashMap<String, SubnetScoreRow> =
            rows.into_iter().map(|r| (r.subnet.clone(), r)).collect();

        assert_eq!(by_sub["172.64.53.0/24"].colo.as_deref(), Some("NRT"));
        assert_eq!(by_sub["104.16.2.0/24"].colo.as_deref(), Some("HKG"));
        assert_eq!(by_sub["104.19.99.0/24"].colo, None);
    }
}
