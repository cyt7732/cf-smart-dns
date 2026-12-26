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

    /// Update an already-enrolled seed's metrics without admitting new candidates.
    /// Overwrites `mbps` unconditionally so unmeasured degraded seeds do not retain stale speed.
    /// Returns `true` if `ip` was present in the pool and updated.
    pub fn update_existing(
        &mut self,
        ip: IpAddr,
        colo: Option<String>,
        score: f64,
        warm_ms: f64,
        mbps: Option<f64>,
        now_ts: i64,
    ) -> bool {
        let Some(existing) = self.entries.iter_mut().find(|e| e.ip == ip) else {
            return false;
        };
        if colo.is_some() {
            existing.colo = colo;
        }
        existing.score = score;
        existing.warm_ms = warm_ms;
        existing.mbps = mbps;
        existing.consec_failures = 0;
        existing.last_seen = now_ts;
        self.entries.sort_by(|a, b| a.score.total_cmp(&b.score));
        true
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

    #[test]
    fn update_existing_refreshes_enrolled_seed_and_never_admits_non_seed() {
        let mut pool = SeedPool::default();
        let existing_ip = IpAddr::V4(Ipv4Addr::new(104, 16, 1, 1));
        let other_ip = IpAddr::V4(Ipv4Addr::new(104, 16, 1, 2));
        let unlisted_ip = IpAddr::V4(Ipv4Addr::new(104, 16, 9, 9));

        pool.add_or_update(
            existing_ip,
            Some("HKG".into()),
            125.0,
            110.0,
            Some(18.5),
            1000,
        );
        pool.add_or_update(
            other_ip,
            Some("SIN".into()),
            260.0,
            240.0,
            Some(12.0),
            1000,
        );
        assert!(!pool.record_failure(existing_ip, true, 1010));
        assert_eq!(pool.entries()[0].consec_failures, 1);

        // Unlisted tail candidate must NOT be admitted even with a better score
        assert!(!pool.update_existing(unlisted_ip, Some("NRT".into()), 90.0, 85.0, None, 2000));
        assert!(!pool.contains(unlisted_ip));
        assert_eq!(pool.len(), 2);

        // Existing seed refreshed with None colo preserves prior colo, clears stale mbps,
        // resets consec_failures, updates timestamp, and re-sorts ascending by score
        assert!(pool.update_existing(existing_ip, None, 480.0, 450.0, None, 2000));
        assert_eq!(pool.entries()[0].ip, other_ip);
        assert_eq!(pool.entries()[1].ip, existing_ip);
        let refreshed = &pool.entries()[1];
        assert_eq!(refreshed.colo.as_deref(), Some("HKG"));
        assert!((refreshed.score - 480.0).abs() < 1e-6);
        assert!((refreshed.warm_ms - 450.0).abs() < 1e-6);
        assert_eq!(refreshed.mbps, None);
        assert_eq!(refreshed.consec_failures, 0);
        assert_eq!(refreshed.last_seen, 2000);

        // Updating with Some(colo) and measured low speed overwrites both cleanly
        assert!(pool.update_existing(
            existing_ip,
            Some("NRT".into()),
            350.0,
            310.0,
            Some(1.4),
            2100,
        ));
        let updated = &pool.entries()[1];
        assert_eq!(updated.colo.as_deref(), Some("NRT"));
        assert!((updated.score - 350.0).abs() < 1e-6);
        assert_eq!(updated.mbps, Some(1.4));
        assert_eq!(updated.last_seen, 2100);
    }

    #[test]
    fn degraded_zombie_seed_is_evicted_when_fresher_winners_arrive() {
        let mut pool = SeedPool::default();
        // 3 morning seeds with low scores + 7 afternoon seeds filling capacity 10
        for i in 1..=3u8 {
            let ip = IpAddr::V4(Ipv4Addr::new(104, 16, 1, i));
            pool.add_or_update(
                ip,
                Some("HKG".into()),
                120.0 + i as f64,
                110.0,
                Some(20.0),
                1000,
            );
        }
        for i in 4..=10u8 {
            let ip = IpAddr::V4(Ipv4Addr::new(104, 16, 1, i));
            pool.add_or_update(
                ip,
                Some("SIN".into()),
                220.0 + i as f64 * 10.0,
                210.0,
                Some(12.0),
                1500,
            );
        }
        assert_eq!(pool.len(), SEED_POOL_CAPACITY);

        // The 3 morning seeds degrade outside Top-5 in afternoon refine
        for (idx, degraded_score) in [(1u8, 450.0), (2u8, 820.0), (3u8, 1905.0)] {
            let ip = IpAddr::V4(Ipv4Addr::new(104, 16, 1, idx));
            assert!(pool.update_existing(ip, Some("HKG".into()), degraded_score, 400.0, None, 2000));
        }

        // Non-seed tail candidate is ignored
        let non_seed_tail = IpAddr::V4(Ipv4Addr::new(104, 16, 9, 1));
        assert!(!pool.update_existing(non_seed_tail, Some("NRT".into()), 390.0, 380.0, None, 2000));

        // 5 fresher verified winners arrive
        for i in 1..=5u8 {
            let ip = IpAddr::V4(Ipv4Addr::new(104, 16, 2, i));
            pool.add_or_update(
                ip,
                Some("HKG".into()),
                240.0 + i as f64 * 10.0,
                230.0,
                Some(14.0),
                2000,
            );
        }

        assert_eq!(pool.len(), SEED_POOL_CAPACITY);
        assert!(!pool.contains(non_seed_tail));
        for i in 1..=3u8 {
            assert!(!pool.contains(IpAddr::V4(Ipv4Addr::new(104, 16, 1, i))));
        }
        for i in 1..=5u8 {
            assert!(pool.contains(IpAddr::V4(Ipv4Addr::new(104, 16, 2, i))));
        }
    }
}
