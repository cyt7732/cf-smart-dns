use std::net::IpAddr;

use crate::strategy::median;
use crate::strategy::regime::Regime;

/// Main-loop cross-colo (or unknown colo) switch guard parameters per regime (Spec §3.2).
pub const NORMAL_IMPROVE_RATIO: f64 = 0.15;
pub const NORMAL_MIN_DROP_PTS: f64 = 20.0;

pub const DEGRADED_IMPROVE_RATIO: f64 = 0.20;
pub const DEGRADED_MIN_DROP_PTS: f64 = 35.0;

/// Main-loop same-colo anti-winner's-curse switch guard parameters (v1.1).
pub const SAME_COLO_NORMAL_IMPROVE_RATIO: f64 = 0.25;
pub const SAME_COLO_NORMAL_MIN_DROP_PTS: f64 = 35.0;

pub const SAME_COLO_DEGRADED_IMPROVE_RATIO: f64 = 0.35;
pub const SAME_COLO_DEGRADED_MIN_DROP_PTS: f64 = 60.0;

pub const TAIL_RANK_FRACTION: f64 = 2.0 / 3.0;

/// Health monitor steady-state threshold parameters (Spec §3.2).
pub const HEALTH_MIN_SLOW_THRESHOLD_MS: f64 = 220.0;
pub const HEALTH_ENV_MULTIPLIER: f64 = 1.8;

/// Quick-switch requires best seed warm latency to be at least 25% faster (Spec §3.3),
/// and <= effective threshold unless current IP exceeds 1.5x effective threshold.
pub const QUICK_SWITCH_MIN_IMPROVE_RATIO: f64 = 0.25;
pub const QUICK_SWITCH_SEVERE_OUTLIER_MULTIPLIER: f64 = 1.5;

#[derive(Debug, Clone)]
pub struct SwitchEvalInput {
    pub current_ip: Option<IpAddr>,
    pub current_colo: Option<String>,
    pub current_baseline_score: f64,
    pub candidate_ip: IpAddr,
    pub candidate_colo: Option<String>,
    pub candidate_score: f64,
    /// 1-based rank of current IP in the round's passed list (`None` if missing/failed).
    pub current_rank: Option<usize>,
    /// Whether current IP was actually tested in this round.
    pub current_was_tested: bool,
    pub candidate_count: usize,
    pub current_round_score: Option<f64>,
    pub regime: Regime,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwitchDecision {
    pub should_switch: bool,
    pub reason: String,
}

/// Regime-aware main-loop switch guard (Spec §3.2):
/// - Normal: improvement >= 15% AND score drop >= 20
/// - Degraded: improvement >= 20% AND score drop >= 35
/// - Tail 1/3 or hard failure always switches immediately.
pub fn evaluate_switch(input: &SwitchEvalInput) -> SwitchDecision {
    let Some(cur_ip) = input.current_ip else {
        return SwitchDecision {
            should_switch: true,
            reason: "首次分配".to_string(),
        };
    };

    if cur_ip == input.candidate_ip {
        return SwitchDecision {
            should_switch: false,
            reason: "候选与当前相同".to_string(),
        };
    }

    if !input.current_was_tested && input.current_rank.is_none() {
        return SwitchDecision {
            should_switch: false,
            reason: format!("当前 IP {cur_ip} 为本轮途中快速切换上线，未在本轮精测中失败，保持不变"),
        };
    }

    let Some(rank) = input.current_rank else {
        return SwitchDecision {
            should_switch: true,
            reason: "当前 IP 本轮测试失败，切换到第 1 名".to_string(),
        };
    };

    let tail_threshold = ((input.candidate_count as f64 * TAIL_RANK_FRACTION).ceil() as usize).max(3);
    if input.candidate_count > 0 && rank > tail_threshold {
        return SwitchDecision {
            should_switch: true,
            reason: format!(
                "当前 IP 排名第 {rank}/{}（后 1/3），切换到第 1 名",
                input.candidate_count
            ),
        };
    }

    let is_same_colo = match (
        input
            .current_colo
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty()),
        input
            .candidate_colo
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty()),
    ) {
        (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
        _ => false,
    };

    let (min_ratio, min_drop) = match (input.regime, is_same_colo) {
        (Regime::Normal, false) => (NORMAL_IMPROVE_RATIO, NORMAL_MIN_DROP_PTS),
        (Regime::Normal, true) => (SAME_COLO_NORMAL_IMPROVE_RATIO, SAME_COLO_NORMAL_MIN_DROP_PTS),
        (Regime::Degraded, false) => (DEGRADED_IMPROVE_RATIO, DEGRADED_MIN_DROP_PTS),
        (Regime::Degraded, true) => (
            SAME_COLO_DEGRADED_IMPROVE_RATIO,
            SAME_COLO_DEGRADED_MIN_DROP_PTS,
        ),
    };
    let colo_tag = if is_same_colo { "[同机房]" } else { "" };

    let baseline = input
        .current_round_score
        .filter(|s| *s > 0.0)
        .unwrap_or(input.current_baseline_score);

    if baseline > 0.0 && input.candidate_score > 0.0 {
        let drop_pts = baseline - input.candidate_score;
        let improve_ratio = drop_pts / baseline;
        if improve_ratio >= min_ratio && drop_pts >= min_drop {
            return SwitchDecision {
                should_switch: true,
                reason: format!(
                    "[{}]{colo_tag} 第 1 名显著更优（当前 {:.1} → 候选 {:.1}，降幅 {:.1}% / -{:.1} 分，门槛 ≥{:.0}% 且 ≥{:.0} 分）",
                    input.regime.label_zh(),
                    baseline,
                    input.candidate_score,
                    improve_ratio * 100.0,
                    drop_pts,
                    min_ratio * 100.0,
                    min_drop
                ),
            };
        }

        return SwitchDecision {
            should_switch: false,
            reason: format!(
                "[{}]{colo_tag} 当前 IP 排名第 {rank}/{}，提升不足（当前 {:.1} vs 候选 {:.1}，降幅 {:.1}% / -{:.1} 分，需 ≥{:.0}% 且 ≥{:.0} 分）",
                input.regime.label_zh(),
                input.candidate_count,
                baseline,
                input.candidate_score,
                improve_ratio * 100.0,
                drop_pts,
                min_ratio * 100.0,
                min_drop
            ),
        };
    }

    SwitchDecision {
        should_switch: false,
        reason: format!("当前 IP 排名第 {rank}/{}，基准分无效，保持不变", input.candidate_count),
    }
}

/// Dynamic steady-state slow threshold for background health monitoring (Spec §3.2):
/// `max(220ms, env_warm_ms * 1.8)`
pub fn compute_health_slow_threshold(env_warm_ms: f64) -> f64 {
    let base = if env_warm_ms.is_finite() && env_warm_ms > 0.0 {
        env_warm_ms
    } else {
        110.0
    };
    HEALTH_MIN_SLOW_THRESHOLD_MS.max(base * HEALTH_ENV_MULTIPLIER)
}

#[derive(Debug, Clone)]
pub struct SeedQuickProbe {
    pub ip: IpAddr,
    pub colo: Option<String>,
    pub warm_ms: f64,
    pub cold_ms: f64,
    pub score: f64,
    pub mbps: Option<f64>,
}

#[derive(Debug, Clone)]
pub enum QuickSwitchDecision {
    Switch {
        target: SeedQuickProbe,
        cohort_warm_median: f64,
        reason: String,
    },
    /// All 5 seeds are also slow (best seed < 25% faster) -> network-wide degradation, skip DNS switch!
    NetworkDegradedSkip {
        cohort_warm_median: f64,
        best_seed_ip: IpAddr,
        best_seed_warm_ms: f64,
        current_warm_ms: f64,
    },
    SkipNoHealthySeeds,
}

/// 5-seed live small-cohort quick-switch decision (Spec §3.3 + v1.1 threshold guard).
/// When `!current_hard_failed`, requires both `improve >= 25%` AND (`best.warm_ms <= eff_threshold_ms`
/// OR `current_warm_ms > eff_threshold_ms * 1.5` severe outlier relief).
pub fn evaluate_quick_switch(
    current_hard_failed: bool,
    current_warm_ms: Option<f64>,
    seed_probes: &[SeedQuickProbe],
    eff_threshold_ms: f64,
) -> QuickSwitchDecision {
    if seed_probes.is_empty() {
        return QuickSwitchDecision::SkipNoHealthySeeds;
    }

    let mut sorted = seed_probes.to_vec();
    sorted.sort_by(|a, b| {
        a.warm_ms
            .total_cmp(&b.warm_ms)
            .then_with(|| a.score.total_cmp(&b.score))
    });
    let best = sorted[0].clone();
    let warm_vals: Vec<f64> = sorted.iter().map(|s| s.warm_ms).collect();
    let cohort_warm_median = median(&warm_vals).unwrap_or(best.warm_ms);

    if current_hard_failed {
        return QuickSwitchDecision::Switch {
            reason: format!(
                "当前 IP 硬断连，快切至最优种子 {}（稳态 {:.1}ms，评分 {:.1}）",
                best.ip, best.warm_ms, best.score
            ),
            target: best,
            cohort_warm_median,
        };
    }

    let Some(cur_ms) = current_warm_ms.filter(|m| *m > 0.0) else {
        return QuickSwitchDecision::Switch {
            reason: format!(
                "当前 IP 无有效稳态样本，快切至最优种子 {}（稳态 {:.1}ms）",
                best.ip, best.warm_ms
            ),
            target: best,
            cohort_warm_median,
        };
    };

    let eff_thresh = if eff_threshold_ms.is_finite() && eff_threshold_ms > 0.0 {
        eff_threshold_ms
    } else {
        HEALTH_MIN_SLOW_THRESHOLD_MS
    };
    let improve = (cur_ms - best.warm_ms) / cur_ms;
    let within_threshold = best.warm_ms <= eff_thresh;
    let severe_outlier = cur_ms > eff_thresh * QUICK_SWITCH_SEVERE_OUTLIER_MULTIPLIER;

    if improve >= QUICK_SWITCH_MIN_IMPROVE_RATIO && (within_threshold || severe_outlier) {
        let reason = if within_threshold {
            format!(
                "单点偏慢，种子 {} 稳态 {:.1}ms（≤阈值 {:.0}ms）较当前 {:.1}ms 快 {:.1}%（≥25%）",
                best.ip,
                best.warm_ms,
                eff_thresh,
                cur_ms,
                improve * 100.0
            )
        } else {
            format!(
                "当前严重偏慢（{:.1}ms > 1.5×阈值 {:.0}ms），紧急减损快切至种子 {}（稳态 {:.1}ms，快 {:.1}%）",
                cur_ms,
                eff_thresh,
                best.ip,
                best.warm_ms,
                improve * 100.0
            )
        };
        QuickSwitchDecision::Switch {
            reason,
            target: best,
            cohort_warm_median,
        }
    } else {
        QuickSwitchDecision::NetworkDegradedSkip {
            cohort_warm_median,
            best_seed_ip: best.ip,
            best_seed_warm_ms: best.warm_ms,
            current_warm_ms: cur_ms,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    fn ip(last: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(104, 16, 1, last))
    }

    #[test]
    fn normal_regime_blocks_small_early_morning_jitter_but_allows_real_improvement() {
        // 105 -> 93 is 11.4% and -12 pts -> BLOCKED
        let jitter = evaluate_switch(&SwitchEvalInput {
            current_ip: Some(ip(1)),
            current_colo: Some("SIN".into()),
            current_baseline_score: 105.0,
            candidate_ip: ip(2),
            candidate_colo: Some("NRT".into()),
            candidate_score: 93.0,
            current_rank: Some(2),
            current_was_tested: true,
            candidate_count: 10,
            current_round_score: Some(105.0),
            regime: Regime::Normal,
        });
        assert!(!jitter.should_switch);

        // 105 -> 88 is 16.2% (>15%) but only -17 pts (<20) -> BLOCKED by absolute drop guard!
        let small_abs = evaluate_switch(&SwitchEvalInput {
            current_ip: Some(ip(1)),
            current_colo: Some("SIN".into()),
            current_baseline_score: 105.0,
            candidate_ip: ip(2),
            candidate_colo: Some("NRT".into()),
            candidate_score: 88.0,
            current_rank: Some(2),
            current_was_tested: true,
            candidate_count: 10,
            current_round_score: Some(105.0),
            regime: Regime::Normal,
        });
        assert!(!small_abs.should_switch);

        // Cross-colo 140 -> 115 is 17.9% (>=15%) AND -25 pts (>=20) -> SWITCH!
        let real = evaluate_switch(&SwitchEvalInput {
            current_ip: Some(ip(1)),
            current_colo: Some("SIN".into()),
            current_baseline_score: 140.0,
            candidate_ip: ip(2),
            candidate_colo: Some("NRT".into()),
            candidate_score: 115.0,
            current_rank: Some(3),
            current_was_tested: true,
            candidate_count: 10,
            current_round_score: Some(140.0),
            regime: Regime::Normal,
        });
        assert!(real.should_switch);
        assert!(!real.reason.contains("[同机房]"));
    }

    #[test]
    fn degraded_regime_requires_20pct_and_35pts_unless_tail_or_failed() {
        // Cross-colo 200 -> 165 is 17.5% (<20%) and -35 -> BLOCKED in Degraded
        let blocked = evaluate_switch(&SwitchEvalInput {
            current_ip: Some(ip(1)),
            current_colo: Some("SIN".into()),
            current_baseline_score: 200.0,
            candidate_ip: ip(2),
            candidate_colo: Some("NRT".into()),
            candidate_score: 165.0,
            current_rank: Some(4),
            current_was_tested: true,
            candidate_count: 10,
            current_round_score: Some(200.0),
            regime: Regime::Degraded,
        });
        assert!(!blocked.should_switch);

        // Cross-colo 220 -> 170 is 22.7% (>=20%) AND -50 (>=35) -> SWITCH!
        let allowed = evaluate_switch(&SwitchEvalInput {
            current_ip: Some(ip(1)),
            current_colo: Some("SIN".into()),
            current_baseline_score: 220.0,
            candidate_ip: ip(2),
            candidate_colo: Some("NRT".into()),
            candidate_score: 170.0,
            current_rank: Some(4),
            current_was_tested: true,
            candidate_count: 10,
            current_round_score: Some(220.0),
            regime: Regime::Degraded,
        });
        assert!(allowed.should_switch);

        // Tail 1/3 (rank 8/10 > 7) -> SWITCH immediately even for same-colo in Degraded
        let tail = evaluate_switch(&SwitchEvalInput {
            current_ip: Some(ip(1)),
            current_colo: Some("NRT".into()),
            current_baseline_score: 200.0,
            candidate_ip: ip(2),
            candidate_colo: Some("NRT".into()),
            candidate_score: 185.0,
            current_rank: Some(8),
            current_was_tested: true,
            candidate_count: 10,
            current_round_score: Some(200.0),
            regime: Regime::Degraded,
        });
        assert!(tail.should_switch);
    }

    #[test]
    fn same_colo_guard_enforces_stricter_thresholds_in_normal_and_degraded() {
        // Normal same-colo (case-insensitive NRT == nrt): 140 -> 110 is 21.4% / -30 pts -> BLOCKED (needs >=25% & >=35)
        let norm_blocked = evaluate_switch(&SwitchEvalInput {
            current_ip: Some(ip(1)),
            current_colo: Some("NRT".into()),
            current_baseline_score: 140.0,
            candidate_ip: ip(2),
            candidate_colo: Some("nrt".into()),
            candidate_score: 110.0,
            current_rank: Some(3),
            current_was_tested: true,
            candidate_count: 10,
            current_round_score: Some(140.0),
            regime: Regime::Normal,
        });
        assert!(!norm_blocked.should_switch);
        assert!(norm_blocked.reason.contains("[同机房]"));

        // Normal same-colo: 150 -> 110 is 26.7% (>=25%) AND -40 pts (>=35) -> SWITCH!
        let norm_ok = evaluate_switch(&SwitchEvalInput {
            current_ip: Some(ip(1)),
            current_colo: Some("NRT".into()),
            current_baseline_score: 150.0,
            candidate_ip: ip(2),
            candidate_colo: Some("NRT".into()),
            candidate_score: 110.0,
            current_rank: Some(3),
            current_was_tested: true,
            candidate_count: 10,
            current_round_score: Some(150.0),
            regime: Regime::Normal,
        });
        assert!(norm_ok.should_switch);
        assert!(norm_ok.reason.contains("[同机房]"));

        // Degraded same-colo: 220 -> 165 is 25% (<35%) and -55 (<60) -> BLOCKED
        let deg_blocked = evaluate_switch(&SwitchEvalInput {
            current_ip: Some(ip(1)),
            current_colo: Some("NRT".into()),
            current_baseline_score: 220.0,
            candidate_ip: ip(2),
            candidate_colo: Some("NRT".into()),
            candidate_score: 165.0,
            current_rank: Some(3),
            current_was_tested: true,
            candidate_count: 10,
            current_round_score: Some(220.0),
            regime: Regime::Degraded,
        });
        assert!(!deg_blocked.should_switch);
        assert!(deg_blocked.reason.contains("[同机房]"));

        // Degraded same-colo: 220 -> 140 is 36.4% (>=35%) AND -80 pts (>=60) -> SWITCH!
        let deg_ok = evaluate_switch(&SwitchEvalInput {
            current_ip: Some(ip(1)),
            current_colo: Some("NRT".into()),
            current_baseline_score: 220.0,
            candidate_ip: ip(2),
            candidate_colo: Some("NRT".into()),
            candidate_score: 140.0,
            current_rank: Some(3),
            current_was_tested: true,
            candidate_count: 10,
            current_round_score: Some(220.0),
            regime: Regime::Degraded,
        });
        assert!(deg_ok.should_switch);
        assert!(deg_ok.reason.contains("[同机房]"));
    }

    #[test]
    fn health_threshold_and_5seed_quick_switch_distinguish_single_fault_vs_global_degradation() {
        assert!((compute_health_slow_threshold(110.0) - 220.0).abs() < 1e-6);
        assert!((compute_health_slow_threshold(220.0) - 396.0).abs() < 1e-6);

        // All 5 seeds also slow (~240-260ms vs current 280ms: best is only 14% faster < 25%) -> skip & report global degradation
        let slow_seeds: Vec<SeedQuickProbe> = [240.0, 245.0, 250.0, 255.0, 260.0]
            .iter()
            .enumerate()
            .map(|(i, &w)| SeedQuickProbe {
                ip: ip(i as u8 + 10),
                colo: Some("HKG".into()),
                warm_ms: w,
                cold_ms: 520.0,
                score: w * 1.05,
                mbps: Some(3.0),
            })
            .collect();
        match evaluate_quick_switch(false, Some(280.0), &slow_seeds, 450.0) {
            QuickSwitchDecision::NetworkDegradedSkip {
                cohort_warm_median, ..
            } => {
                assert!((cohort_warm_median - 250.0).abs() < 1e-6);
            }
            other => panic!("expected NetworkDegradedSkip, got {other:?}"),
        }

        // Single-IP degradation: current is 320ms while best seed is 120ms (62.5% faster >= 25%) -> Switch with real score!
        let healthy_seeds = vec![SeedQuickProbe {
            ip: ip(20),
            colo: Some("HKG".into()),
            warm_ms: 120.0,
            cold_ms: 410.0,
            score: 128.4,
            mbps: Some(15.0),
        }];
        match evaluate_quick_switch(false, Some(320.0), &healthy_seeds, 220.0) {
            QuickSwitchDecision::Switch { target, .. } => {
                assert_eq!(target.ip, ip(20));
                assert!((target.score - 128.4).abs() < 1e-6);
            }
            other => panic!("expected Switch, got {other:?}"),
        }

        // Evening ramp-up boundary: best seed is 230ms (> eff_threshold 220ms) and current is 310ms
        // (25.8% faster >= 25%, BUT current 310ms <= 220*1.5=330ms) -> BLOCKED as NetworkDegradedSkip!
        let over_thresh_seed = vec![SeedQuickProbe {
            ip: ip(21),
            colo: Some("SIN".into()),
            warm_ms: 230.0,
            cold_ms: 480.0,
            score: 245.0,
            mbps: Some(6.0),
        }];
        match evaluate_quick_switch(false, Some(310.0), &over_thresh_seed, 220.0) {
            QuickSwitchDecision::NetworkDegradedSkip { best_seed_ip, .. } => {
                assert_eq!(best_seed_ip, ip(21));
            }
            other => panic!("expected NetworkDegradedSkip for over-threshold target, got {other:?}"),
        }

        // Severe outlier relief: current is 500ms (> 220*1.5=330ms), best seed 230ms -> emergency Switch allowed!
        match evaluate_quick_switch(false, Some(500.0), &over_thresh_seed, 220.0) {
            QuickSwitchDecision::Switch { target, .. } => {
                assert_eq!(target.ip, ip(21));
            }
            other => panic!("expected emergency Switch for severe outlier, got {other:?}"),
        }
    }
}
