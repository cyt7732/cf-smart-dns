use crate::probe::ProbeStats;
use crate::strategy::analyze_samples;

#[derive(Debug, Clone, PartialEq)]
pub struct ProbeScoreResult {
    pub cold_ms: f64,
    pub cold_succeeded: bool,
    pub warm_ms: f64,
    pub cv_warm: f64,
    pub loss_rate: f64,
    pub score: f64,
    pub valid: bool,
}

/// Unified probe scorer (Spec §3.4):
/// `Score = Median(warm) * (1 + CV_warm) * (1 + LossRate)`
/// Cold-start latency is recorded for observation only and never affects ranking.
pub struct ProbeScore;

impl ProbeScore {
    pub fn compute(stats: &ProbeStats) -> ProbeScoreResult {
        let loss_rate = if stats.total > 0 {
            1.0 - (stats.success as f64 / stats.total as f64)
        } else {
            1.0
        };

        if stats.warm_ms.is_empty() {
            let fallback = if stats.cold_succeeded && stats.cold_ms > 0.0 {
                stats.cold_ms
            } else {
                0.0
            };
            return ProbeScoreResult {
                cold_ms: stats.cold_ms,
                cold_succeeded: stats.cold_succeeded,
                warm_ms: fallback,
                cv_warm: 0.0,
                loss_rate,
                score: if fallback > 0.0 {
                    fallback * (1.0 + loss_rate)
                } else {
                    0.0
                },
                valid: fallback > 0.0,
            };
        }

        let (med, cv) = analyze_samples(&stats.warm_ms);
        ProbeScoreResult {
            cold_ms: stats.cold_ms,
            cold_succeeded: stats.cold_succeeded,
            warm_ms: med,
            cv_warm: cv,
            loss_rate,
            score: med * (1.0 + cv) * (1.0 + loss_rate),
            valid: med > 0.0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_exact_warm_score_ignoring_cold_latency() {
        let stats = ProbeStats {
            success: 5,
            total: 5,
            cold_succeeded: true,
            cold_ms: 1500.0, // high cold start should NOT affect warm score
            tcp_ms: Some(45.0),
            tls_ms: Some(250.0),
            ttfb_ms: Some(1205.0),
            warm_ms: vec![100.0, 100.0, 100.0, 100.0],
            colo: Some("HKG".into()),
            error: None,
            skip_node: false,
            should_backoff: false,
        };
        let res = ProbeScore::compute(&stats);
        assert!(res.valid);
        assert_eq!(res.warm_ms, 100.0);
        assert_eq!(res.cv_warm, 0.0);
        assert_eq!(res.loss_rate, 0.0);
        assert!((res.score - 100.0).abs() < 1e-9);
        assert_eq!(res.cold_ms, 1500.0);
    }

    #[test]
    fn penalizes_jitter_and_packet_loss() {
        // 4/5 success -> loss_rate = 0.2; warm = [80, 100, 120] -> med = 100, mean = 100, std = sqrt(800/3)
        let stats = ProbeStats {
            success: 4,
            total: 5,
            cold_succeeded: true,
            cold_ms: 420.0,
            tcp_ms: Some(40.0),
            tls_ms: Some(120.0),
            ttfb_ms: Some(260.0),
            warm_ms: vec![80.0, 100.0, 120.0],
            colo: Some("NRT".into()),
            error: None,
            skip_node: false,
            should_backoff: false,
        };
        let res = ProbeScore::compute(&stats);
        let expected_cv = (800.0_f64 / 3.0).sqrt() / 100.0;
        let expected_score = 100.0 * (1.0 + expected_cv) * 1.2;
        assert!((res.cv_warm - expected_cv).abs() < 1e-9);
        assert!((res.loss_rate - 0.2).abs() < 1e-9);
        assert!((res.score - expected_score).abs() < 1e-9);
    }

    #[test]
    fn empty_warm_falls_back_to_cold_or_invalid() {
        let dead = ProbeStats::failed(5, "timeout", false, false);
        assert!(!ProbeScore::compute(&dead).valid);

        let cold_only = ProbeStats {
            success: 1,
            total: 5,
            cold_succeeded: true,
            cold_ms: 400.0,
            tcp_ms: Some(50.0),
            tls_ms: Some(150.0),
            ttfb_ms: Some(200.0),
            warm_ms: vec![],
            colo: None,
            error: None,
            skip_node: false,
            should_backoff: false,
        };
        let res = ProbeScore::compute(&cold_only);
        assert!(res.valid);
        assert!((res.score - 400.0 * 1.8).abs() < 1e-9);
    }
}
