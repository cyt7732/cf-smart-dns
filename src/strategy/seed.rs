use std::net::IpAddr;

use serde::{Deserialize, Serialize};

use crate::db::SeedRow;

pub const SEED_POOL_CAPACITY: usize = 10;
pub const SEED_HARD_FAILURE_EVICT: u32 = 2;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SeedEntry {
    pub ip: IpAddr,
    pub colo: Option<String>,
    pub score: f64,
    pub warm_ms: f64,
    pub mbps: Option<f64>,
    pub consec_failures: u32,
    pub last_seen: i64,
}

impl SeedEntry {
    pub fn to_row(&self) -> SeedRow {
        SeedRow {
            ip: self.ip.to_string(),
            colo: self.colo.clone(),
            score: self.score,
            warm_ms: self.warm_ms,
            mbps: self.mbps,
            consec_failures: self.consec_failures,
            last_seen: self.last_seen,
        }
    }

    pub fn from_row(row: &SeedRow) -> Option<Self> {
        let ip = row.ip.parse::<IpAddr>().ok()?;
        Some(Self {
            ip,
            colo: row.colo.clone(),
            score: row.score,
            warm_ms: row.warm_ms,
            mbps: row.mbps,
            consec_failures: row.consec_failures,
            last_seen: row.last_seen,
        })
    }
}

/// Top-10 historical best IP seed pool (Spec §3.4 & §5).
/// Capacity 10, evicted only by worst score or >=2 consecutive HTTP hard failures.
#[derive(Debug, Clone, Default)]
pub struct SeedPool {
    entries: Vec<SeedEntry>,
}

impl SeedPool {
    pub fn from_rows(rows: &[SeedRow]) -> Self {
        let mut entries: Vec<SeedEntry> = rows.iter().filter_map(SeedEntry::from_row).collect();
        entries.sort_by(|a, b| a.score.total_cmp(&b.score));
        entries.truncate(SEED_POOL_CAPACITY);
        Self { entries }
    }

    pub fn to_rows(&self) -> Vec<SeedRow> {
        self.entries.iter().map(SeedEntry::to_row).collect()
    }

    pub fn entries(&self) -> &[SeedEntry] {
        &self.entries
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn contains(&self, ip: IpAddr) -> bool {
        self.entries.iter().any(|e| e.ip == ip)
    }

    /// Upsert a verified candidate with its fresh score, sorting ascending and capping at 10.
    pub fn add_or_update(
        &mut self,
        ip: IpAddr,
        colo: Option<String>,
        score: f64,
        warm_ms: f64,
        mbps: Option<f64>,
        now_ts: i64,
    ) {
        if let Some(existing) = self.entries.iter_mut().find(|e| e.ip == ip) {
            existing.colo = colo.or_else(|| existing.colo.clone());
            existing.score = score;
            existing.warm_ms = warm_ms;
            if mbps.is_some() {
                existing.mbps = mbps;
            }
            existing.consec_failures = 0;
            existing.last_seen = now_ts;
        } else {
            self.entries.push(SeedEntry {
                ip,
                colo,
                score,
                warm_ms,
                mbps,
                consec_failures: 0,
                last_seen: now_ts,
            });
        }

        self.entries.sort_by(|a, b| a.score.total_cmp(&b.score));
        self.entries.truncate(SEED_POOL_CAPACITY);
    }

    /// Select seeds for serial refinement (default `count = 4`):
    /// Top `count - 1` by score + 1 stalest (`last_seen` oldest) from the remainder.
    pub fn select_for_refine(&self, count: usize) -> Vec<IpAddr> {
        if count == 0 || self.entries.is_empty() {
            return Vec::new();
        }
        if self.entries.len() <= count {
            return self.entries.iter().map(|e| e.ip).collect();
        }

        let top_n = count.saturating_sub(1).max(1);
        let mut selected: Vec<IpAddr> = self.entries[..top_n].iter().map(|e| e.ip).collect();

        if let Some(stalest) = self.entries[top_n..]
            .iter()
            .min_by_key(|e| e.last_seen)
        {
            selected.push(stalest.ip);
        }

        selected
    }

    /// Select up to `count` (default 5) seeds for health quick-switch small-cohort probe.
    /// Excludes `exclude_ip`, prioritizes fewest `consec_failures`, then best `score`.
    pub fn candidates_for_quick_switch(
        &self,
        exclude_ip: Option<IpAddr>,
        count: usize,
    ) -> Vec<SeedEntry> {
        let mut cands: Vec<SeedEntry> = self
            .entries
            .iter()
            .filter(|e| exclude_ip != Some(e.ip))
            .cloned()
            .collect();
        cands.sort_by(|a, b| {
            a.consec_failures
                .cmp(&b.consec_failures)
                .then_with(|| a.score.total_cmp(&b.score))
        });
        cands.truncate(count);
        cands
    }

    /// Record a test failure. Only `is_hard_failure == true` evicts after 2 consecutive failures.
    /// Returns `true` if the IP was evicted.
    pub fn record_failure(&mut self, ip: IpAddr, is_hard_failure: bool, now_ts: i64) -> bool {
        let Some(pos) = self.entries.iter().position(|e| e.ip == ip) else {
            return false;
        };
        self.entries[pos].consec_failures = self.entries[pos].consec_failures.saturating_add(1);
        self.entries[pos].last_seen = now_ts;

        if is_hard_failure && self.entries[pos].consec_failures >= SEED_HARD_FAILURE_EVICT {
            self.entries.remove(pos);
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    #[test]
    fn caps_at_ten_and_rotates_stalest_into_refine() {
        let mut pool = SeedPool::default();
        for i in 1..=12u8 {
            let ip = IpAddr::V4(Ipv4Addr::new(104, 16, 1, i));
            // Give #8 the oldest last_seen
            let ts = if i == 8 { 500 } else { 1000 + i as i64 * 10 };
            pool.add_or_update(ip, Some("HKG".into()), 100.0 + i as f64, 95.0, Some(15.0), ts);
        }
        assert_eq!(pool.len(), 10);

        let refine = pool.select_for_refine(4);
        assert_eq!(refine.len(), 4);
        assert_eq!(refine[0], IpAddr::V4(Ipv4Addr::new(104, 16, 1, 1)));
        assert_eq!(refine[1], IpAddr::V4(Ipv4Addr::new(104, 16, 1, 2)));
        assert_eq!(refine[2], IpAddr::V4(Ipv4Addr::new(104, 16, 1, 3)));
        assert_eq!(refine[3], IpAddr::V4(Ipv4Addr::new(104, 16, 1, 8))); // stalest rotated in
    }

    #[test]
    fn evicts_only_on_two_hard_failures_not_soft_failures() {
        let mut pool = SeedPool::default();
        let ip = IpAddr::V4(Ipv4Addr::new(104, 16, 1, 1));
        pool.add_or_update(ip, Some("HKG".into()), 100.0, 95.0, Some(10.0), 1000);

        // Soft failures never evict
        assert!(!pool.record_failure(ip, false, 1010));
        assert!(!pool.record_failure(ip, false, 1020));
        assert!(pool.contains(ip));

        // Reset via successful update
        pool.add_or_update(ip, Some("HKG".into()), 102.0, 98.0, Some(10.0), 1030);
        // 1st hard failure -> kept; 2nd hard failure -> evicted
        assert!(!pool.record_failure(ip, true, 1040));
        assert!(pool.contains(ip));
        assert!(pool.record_failure(ip, true, 1050));
        assert!(!pool.contains(ip));
    }
}
