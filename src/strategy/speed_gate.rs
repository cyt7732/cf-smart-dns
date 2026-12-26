use std::net::IpAddr;

use crate::strategy::{median, percentile};

/// Maximum continuous bandwidth penalty weight (+45%, Spec §3.2).
pub const SPEED_PENALTY_MAX_WEIGHT: f64 = 0.45;
/// Hard safety floor for dynamic minimum speed (Mbps).
pub const DYNAMIC_MIN_SPEED_FLOOR_MBPS: f64 = 1.0;
/// Lower bound for dynamic target speed reference (Mbps).
pub const DYNAMIC_TARGET_SPEED_FLOOR_MBPS: f64 = 4.0;

#[derive(Debug, Clone)]
pub struct SpeedGateConfig {
    pub bandwidth_priority: bool,
    pub min_speed_mbps: f64,
    pub target_speed_mbps: f64,
}

impl Default for SpeedGateConfig {
    fn default() -> Self {
        Self {
            bandwidth_priority: false,
            min_speed_mbps: 4.0,
            target_speed_mbps: 10.0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SpeedCandidateInput {
    pub ip: IpAddr,
    pub colo: Option<String>,
    pub raw_score: f64,
    pub warm_ms: f64,
    pub cold_ms: f64,
    pub tcp_ms: Option<f64>,
    pub tls_ms: Option<f64>,
    pub speed_tested: bool,
    pub speed_ok: bool,
    pub mbps: Option<f64>,
    pub speed_error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ScoredCandidate {
    pub ip: IpAddr,
    pub colo: Option<String>,
    pub raw_score: f64,
    pub final_score: f64,
    pub warm_ms: f64,
    pub cold_ms: f64,
    pub tcp_ms: Option<f64>,
    pub tls_ms: Option<f64>,
    pub mbps: Option<f64>,
    /// True if this candidate actually passed speed testing (or positive-speed fallback).
    /// Untested tail candidates have `speed_verified = false` and MUST NEVER outrank verified ones.
    pub speed_verified: bool,
}

#[derive(Debug, Clone)]
pub struct RejectedCandidate {
    pub ip: IpAddr,
    pub reason: String,
    /// Spec §3.2: Low download speed is NOT a subnet failure; only actual timeout/network failure is.
    pub is_hard_error: bool,
}

#[derive(Debug, Clone)]
pub struct SpeedGateOutcome {
    pub eff_min_speed_mbps: f64,
    pub eff_target_mbps: f64,
    /// Verified winners (eligible for DNS primary & SeedPool). Always strictly ahead of `untested_tail`.
    pub tested_passed: Vec<ScoredCandidate>,
    /// Untested tail candidates, kept solely as fallback when verified count is insufficient.
    pub untested_tail: Vec<ScoredCandidate>,
    pub rejected: Vec<RejectedCandidate>,
    pub used_fallback: bool,
    pub all_speed_tests_failed: bool,
}

impl SpeedGateOutcome {
    /// Combined ordered survivor list: `tested_passed` strictly followed by `untested_tail`.
    pub fn all_survivors(&self) -> Vec<ScoredCandidate> {
        let mut out = Vec::with_capacity(self.tested_passed.len() + self.untested_tail.len());
        out.extend(self.tested_passed.iter().cloned());
        out.extend(self.untested_tail.iter().cloned());
        out
    }
}

/// Zero-lag dynamic thresholds from the current round's tested cohort (Spec §3.2):
/// - `eff_min = clamp(round_speed_med * 0.5, 1.0, config.min_speed_mbps)`
/// - `eff_target = clamp(round_speed_p75, 4.0, config.target_speed_mbps)`
pub fn compute_effective_thresholds(
    positive_mbps: &[f64],
    env_speed_mbps: f64,
    cfg: &SpeedGateConfig,
) -> (f64, f64) {
    let fallback_med = if env_speed_mbps > 0.0 {
        env_speed_mbps
    } else {
        cfg.target_speed_mbps.max(4.0)
    };
    let round_med = median(positive_mbps).unwrap_or(fallback_med);
    let round_p75 = percentile(positive_mbps, 0.75).unwrap_or(fallback_med);

    let eff_min = if cfg.min_speed_mbps <= 0.0 {
        0.0
    } else {
        let lo = DYNAMIC_MIN_SPEED_FLOOR_MBPS.min(cfg.min_speed_mbps);
        (round_med * 0.5).clamp(lo, cfg.min_speed_mbps)
    };

    let eff_target = if cfg.target_speed_mbps <= 0.0 {
        0.0
    } else {
        let lo = DYNAMIC_TARGET_SPEED_FLOOR_MBPS.min(cfg.target_speed_mbps);
        round_p75.clamp(lo, cfg.target_speed_mbps)
    };

    (eff_min, eff_target)
}

/// Continuous bandwidth penalty (up to +45% below `eff_target_mbps`).
pub fn compute_speed_adjusted_score(raw_score: f64, mbps: f64, eff_target_mbps: f64) -> f64 {
    if eff_target_mbps <= 0.0 || mbps >= eff_target_mbps {
        return raw_score;
    }
    let deficit = ((eff_target_mbps - mbps) / eff_target_mbps).clamp(0.0, 1.0);
    raw_score * (1.0 + SPEED_PENALTY_MAX_WEIGHT * deficit)
}

/// Execute dynamic speed floor gating, continuous bandwidth penalty, and untested-tail protection.
pub fn apply_speed_gate(
    candidates: &[SpeedCandidateInput],
    env_speed_mbps: f64,
    cfg: &SpeedGateConfig,
) -> SpeedGateOutcome {
    let positive_mbps: Vec<f64> = candidates
        .iter()
        .filter(|c| c.speed_tested && c.speed_ok)
        .filter_map(|c| c.mbps.filter(|m| m.is_finite() && *m > 0.0))
        .collect();

    let (eff_min, eff_target) = compute_effective_thresholds(&positive_mbps, env_speed_mbps, cfg);

    let mut tested_ok_pass = Vec::new();
    let mut tested_failed = Vec::new();
    let mut untested_raw = Vec::new();

    for c in candidates {
        if !c.speed_tested {
            untested_raw.push(c);
            continue;
        }
        let mbps_val = c.mbps.filter(|m| m.is_finite() && *m > 0.0);
        let passed_floor = c.speed_ok && mbps_val.is_some_and(|m| eff_min <= 0.0 || m >= eff_min);
        if passed_floor {
            tested_ok_pass.push((c, mbps_val.unwrap()));
        } else {
            tested_failed.push((c, mbps_val));
        }
    }

    let make_untested_tail = |untested: &[&SpeedCandidateInput], min_floor_score: f64| {
        let mut tail: Vec<ScoredCandidate> = untested
            .iter()
            .map(|c| ScoredCandidate {
                ip: c.ip,
                colo: c.colo.clone(),
                raw_score: c.raw_score,
                // Guarantee untested tail NEVER numerically undercuts any verified candidate
                final_score: c.raw_score.max(min_floor_score),
                warm_ms: c.warm_ms,
                cold_ms: c.cold_ms,
                tcp_ms: c.tcp_ms,
                tls_ms: c.tls_ms,
                mbps: None,
                speed_verified: false,
            })
            .collect();
        tail.sort_by(|a, b| a.raw_score.total_cmp(&b.raw_score));
        tail
    };

    // Case 1: At least one tested candidate cleared the dynamic speed floor
    if !tested_ok_pass.is_empty() {
        let rejected: Vec<RejectedCandidate> = tested_failed
            .iter()
            .map(|(c, mbps_opt)| {
                if c.speed_ok && mbps_opt.is_some() && eff_min > 0.0 {
                    RejectedCandidate {
                        ip: c.ip,
                        reason: format!(
                            "下载速度低于动态门槛（{:.2} Mbps < {:.2} Mbps）",
                            mbps_opt.unwrap(),
                            eff_min
                        ),
                        is_hard_error: false,
                    }
                } else {
                    RejectedCandidate {
                        ip: c.ip,
                        reason: format!(
                            "下载测速失败（{}）",
                            c.speed_error.as_deref().unwrap_or("Unknown")
                        ),
                        is_hard_error: true,
                    }
                }
            })
            .collect();

        let mut ranked: Vec<ScoredCandidate> = tested_ok_pass
            .into_iter()
            .map(|(c, mbps)| {
                let final_score = if cfg.bandwidth_priority {
                    c.raw_score
                } else {
                    compute_speed_adjusted_score(c.raw_score, mbps, eff_target)
                };
                ScoredCandidate {
                    ip: c.ip,
                    colo: c.colo.clone(),
                    raw_score: c.raw_score,
                    final_score,
                    warm_ms: c.warm_ms,
                    cold_ms: c.cold_ms,
                    tcp_ms: c.tcp_ms,
                    tls_ms: c.tls_ms,
                    mbps: Some(mbps),
                    speed_verified: true,
                }
            })
            .collect();

        sort_scored_candidates(&mut ranked, cfg.bandwidth_priority);

        let max_verified_score = ranked
            .iter()
            .map(|c| c.final_score)
            .fold(0.0_f64, f64::max);
        let tail = make_untested_tail(&untested_raw, max_verified_score + 1.0);

        return SpeedGateOutcome {
            eff_min_speed_mbps: eff_min,
            eff_target_mbps: eff_target,
            tested_passed: ranked,
            untested_tail: tail,
            rejected,
            used_fallback: false,
            all_speed_tests_failed: false,
        };
    }

    // Case 2: All tested candidates missed floor or errored
    if !tested_failed.is_empty() {
        let mut positive: Vec<(&SpeedCandidateInput, f64)> = Vec::new();
        let mut hard_rejected = Vec::new();

        for (c, mbps_opt) in tested_failed {
            if let (true, Some(mbps)) = (c.speed_ok, mbps_opt) {
                positive.push((c, mbps));
            } else {
                hard_rejected.push(RejectedCandidate {
                    ip: c.ip,
                    reason: format!(
                        "下载测速失败（{}）",
                        c.speed_error.as_deref().unwrap_or("Unknown")
                    ),
                    is_hard_error: true,
                });
            }
        }

        if !positive.is_empty() {
            // Degradation floor fallback: retain positive-speed tested nodes sorted by speed desc
            let mut ranked: Vec<ScoredCandidate> = positive
                .into_iter()
                .map(|(c, mbps)| {
                    let final_score = if cfg.bandwidth_priority {
                        c.raw_score
                    } else {
                        compute_speed_adjusted_score(c.raw_score, mbps, eff_target)
                    };
                    ScoredCandidate {
                        ip: c.ip,
                        colo: c.colo.clone(),
                        raw_score: c.raw_score,
                        final_score,
                        warm_ms: c.warm_ms,
                        cold_ms: c.cold_ms,
                        tcp_ms: c.tcp_ms,
                        tls_ms: c.tls_ms,
                        mbps: Some(mbps),
                        speed_verified: true,
                    }
                })
                .collect();

            ranked.sort_by(|a, b| {
                b.mbps
                    .unwrap_or(0.0)
                    .total_cmp(&a.mbps.unwrap_or(0.0))
                    .then_with(|| a.raw_score.total_cmp(&b.raw_score))
            });

            let max_verified_score = ranked
                .iter()
                .map(|c| c.final_score)
                .fold(0.0_f64, f64::max);
            let tail = make_untested_tail(&untested_raw, max_verified_score + 1.0);

            return SpeedGateOutcome {
                eff_min_speed_mbps: eff_min,
                eff_target_mbps: eff_target,
                tested_passed: ranked,
                untested_tail: tail,
                rejected: hard_rejected,
                used_fallback: true,
                all_speed_tests_failed: false,
            };
        }

        // All speed tests outright failed -> fall back to pure latency order across all candidates
        let mut fallback_all: Vec<ScoredCandidate> = candidates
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
                mbps: None,
                speed_verified: false,
            })
            .collect();
        fallback_all.sort_by(|a, b| a.raw_score.total_cmp(&b.raw_score));

        return SpeedGateOutcome {
            eff_min_speed_mbps: eff_min,
            eff_target_mbps: eff_target,
            tested_passed: Vec::new(),
            untested_tail: fallback_all,
            rejected: hard_rejected,
            used_fallback: true,
            all_speed_tests_failed: true,
        };
    }

    // Case 3: No candidates were speed-tested at all
    let unchanged = make_untested_tail(&untested_raw, 0.0);
    SpeedGateOutcome {
        eff_min_speed_mbps: eff_min,
        eff_target_mbps: eff_target,
        tested_passed: Vec::new(),
        untested_tail: unchanged,
        rejected: Vec::new(),
        used_fallback: false,
        all_speed_tests_failed: false,
    }
}

fn sort_scored_candidates(list: &mut [ScoredCandidate], bandwidth_priority: bool) {
    list.sort_by(|a, b| {
        if bandwidth_priority {
            b.mbps
                .unwrap_or(0.0)
                .total_cmp(&a.mbps.unwrap_or(0.0))
                .then_with(|| a.final_score.total_cmp(&b.final_score))
        } else {
            a.final_score
                .total_cmp(&b.final_score)
                .then_with(|| b.mbps.unwrap_or(0.0).total_cmp(&a.mbps.unwrap_or(0.0)))
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    fn mk(octet: u8, raw_score: f64, tested: bool, mbps: Option<f64>) -> SpeedCandidateInput {
        SpeedCandidateInput {
            ip: IpAddr::V4(Ipv4Addr::new(104, 16, 1, octet)),
            colo: Some("HKG".into()),
            raw_score,
            warm_ms: raw_score,
            cold_ms: 400.0,
            tcp_ms: Some(40.0),
            tls_ms: Some(100.0),
            speed_tested: tested,
            speed_ok: mbps.is_some(),
            mbps,
            speed_error: if tested && mbps.is_none() {
                Some("timeout".into())
            } else {
                None
            },
        }
    }

    #[test]
    fn dynamic_thresholds_adapt_between_daytime_and_evening_congestion() {
        let cfg = SpeedGateConfig::default(); // min=4.0, target=10.0

        // Daytime: speeds 10..20 Mbps -> eff_min pinned at 4.0, eff_target pinned at 10.0
        let (min_d, tgt_d) = compute_effective_thresholds(&[10.0, 12.0, 15.0, 18.0, 20.0], 14.0, &cfg);
        assert_eq!(min_d, 4.0);
        assert_eq!(tgt_d, 10.0);

        // Evening congestion: speeds 1.8..4.8 Mbps (median=2.6, p75=4.2) -> eff_min=1.3, eff_target=4.2
        let (min_e, tgt_e) = compute_effective_thresholds(&[1.8, 2.2, 2.6, 4.2, 4.8], 3.0, &cfg);
        assert!((min_e - 1.3).abs() < 1e-6);
        assert!((tgt_e - 4.2).abs() < 1e-6);

        // Severe congestion: median=1.2 -> floor holds at 1.0, target holds at 4.0
        let (min_s, tgt_s) = compute_effective_thresholds(&[0.8, 1.2, 1.5], 1.2, &cfg);
        assert_eq!(min_s, 1.0);
        assert_eq!(tgt_s, 4.0);
    }

    #[test]
    fn evening_scarce_high_speed_node_beats_slow_nodes_with_zero_penalty() {
        let cfg = SpeedGateConfig::default();
        // Evening round: median ~ 2.4 Mbps, p75 ~ 5.0 Mbps
        // Node 1: raw=140, 2.0 Mbps -> penalized
        // Node 2: raw=155, 11.0 Mbps -> 0% penalty -> WINS!
        let cands = vec![
            mk(1, 140.0, true, Some(2.0)),
            mk(2, 155.0, true, Some(11.0)),
            mk(3, 150.0, true, Some(2.4)),
            mk(4, 160.0, true, Some(2.2)),
            mk(5, 165.0, true, Some(5.0)),
        ];
        let out = apply_speed_gate(&cands, 3.0, &cfg);
        assert_eq!(out.tested_passed[0].ip, IpAddr::V4(Ipv4Addr::new(104, 16, 1, 2)));
        assert!((out.tested_passed[0].final_score - 155.0).abs() < 1e-6);
    }

    #[test]
    fn untested_tail_never_overtakes_verified_candidates() {
        let cfg = SpeedGateConfig::default();
        // Node 1 tested at 5.0 Mbps (< 10 target -> penalized from 100 to 122.5)
        // Node 2 tested at 1.0 Mbps (below daytime floor 4.0 -> rejected, soft error!)
        // Node 3 UNTESTED with raw_score = 110 (< 122.5!) — MUST NOT beat Node 1!
        let cands = vec![
            mk(1, 100.0, true, Some(5.0)),
            mk(2, 102.0, true, Some(1.0)),
            mk(3, 104.0, true, Some(12.0)),
            mk(4, 106.0, true, Some(14.0)),
            mk(5, 108.0, true, Some(15.0)),
            mk(6, 110.0, false, None), // untested tail!
        ];
        let out = apply_speed_gate(&cands, 12.0, &cfg);

        // Node 2 was rejected due to low speed, NOT a hard network error
        assert_eq!(out.rejected.len(), 1);
        assert_eq!(out.rejected[0].ip, IpAddr::V4(Ipv4Addr::new(104, 16, 1, 2)));
        assert!(!out.rejected[0].is_hard_error);

        // All 4 verified winners come strictly before untested node 6
        assert_eq!(out.tested_passed.len(), 4);
        assert_eq!(out.untested_tail.len(), 1);
        assert_eq!(out.untested_tail[0].ip, IpAddr::V4(Ipv4Addr::new(104, 16, 1, 6)));
        assert!(!out.untested_tail[0].speed_verified);
        let max_verified = out
            .tested_passed
            .iter()
            .map(|c| c.final_score)
            .fold(0.0_f64, f64::max);
        assert!(out.untested_tail[0].final_score > max_verified);
    }
}
