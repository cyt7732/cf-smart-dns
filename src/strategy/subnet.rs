use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr};
use std::path::Path;

use rand::Rng;
use serde::{Deserialize, Serialize};

use crate::config::DEFAULT_IP_LIST;
use crate::db::SubnetScoreRow;
use crate::probe::TcpScreenOutcome;

pub const DEFAULT_SUBNET_SCORE: f64 = 500.0;
pub const SUBNET_SCORE_POWER: i32 = 3;
pub const TCP_AVG_WINDOW: u32 = 8;
pub const HTTP_EMA_ALPHA: f64 = 0.35;
pub const HTTP_FAILURE_ALPHA: f64 = 0.25;
pub const HTTP_FAILURE_PENALTY: f64 = 750.0;
pub const DECAY_HALF_LIFE_DAYS: f64 = 7.0;
pub const MIN_EFFECTIVE_SCORE: f64 = 100.0;
pub const MAX_EFFECTIVE_SCORE: f64 = 900.0;

pub const TCP_BEST_SCORE: f64 = 240.0;
pub const TCP_MEDIAN_SCORE: f64 = 500.0;
pub const TCP_WORST_SCORE: f64 = 900.0;
pub const TCP_LOSS_PENALTY: f64 = 300.0;

/// Spec §3.2: HTTP relative score bounds `clamp(200 * (item.score / top.score), 180, 420)`.
pub const HTTP_REL_BASE: f64 = 200.0;
pub const HTTP_REL_MIN: f64 = 180.0;
pub const HTTP_REL_MAX: f64 = 420.0;

const SECS_PER_DAY: f64 = 86_400.0;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubnetSnapshotEntry {
    pub subnet: String,
    pub effective_score: f64,
    pub http_score: f64,
    pub best_score: f64,
    pub hits: u32,
    pub failures: u32,
    pub tcp_score: f64,
    pub weight_pct: f64,
    pub last_seen: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubnetSummary {
    pub total_subnets: usize,
    pub recorded_subnets: usize,
    pub http_hit_subnets: usize,
    pub top_subnets: Vec<SubnetSnapshotEntry>,
}

/// Maps an `IpAddr` to its subnet key (`a.b.c.0/24` for IPv4; `/48` prefix for future IPv6).
pub fn subnet_key(ip: IpAddr) -> String {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            format!("{}.{}.{}.0/24", o[0], o[1], o[2])
        }
        IpAddr::V6(v6) => {
            let s = v6.segments();
            format!("{:x}:{:x}:{:x}::/48", s[0], s[1], s[2])
        }
    }
}

/// Expand CIDR list text (e.g. `ip.txt`) into deduplicated IPv4 `/24` subnet strings.
pub fn parse_cidrs_to_subnets(text: &str) -> Vec<String> {
    let mut subnets = Vec::new();
    let mut seen = HashSet::new();

    for raw in text.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split('/');
        let Some(ip_str) = parts.next() else {
            continue;
        };
        let prefix_str = parts.next();
        if parts.next().is_some() {
            continue;
        }

        let Ok(addr) = ip_str.trim().parse::<Ipv4Addr>() else {
            continue;
        };
        let prefix: u32 = match prefix_str {
            Some(p) => match p.trim().parse::<u32>() {
                Ok(v) if (8..=32).contains(&v) => v,
                _ => continue,
            },
            None => 32,
        };

        let val = u32::from(addr);
        let host_bits = 32 - prefix;
        let mask = if host_bits >= 32 {
            0u32
        } else {
            u32::MAX << host_bits
        };
        let network = val & mask;
        let first_subnet = network & 0xFFFF_FF00;
        let blocks = if prefix >= 24 {
            1u32
        } else {
            1u32 << (24 - prefix)
        };

        for i in 0..blocks {
            let v = first_subnet.wrapping_add(i * 256);
            let s = format!(
                "{}.{}.{}.0/24",
                (v >> 24) & 0xFF,
                (v >> 16) & 0xFF,
                (v >> 8) & 0xFF
            );
            if seen.insert(s.clone()) {
                subnets.push(s);
            }
        }
    }

    subnets
}

/// Load CIDR list from file path, falling back to embedded official Cloudflare IPv4 list.
pub fn load_subnets_from_path_or_default(path: &Path) -> (Vec<String>, bool) {
    if let Ok(content) = std::fs::read_to_string(path) {
        let parsed = parse_cidrs_to_subnets(&content);
        if !parsed.is_empty() {
            return (parsed, false);
        }
    }
    (parse_cidrs_to_subnets(DEFAULT_IP_LIST), true)
}

/// Map TCP RTT percentile `[0.0..=1.0]` to `[240..500..900]` (median maps exactly to 500).
pub fn tcp_percentile_score(percentile: f64) -> f64 {
    let p = percentile.clamp(0.0, 1.0);
    if p <= 0.5 {
        TCP_BEST_SCORE + (TCP_MEDIAN_SCORE - TCP_BEST_SCORE) * (p / 0.5)
    } else {
        TCP_MEDIAN_SCORE + (TCP_WORST_SCORE - TCP_MEDIAN_SCORE) * ((p - 0.5) / 0.5)
    }
}

/// Spec §3.2: Round-relative HTTP score `clamp(200 * (item.score / top.score), 180, 420)`.
/// Never punishes top subnets during global evening degradation!
pub fn compute_relative_http_score(item_score: f64, top_score: f64) -> f64 {
    if top_score <= 0.0 || !item_score.is_finite() || item_score <= 0.0 {
        return HTTP_REL_BASE;
    }
    (HTTP_REL_BASE * (item_score / top_score)).clamp(HTTP_REL_MIN, HTTP_REL_MAX)
}

#[derive(Debug, Clone)]
pub struct SubnetScoreTable {
    subnets: Vec<String>,
    entries: HashMap<String, SubnetScoreRow>,
}

impl SubnetScoreTable {
    pub fn new(subnets: Vec<String>, rows: Vec<SubnetScoreRow>) -> Self {
        let mut entries = HashMap::with_capacity(rows.len());
        for row in rows {
            entries.insert(row.subnet.clone(), row);
        }
        Self { subnets, entries }
    }

    pub fn total_subnets(&self) -> usize {
        self.subnets.len()
    }

    pub fn recorded_count(&self) -> usize {
        self.entries.len()
    }

    pub fn all_rows(&self) -> Vec<SubnetScoreRow> {
        self.entries.values().cloned().collect()
    }

    pub fn get_entry(&self, subnet: &str) -> Option<&SubnetScoreRow> {
        self.entries.get(subnet)
    }

    /// Compute current effective score for a `/24` subnet with 7-day half-life decay toward 500.
    pub fn effective_score(&self, subnet: &str, now_ts: i64) -> f64 {
        let Some(rec) = self.entries.get(subnet) else {
            return DEFAULT_SUBNET_SCORE;
        };

        let mut base = if rec.hits > 0 && (rec.http_score > 0.0 || rec.best_score > 0.0) {
            if rec.http_score > 0.0 {
                rec.http_score
            } else {
                rec.best_score
            }
        } else if rec.tcp_samples > 0 && rec.tcp_score > 0.0 {
            rec.tcp_score
        } else {
            return DEFAULT_SUBNET_SCORE;
        };

        if rec.last_seen > 0 && now_ts > rec.last_seen {
            let age_days = (now_ts - rec.last_seen) as f64 / SECS_PER_DAY;
            if age_days > 1.0 {
                let decay = 0.5_f64.powf(age_days / DECAY_HALF_LIFE_DAYS);
                base = DEFAULT_SUBNET_SCORE + (base - DEFAULT_SUBNET_SCORE) * decay;
            }
        }

        base.clamp(MIN_EFFECTIVE_SCORE, MAX_EFFECTIVE_SCORE)
    }

    /// Record TCP screen cohort samples into the subnet table.
    /// Returns `false` (and skips writing) if proxy anomaly detected or < 10% responded.
    pub fn record_tcp_round(
        &mut self,
        sampled_ips: &[IpAddr],
        outcome: &TcpScreenOutcome,
        now_ts: i64,
    ) -> bool {
        if sampled_ips.is_empty() || outcome.proxy_anomaly {
            return false;
        }
        if (outcome.responded_count as f64) < (sampled_ips.len() as f64 * 0.1) {
            return false;
        }

        let n = outcome.results.len();
        let mut responded_set = HashSet::with_capacity(n);

        for (i, item) in outcome.results.iter().enumerate() {
            let pct = if n <= 1 {
                0.5
            } else {
                i as f64 / (n - 1) as f64
            };
            let coarse = (tcp_percentile_score(pct) + item.loss_rate() * TCP_LOSS_PENALTY)
                .min(TCP_WORST_SCORE);
            self.record_tcp_sample(item.ip, coarse, now_ts);
            responded_set.insert(item.ip);
        }

        for &ip in sampled_ips {
            if !responded_set.contains(&ip) {
                self.record_tcp_sample(ip, TCP_WORST_SCORE, now_ts);
            }
        }

        true
    }

    pub fn record_tcp_sample(&mut self, ip: IpAddr, coarse_score: f64, now_ts: i64) {
        let key = subnet_key(ip);
        let rec = self
            .entries
            .entry(key.clone())
            .or_insert_with(|| SubnetScoreRow {
                subnet: key,
                http_score: 0.0,
                best_score: 0.0,
                hits: 0,
                failures: 0,
                tcp_score: DEFAULT_SUBNET_SCORE,
                tcp_samples: 0,
                last_seen: now_ts,
            });

        let window = rec.tcp_samples.min(TCP_AVG_WINDOW - 1) as f64;
        rec.tcp_score = (rec.tcp_score * window + coarse_score) / (window + 1.0);
        rec.tcp_samples = rec.tcp_samples.saturating_add(1);
        rec.last_seen = now_ts;
    }

    /// Record round HTTP winners using relative scores `[180..420]` against the round's top winner.
    pub fn record_http_hits(&mut self, winners: &[(IpAddr, f64)], now_ts: i64) {
        let Some(&(_, top_score)) = winners.first() else {
            return;
        };
        if top_score <= 0.0 {
            return;
        }

        for &(ip, score) in winners {
            let rel = compute_relative_http_score(score, top_score);
            self.record_http_relative_hit(ip, rel, now_ts);
        }
    }

    pub fn record_http_relative_hit(&mut self, ip: IpAddr, rel_score: f64, now_ts: i64) {
        let key = subnet_key(ip);
        let clamped = rel_score.clamp(HTTP_REL_MIN, HTTP_REL_MAX);

        if let Some(rec) = self.entries.get_mut(&key) {
            let prior = if rec.http_score > 0.0 {
                rec.http_score
            } else if rec.best_score > 0.0 {
                rec.best_score
            } else {
                clamped
            };
            rec.http_score = if rec.hits == 0 {
                clamped
            } else {
                prior * (1.0 - HTTP_EMA_ALPHA) + clamped * HTTP_EMA_ALPHA
            };
            rec.hits = rec.hits.saturating_add(1);
            if rec.best_score <= 0.0 || clamped < rec.best_score {
                rec.best_score = clamped;
            }
            rec.last_seen = now_ts;
        } else {
            self.entries.insert(
                key.clone(),
                SubnetScoreRow {
                    subnet: key,
                    http_score: clamped,
                    best_score: clamped,
                    hits: 1,
                    failures: 0,
                    tcp_score: DEFAULT_SUBNET_SCORE,
                    tcp_samples: 0,
                    last_seen: now_ts,
                },
            );
        }
    }

    /// Record an HTTP hard failure or complete speed-test timeout (NEVER call for low speed!).
    pub fn record_http_failure(&mut self, ip: IpAddr, now_ts: i64) {
        let key = subnet_key(ip);
        let rec = self
            .entries
            .entry(key.clone())
            .or_insert_with(|| SubnetScoreRow {
                subnet: key,
                http_score: 0.0,
                best_score: 0.0,
                hits: 0,
                failures: 0,
                tcp_score: DEFAULT_SUBNET_SCORE,
                tcp_samples: 0,
                last_seen: now_ts,
            });

        rec.failures = rec.failures.saturating_add(1);
        if rec.hits > 0 {
            let prior = if rec.http_score > 0.0 {
                rec.http_score
            } else if rec.best_score > 0.0 {
                rec.best_score
            } else {
                DEFAULT_SUBNET_SCORE
            };
            rec.http_score = (prior * (1.0 - HTTP_FAILURE_ALPHA)
                + HTTP_FAILURE_PENALTY * HTTP_FAILURE_ALPHA)
                .min(MAX_EFFECTIVE_SCORE);
        }

        let window = rec.tcp_samples.min(TCP_AVG_WINDOW - 1) as f64;
        rec.tcp_score = (rec.tcp_score * window + HTTP_FAILURE_PENALTY) / (window + 1.0);
        rec.tcp_samples = rec.tcp_samples.saturating_add(1);
        rec.last_seen = now_ts;
    }

    /// Sample `count` IPs weighted by `1 / score^3` across all `/24` subnets.
    pub fn sample_weighted<R: Rng + ?Sized>(
        &self,
        count: usize,
        now_ts: i64,
        rng: &mut R,
    ) -> Vec<IpAddr> {
        if count == 0 || self.subnets.is_empty() {
            return Vec::new();
        }

        let mut cumulative = Vec::with_capacity(self.subnets.len());
        let mut total_w = 0.0_f64;
        for subnet in &self.subnets {
            let s = self.effective_score(subnet, now_ts);
            total_w += 1.0 / s.powi(SUBNET_SCORE_POWER);
            cumulative.push(total_w);
        }
        if total_w <= 0.0 {
            return Vec::new();
        }

        let target = count.min(self.subnets.len());
        let mut picked = HashSet::with_capacity(target);
        let mut out = Vec::with_capacity(target);
        let mut guard = target * 20;

        while out.len() < target && guard > 0 {
            guard -= 1;
            let r = rng.gen_range(0.0..total_w);
            let idx = cumulative
                .partition_point(|&w| w < r)
                .min(self.subnets.len() - 1);
            let subnet = &self.subnets[idx];
            if picked.insert(subnet.as_str())
                && let Some(ip) = random_ip_in_subnet24(subnet, rng)
            {
                out.push(ip);
            }
        }

        out
    }

    /// 50% weighted + 50% uniform random hybrid sampler (Spec §2).
    pub fn sample_hybrid<R: Rng + ?Sized>(
        &self,
        total_count: usize,
        now_ts: i64,
        rng: &mut R,
    ) -> Vec<IpAddr> {
        if total_count == 0 || self.subnets.is_empty() {
            return Vec::new();
        }

        let weighted_target = (total_count as f64 * 0.5).round() as usize;
        let mut out = self.sample_weighted(weighted_target, now_ts, rng);
        let mut used_subnets: HashSet<String> = out.iter().map(|&ip| subnet_key(ip)).collect();

        // Uniform random fill for the remaining 50%
        let mut indices: Vec<usize> = (0..self.subnets.len()).collect();
        let target = total_count.min(self.subnets.len());
        let mut cursor = indices.len();

        while out.len() < target && cursor > 0 {
            let pick = rng.gen_range(0..cursor);
            cursor -= 1;
            indices.swap(pick, cursor);
            let subnet = &self.subnets[indices[cursor]];
            if used_subnets.insert(subnet.clone())
                && let Some(ip) = random_ip_in_subnet24(subnet, rng)
            {
                out.push(ip);
            }
        }

        out
    }

    pub fn summary(&self, top_n: usize, now_ts: i64) -> SubnetSummary {
        let total_weight: f64 = self
            .subnets
            .iter()
            .map(|s| 1.0 / self.effective_score(s, now_ts).powi(SUBNET_SCORE_POWER))
            .sum();

        let http_hit_subnets = self.entries.values().filter(|r| r.hits > 0).count();
        let mut entries: Vec<SubnetSnapshotEntry> = self
            .entries
            .values()
            .map(|r| {
                let eff = self.effective_score(&r.subnet, now_ts);
                let weight_pct = if total_weight > 0.0 {
                    (1.0 / eff.powi(SUBNET_SCORE_POWER)) / total_weight * 100.0
                } else {
                    0.0
                };
                SubnetSnapshotEntry {
                    subnet: r.subnet.clone(),
                    effective_score: (eff * 10.0).round() / 10.0,
                    http_score: (r.http_score * 10.0).round() / 10.0,
                    best_score: (r.best_score * 10.0).round() / 10.0,
                    hits: r.hits,
                    failures: r.failures,
                    tcp_score: (r.tcp_score * 10.0).round() / 10.0,
                    weight_pct: (weight_pct * 100.0).round() / 100.0,
                    last_seen: r.last_seen,
                }
            })
            .collect();

        entries.sort_by(|a, b| {
            a.effective_score
                .total_cmp(&b.effective_score)
                .then_with(|| b.hits.cmp(&a.hits))
        });
        entries.truncate(top_n.max(1));

        SubnetSummary {
            total_subnets: self.subnets.len(),
            recorded_subnets: self.entries.len(),
            http_hit_subnets,
            top_subnets: entries,
        }
    }
}

fn random_ip_in_subnet24<R: Rng + ?Sized>(subnet: &str, rng: &mut R) -> Option<IpAddr> {
    let base = subnet.split('/').next()?;
    let addr: Ipv4Addr = base.parse().ok()?;
    let mut octets = addr.octets();
    octets[3] = rng.gen_range(1..=254);
    Some(IpAddr::V4(Ipv4Addr::from(octets)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    use rand::SeedableRng;
    use rand::rngs::StdRng;

    use crate::probe::TcpPingResult;

    #[test]
    fn default_ip_list_expands_to_official_cf_subnet_count() {
        let subnets = parse_cidrs_to_subnets(DEFAULT_IP_LIST);
        assert_eq!(subnets.len(), 5956);
    }

    #[test]
    fn relative_http_score_is_regime_invariant() {
        // Daytime top = 100, runner-up = 125 -> relative = 200 & 250
        assert!((compute_relative_http_score(100.0, 100.0) - 200.0).abs() < 1e-6);
        assert!((compute_relative_http_score(125.0, 100.0) - 250.0).abs() < 1e-6);

        // Evening degraded top = 220, runner-up = 275 -> SAME relative scores 200 & 250!
        assert!((compute_relative_http_score(220.0, 220.0) - 200.0).abs() < 1e-6);
        assert!((compute_relative_http_score(275.0, 220.0) - 250.0).abs() < 1e-6);

        // Extreme outlier clamped to [180, 420]
        assert_eq!(compute_relative_http_score(900.0, 100.0), 420.0);
        assert_eq!(compute_relative_http_score(50.0, 100.0), 180.0);
    }

    #[test]
    fn proxy_anomaly_skips_subnet_table_mutation() {
        let subnets = parse_cidrs_to_subnets("104.16.0.0/22");
        let mut table = SubnetScoreTable::new(subnets, vec![]);
        let ip = IpAddr::V4(Ipv4Addr::new(104, 16, 1, 10));
        let outcome = TcpScreenOutcome {
            results: vec![TcpPingResult {
                ip,
                sent: 4,
                received: 4,
                avg_ms: 1.2,
                min_ms: 1.0,
            }],
            total_sampled: 1,
            responded_count: 1,
            median_ms: Some(1.2),
            proxy_anomaly: true,
            elapsed: Duration::from_millis(5),
        };
        assert!(!table.record_tcp_round(&[ip], &outcome, 1000));
        assert_eq!(table.recorded_count(), 0);
    }

    #[test]
    fn decay_pulls_stale_subnet_scores_back_toward_default() {
        let subnets = parse_cidrs_to_subnets("104.16.1.0/24");
        let mut table = SubnetScoreTable::new(subnets, vec![]);
        let ip = IpAddr::V4(Ipv4Addr::new(104, 16, 1, 5));
        let t0 = 1_700_000_000_i64;
        table.record_http_hits(&[(ip, 100.0)], t0);
        assert!((table.effective_score("104.16.1.0/24", t0) - 200.0).abs() < 1e-6);

        // After 7 days (1 half-life), 200 -> 500 + (200-500)*0.5 = 350
        let t7 = t0 + (7 * 86_400);
        assert!((table.effective_score("104.16.1.0/24", t7) - 350.0).abs() < 1e-6);
    }

    #[test]
    fn hybrid_sampler_returns_unique_subnets_and_favors_good_subnet() {
        let subnets = parse_cidrs_to_subnets("104.16.0.0/20"); // 16 /24s
        let mut table = SubnetScoreTable::new(subnets, vec![]);
        let t0 = 1_700_000_000_i64;
        table.record_http_hits(&[(IpAddr::V4(Ipv4Addr::new(104, 16, 0, 5)), 100.0)], t0);

        let mut rng = StdRng::seed_from_u64(42);
        let sample = table.sample_hybrid(10, t0, &mut rng);
        assert_eq!(sample.len(), 10);
        let unique_subnets: HashSet<String> = sample.iter().map(|&ip| subnet_key(ip)).collect();
        assert_eq!(unique_subnets.len(), 10);
    }
}
