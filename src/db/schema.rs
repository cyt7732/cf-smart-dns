use std::collections::HashMap;
use std::net::IpAddr;

use rusqlite::{Connection, params};

use crate::strategy::subnet::subnet_key;

pub const SCHEMA_VERSION: i32 = 2;

const SCHEMA_SQL: &str = r#"
-- 1. 运行配置（环境变量作初值，Web 修改落库热生效；敏感字段掩码输出）
CREATE TABLE IF NOT EXISTS settings (
    key         TEXT PRIMARY KEY,
    value       TEXT NOT NULL,
    updated_at  INTEGER NOT NULL
);

-- 2. 当前全局状态（单例行 id=1：当前在用 IP、评分、环境态、大盘 EMA 水位）
CREATE TABLE IF NOT EXISTS runtime_state (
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

-- 3. 优选轮次汇总（默认保留 90 天）
CREATE TABLE IF NOT EXISTS runs (
    id                 INTEGER PRIMARY KEY AUTOINCREMENT,
    started_at         INTEGER NOT NULL,
    finished_at        INTEGER NOT NULL,
    trigger            TEXT NOT NULL,
    regime             TEXT NOT NULL,
    env_warm_ms        REAL,
    env_speed_mbps     REAL,
    eff_min_speed_mbps REAL,
    eff_target_mbps    REAL,
    sampled_count      INTEGER NOT NULL,
    tcp_passed         INTEGER NOT NULL,
    coarse_passed      INTEGER NOT NULL,
    refine_total       INTEGER NOT NULL,
    refine_passed      INTEGER NOT NULL,
    assigned_ip        TEXT,
    assigned_colo      TEXT,
    assigned_warm_ms   REAL,
    assigned_cold_ms   REAL,
    assigned_mbps      REAL,
    switched           INTEGER NOT NULL DEFAULT 0,
    switch_reason      TEXT,
    dns_ok             INTEGER NOT NULL DEFAULT 1
);

-- 4. 每轮候选明细（默认保留 14 天，按 run_id 级联删除）
CREATE TABLE IF NOT EXISTS run_candidates (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    run_id      INTEGER NOT NULL REFERENCES runs(id) ON DELETE CASCADE,
    ip          TEXT NOT NULL,
    source      TEXT NOT NULL,
    colo        TEXT,
    http_ok     INTEGER NOT NULL,
    http_total  INTEGER NOT NULL,
    tcp_ms      REAL,
    tls_ms      REAL,
    cold_ms     REAL,
    warm_ms     REAL,
    warm_cv     REAL,
    mbps        REAL,
    raw_score   REAL,
    final_score REAL,
    passed      INTEGER NOT NULL,
    reject_note TEXT
);
CREATE INDEX IF NOT EXISTS idx_run_candidates_run_id ON run_candidates(run_id);

-- 5. 延迟与吞吐采样序列（供 24h / 7d / 30d 趋势图，默认保留 30 天）
CREATE TABLE IF NOT EXISTS metrics_series (
    ts          INTEGER NOT NULL,
    source      TEXT NOT NULL,
    ip          TEXT NOT NULL,
    colo        TEXT,
    regime      TEXT NOT NULL,
    tcp_ms      REAL,
    tls_ms      REAL,
    cold_ms     REAL,
    warm_ms     REAL NOT NULL,
    mbps        REAL,
    ok          INTEGER NOT NULL DEFAULT 1
);
CREATE INDEX IF NOT EXISTS idx_metrics_ts ON metrics_series(ts);

-- 6. 种子 IP 库（Top 10）
CREATE TABLE IF NOT EXISTS seed_pool (
    ip              TEXT PRIMARY KEY,
    colo            TEXT,
    score           REAL NOT NULL,
    warm_ms         REAL NOT NULL,
    mbps            REAL,
    consec_failures INTEGER NOT NULL DEFAULT 0,
    last_seen       INTEGER NOT NULL
);

-- 7. /24 网段分数表（~5956 条，采用相对分 + 机房记忆）
CREATE TABLE IF NOT EXISTS subnet_scores (
    subnet      TEXT PRIMARY KEY,
    colo        TEXT,
    http_score  REAL NOT NULL DEFAULT 0,
    best_score  REAL NOT NULL DEFAULT 0,
    hits        INTEGER NOT NULL DEFAULT 0,
    failures    INTEGER NOT NULL DEFAULT 0,
    tcp_score   REAL NOT NULL DEFAULT 500,
    tcp_samples INTEGER NOT NULL DEFAULT 0,
    last_seen   INTEGER NOT NULL
);

-- 8. 统一事件流（环境态切换、黄牌、解除、快切、灾备、告警，保留 30 天）
CREATE TABLE IF NOT EXISTS events (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    ts         INTEGER NOT NULL,
    category   TEXT NOT NULL,
    level      TEXT NOT NULL,
    ip         TEXT,
    target_ip  TEXT,
    metric_ms  REAL,
    threshold  REAL,
    message    TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_events_ts ON events(ts DESC);

-- 9. DNS 传播延迟记录（保留 30 天）
CREATE TABLE IF NOT EXISTS dns_propagations (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    ts          INTEGER NOT NULL,
    provider    TEXT NOT NULL,
    domain      TEXT NOT NULL,
    target_ip   TEXT NOT NULL,
    ttl         INTEGER NOT NULL,
    delay_ms    INTEGER,
    status      TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_dns_prop_ts ON dns_propagations(ts DESC);
"#;

pub fn init_schema(conn: &Connection, now_ts: i64) -> rusqlite::Result<()> {
    let prev_version: i32 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;

    conn.execute_batch(SCHEMA_SQL)?;
    conn.execute(
        "INSERT OR IGNORE INTO runtime_state (id, regime, env_warm_ms, env_speed_mbps, regime_since)
         VALUES (1, 'normal', 110.0, 12.0, ?1)",
        [now_ts],
    )?;

    let has_colo = table_has_column(conn, "subnet_scores", "colo")?;
    if !has_colo || prev_version < SCHEMA_VERSION {
        migrate_to_v2(conn, has_colo)?;
    }

    if prev_version != SCHEMA_VERSION {
        conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    }
    Ok(())
}

fn table_has_column(conn: &Connection, table: &str, col_name: &str) -> rusqlite::Result<bool> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
    for row in rows {
        if row?.eq_ignore_ascii_case(col_name) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Smooth v1 -> v2 migration:
/// 1) Adds `colo TEXT` column to `subnet_scores` if missing.
/// 2) Backfills `subnet_scores.colo` from historical `run_candidates` by selecting the most
///    frequent non-empty `colo` per `/24` subnet (ties broken by most recent candidate `id`).
fn migrate_to_v2(conn: &Connection, has_colo: bool) -> rusqlite::Result<()> {
    conn.execute_batch("SAVEPOINT migrate_v2;")?;
    let res = (|| -> rusqlite::Result<()> {
        if !has_colo {
            conn.execute_batch("ALTER TABLE subnet_scores ADD COLUMN colo TEXT;")?;
        }

        // Group non-empty candidate colos by /24 subnet: subnet -> (colo -> (count, max_id))
        let mut freq_by_subnet: HashMap<String, HashMap<String, (usize, i64)>> = HashMap::new();
        {
            let mut stmt = conn.prepare(
                "SELECT id, ip, colo FROM run_candidates
                 WHERE colo IS NOT NULL AND TRIM(colo) != ''
                 ORDER BY id ASC",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?;
            for row in rows {
                let (id, ip_str, colo_raw) = row?;
                let colo_norm = colo_raw.trim().to_ascii_uppercase();
                if colo_norm.is_empty() {
                    continue;
                }
                let Ok(ip) = ip_str.trim().parse::<IpAddr>() else {
                    continue;
                };
                let sub = subnet_key(ip);
                let entry = freq_by_subnet
                    .entry(sub)
                    .or_default()
                    .entry(colo_norm)
                    .or_insert((0, id));
                entry.0 += 1;
                entry.1 = id;
            }
        }

        if !freq_by_subnet.is_empty() {
            let mut update_stmt = conn.prepare(
                "UPDATE subnet_scores
                 SET colo = ?1
                 WHERE subnet = ?2 AND (colo IS NULL OR TRIM(colo) = '')",
            )?;
            for (subnet, colo_counts) in freq_by_subnet {
                if let Some((best_colo, _)) = colo_counts
                    .into_iter()
                    .max_by(|(ca, (cnt_a, id_a)), (cb, (cnt_b, id_b))| {
                        cnt_a
                            .cmp(cnt_b)
                            .then_with(|| id_a.cmp(id_b))
                            .then_with(|| cb.cmp(ca))
                    })
                {
                    update_stmt.execute(params![best_colo, subnet])?;
                }
            }
        }
        Ok(())
    })();

    match res {
        Ok(()) => {
            conn.execute_batch("RELEASE SAVEPOINT migrate_v2;")?;
            Ok(())
        }
        Err(e) => {
            let _ = conn.execute_batch(
                "ROLLBACK TO SAVEPOINT migrate_v2; RELEASE SAVEPOINT migrate_v2;",
            );
            Err(e)
        }
    }
}
