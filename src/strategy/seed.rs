use std::collections::{HashMap, HashSet};
use std::net::IpAddr;

use serde::{Deserialize, Serialize};

use crate::db::SeedRow;

pub const SEED_POOL_CAPACITY: usize = 10;
pub const SEED_MAX_PER_COLO: usize = 6;
pub const SEED_HARD_FAILURE_EVICT: u32 = 2;

pub fn normalize_colo_key(colo: Option<&str>) -> Option<String> {
    colo.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_uppercase)
}

/// Unified two-pass soft `colo` quota selector:
/// - Pass 1 admits items in original (score/latency) order up to `max_per_colo` per known `colo`
///   (items with `None`/empty `colo` are unrestricted in Pass 1).
/// - Pass 2 backfills any remaining capacity up to `target_count` from Pass 1 deferred items in
///   original order, guaranteeing single-colo setups (`COLO_ALLOW`) always fill to capacity.
pub fn select_with_soft_colo_cap<T, F>(
    items: Vec<T>,
    target_count: usize,
    max_per_colo: usize,
    mut get_colo: F,
) -> Vec<T>
where
    F: FnMut(&T) -> Option<String>,
{
    if target_count == 0 || items.is_empty() {
        return Vec::new();
    }
    if items.len() <= target_count {
        return items;
    }

    let cap = max_per_colo.max(1);
    let mut admitted = Vec::with_capacity(target_count);
    let mut deferred = Vec::new();
    let mut colo_counts: HashMap<String, usize> = HashMap::new();

    for item in items {
        if admitted.len() >= target_count {
            break;
        }
        if let Some(colo_key) = normalize_colo_key(get_colo(&item).as_deref()) {
            let cnt = colo_counts.entry(colo_key).or_insert(0);
            if *cnt < cap {
                *cnt += 1;
                admitted.push(item);
            } else {
                deferred.push(item);
            }
        } else {
            admitted.push(item);
        }
    }

    if admitted.len() < target_count {
        let need = target_count - admitted.len();
        admitted.extend(deferred.into_iter().take(need));
    }

    admitted
}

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
        let entries: Vec<SeedEntry> = rows.iter().filter_map(SeedEntry::from_row).collect();
        let mut pool = Self { entries };
        pool.enforce_capacity_and_sort();
        pool
    }

    fn enforce_capacity_and_sort(&mut self) {
        self.entries.sort_by(|a, b| a.score.total_cmp(&b.score));
        if self.entries.len() > SEED_POOL_CAPACITY {
            let all = std::mem::take(&mut self.entries);
            let mut kept = select_with_soft_colo_cap(
                all,
                SEED_POOL_CAPACITY,
                SEED_MAX_PER_COLO,
                |e| e.colo.clone(),
            );
            kept.sort_by(|a, b| a.score.total_cmp(&b.score));
            self.entries = kept;
        }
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

        self.enforce_capacity_and_sort();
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
        self.enforce_capacity_and_sort();
        true
    }

    /// Select seeds for concurrent refinement (default `count = 4`):
    /// - Single-colo pool: Top `count - 1` by score + 1 stalest (`last_seen` oldest) seed.
    /// - Multi-colo pool: Top seeds + at least 1 best seed from a secondary `colo` + 1 stalest seed.
    pub fn select_for_refine(&self, count: usize) -> Vec<IpAddr> {
        if count == 0 || self.entries.is_empty() {
            return Vec::new();
        }
        if self.entries.len() <= count {
            return self.entries.iter().map(|e| e.ip).collect();
        }
        if count == 1 {
            return vec![self.entries[0].ip];
        }

        let distinct_colos: HashSet<String> = self
            .entries
            .iter()
            .filter_map(|e| normalize_colo_key(e.colo.as_deref()))
            .collect();

        if distinct_colos.len() < 2 {
            let top_n = count.saturating_sub(1).max(1);
            let mut selected: Vec<IpAddr> = self.entries[..top_n].iter().map(|e| e.ip).collect();
            if let Some(stalest) = self.entries[top_n..].iter().min_by_key(|e| e.last_seen) {
                selected.push(stalest.ip);
            }
            return selected;
        }

        // Multiple known colos exist in the pool
        let primary_colo = self
            .entries
            .iter()
            .find_map(|e| normalize_colo_key(e.colo.as_deref()));
        let mut selected: Vec<IpAddr> = Vec::with_capacity(count);

        if count == 2 {
            selected.push(self.entries[0].ip);
            if let Some(sec) = self.entries.iter().find(|e| {
                !selected.contains(&e.ip)
                    && normalize_colo_key(e.colo.as_deref())
                        .is_some_and(|c| Some(c) != primary_colo)
            }) {
                selected.push(sec.ip);
            } else if let Some(stalest) = self
                .entries
                .iter()
                .filter(|e| !selected.contains(&e.ip))
                .min_by_key(|e| e.last_seen)
            {
                selected.push(stalest.ip);
            }
            return selected;
        }

        // count >= 3 (default 4): Top (count - 2) + 1 secondary colo (if not already present) + 1 stalest
        let base_top = count - 2;
        for e in &self.entries[..base_top] {
            selected.push(e.ip);
        }

        let has_secondary_already = self.entries[..base_top].iter().any(|e| {
            normalize_colo_key(e.colo.as_deref()).is_some_and(|c| Some(c) != primary_colo)
        });

        if !has_secondary_already
            && let Some(sec) = self.entries.iter().find(|e| {
                !selected.contains(&e.ip)
                    && normalize_colo_key(e.colo.as_deref())
                        .is_some_and(|c| Some(c) != primary_colo)
            })
        {
            selected.push(sec.ip);
        } else if let Some(next_top) = self.entries.iter().find(|e| !selected.contains(&e.ip)) {
            selected.push(next_top.ip);
        }

        // Reserve final slot for the stalest (`last_seen` oldest) unselected seed
        if selected.len() < count
            && let Some(stalest) = self
                .entries
                .iter()
                .filter(|e| !selected.contains(&e.ip))
                .min_by_key(|e| e.last_seen)
        {
            selected.push(stalest.ip);
        }

        for e in &self.entries {
            if selected.len() >= count {
                break;
            }
            if !selected.contains(&e.ip) {
                selected.push(e.ip);
            }
        }

        selected
    }

    /// Select up to `count` (default 5) seeds for health quick-switch small-cohort probe.
    /// Excludes `exclude_ip`, prioritizes fewest `consec_failures`, then best `score`.
    /// When multiple colos exist among eligible seeds, guarantees at least 2 seeds (or all
    /// available if only 1 exists) from non-dominant `colo`(s) are included.
    pub fn candidates_for_quick_switch(
        &self,
        exclude_ip: Option<IpAddr>,
        count: usize,
    ) -> Vec<SeedEntry> {
        if count == 0 {
            return Vec::new();
        }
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
        if cands.len() <= count {
            return cands;
        }

        let distinct_colos: HashSet<String> = cands
            .iter()
            .filter_map(|e| normalize_colo_key(e.colo.as_deref()))
            .collect();
        if distinct_colos.len() < 2 {
            cands.truncate(count);
            return cands;
        }

        let min_secondary = if count >= 4 {
            2
        } else {
            1
        };
        let max_per_colo = count.saturating_sub(min_secondary).max(1);

        // Two-pass soft cap where unknown `None` colos are deferred behind known colos in Pass 1
        // so unlabelled legacy seeds cannot crowd out known secondary-colo seeds.
        let mut admitted = Vec::with_capacity(count);
        let mut deferred = Vec::new();
        let mut colo_counts: HashMap<String, usize> = HashMap::new();

        for item in cands {
            if admitted.len() >= count {
                break;
            }
            if let Some(colo_key) = normalize_colo_key(item.colo.as_deref()) {
                let cnt = colo_counts.entry(colo_key).or_insert(0);
                if *cnt < max_per_colo {
                    *cnt += 1;
                    admitted.push(item);
                } else {
                    deferred.push(item);
                }
            } else {
                deferred.push(item);
            }
        }

        if admitted.len() < count {
            let need = count - admitted.len();
            admitted.extend(deferred.into_iter().take(need));
        }

        admitted.sort_by(|a, b| {
            a.consec_failures
                .cmp(&b.consec_failures)
                .then_with(|| a.score.total_cmp(&b.score))
        });
        admitted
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

    #[test]
    fn soft_colo_quota_preserves_multi_colo_diversity_and_backfills_single_colo() {
        let mut pool = SeedPool::default();
        // 8 fast SIN seeds (scores 101..108) + 4 slightly higher-score NRT seeds (scores 121..124)
        for i in 1..=8u8 {
            let ts = if i == 6 { 400 } else { 1000 + i as i64 };
            pool.add_or_update(
                IpAddr::V4(Ipv4Addr::new(104, 16, 1, i)),
                Some("SIN".into()),
                100.0 + i as f64,
                92.0,
                Some(15.0),
                ts,
            );
        }
        for i in 1..=4u8 {
            pool.add_or_update(
                IpAddr::V4(Ipv4Addr::new(172, 64, 53, i)),
                Some("NRT".into()),
                120.0 + i as f64,
                110.0,
                Some(18.0),
                1200 + i as i64,
            );
        }

        // Pool must stabilize at 6 SIN + 4 NRT instead of 10/10 SIN!
        assert_eq!(pool.len(), 10);
        let sin_cnt = pool
            .entries()
            .iter()
            .filter(|e| e.colo.as_deref() == Some("SIN"))
            .count();
        let nrt_cnt = pool
            .entries()
            .iter()
            .filter(|e| e.colo.as_deref() == Some("NRT"))
            .count();
        assert_eq!(sin_cnt, 6);
        assert_eq!(nrt_cnt, 4);

        // select_for_refine(4) must include Top 2 SIN + best NRT + stalest SIN (#6, ts=400)
        let refine = pool.select_for_refine(4);
        assert_eq!(refine.len(), 4);
        assert!(refine.contains(&IpAddr::V4(Ipv4Addr::new(104, 16, 1, 1))));
        assert!(refine.contains(&IpAddr::V4(Ipv4Addr::new(104, 16, 1, 2))));
        assert!(
            refine.contains(&IpAddr::V4(Ipv4Addr::new(172, 64, 53, 1))),
            "secondary colo best seed must be included in refine cohort"
        );
        assert!(
            refine.contains(&IpAddr::V4(Ipv4Addr::new(104, 16, 1, 6))),
            "stalest seed must be rotated into refine cohort"
        );

        // candidates_for_quick_switch(5) must include at least 2 NRT seeds (3 SIN + 2 NRT)
        let qs = pool.candidates_for_quick_switch(Some(IpAddr::V4(Ipv4Addr::new(104, 16, 1, 1))), 5);
        assert_eq!(qs.len(), 5);
        let qs_nrt = qs
            .iter()
            .filter(|e| e.colo.as_deref() == Some("NRT"))
            .count();
        assert!(qs_nrt >= 2, "expected >=2 non-dominant colo seeds, got {qs_nrt}");

        // When only 1 secondary-colo seed exists, quick-switch includes that 1 and backfills 4 SIN
        let mut one_sec_pool = SeedPool::default();
        for i in 1..=8u8 {
            one_sec_pool.add_or_update(
                IpAddr::V4(Ipv4Addr::new(104, 16, 1, i)),
                Some("SIN".into()),
                100.0 + i as f64,
                95.0,
                Some(12.0),
                1000,
            );
        }
        one_sec_pool.add_or_update(
            IpAddr::V4(Ipv4Addr::new(172, 64, 53, 9)),
            Some("NRT".into()),
            140.0,
            125.0,
            Some(16.0),
            1000,
        );
        assert_eq!(one_sec_pool.len(), 9);
        let qs_one = one_sec_pool.candidates_for_quick_switch(None, 5);
        assert_eq!(qs_one.len(), 5);
        assert_eq!(
            qs_one
                .iter()
                .filter(|e| e.colo.as_deref() == Some("NRT"))
                .count(),
            1
        );
    }
}
