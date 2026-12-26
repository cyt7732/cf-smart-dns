use serde::{Deserialize, Serialize};

use crate::strategy::median;

/// Short-period EMA smoothing factor calibrated on 400 live rounds (Spec §3.1).
pub const REGIME_EMA_ALPHA: f64 = 0.5;
/// Normal -> Degraded trigger thresholds.
pub const DEGRADED_ENTER_WARM_MS: f64 = 150.0;
pub const DEGRADED_ENTER_SPEED_MBPS: f64 = 6.0;
/// Degraded -> Normal recovery thresholds (with hysteresis band).
pub const NORMAL_RECOVER_WARM_MS: f64 = 130.0;
pub const NORMAL_RECOVER_SPEED_MBPS: f64 = 8.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Regime {
    Normal,
    Degraded,
}

impl Regime {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Degraded => "degraded",
        }
    }

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Normal => "平稳态",
            Self::Degraded => "劣化态",
        }
    }

    pub fn from_db_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "degraded" => Self::Degraded,
            _ => Self::Normal,
        }
    }
}

#[derive(Debug, Clone)]
pub struct RegimeEngine {
    pub regime: Regime,
    pub env_warm_ms: f64,
    pub env_speed_mbps: f64,
    pub regime_since: i64,
    seeded_warm: bool,
    seeded_speed: bool,
}

#[derive(Debug, Clone)]
pub struct RegimeUpdate {
    pub previous: Regime,
    pub current: Regime,
    pub transitioned: bool,
    pub env_warm_ms: f64,
    pub env_speed_mbps: f64,
    pub round_warm_top5: Option<f64>,
    pub round_speed_med: Option<f64>,
}

impl RegimeEngine {
    /// Create a fresh engine (first observation initializes EMA without cold-start bias).
    pub fn new(now_ts: i64) -> Self {
        Self {
            regime: Regime::Normal,
            env_warm_ms: 110.0,
            env_speed_mbps: 12.0,
            regime_since: now_ts,
            seeded_warm: false,
            seeded_speed: false,
        }
    }

    /// Restore engine from persisted SQLite `runtime_state`.
    pub fn from_persisted(
        regime: Regime,
        env_warm_ms: f64,
        env_speed_mbps: f64,
        regime_since: i64,
    ) -> Self {
        Self {
            regime,
            env_warm_ms: if env_warm_ms > 0.0 { env_warm_ms } else { 110.0 },
            env_speed_mbps: if env_speed_mbps > 0.0 {
                env_speed_mbps
            } else {
                12.0
            },
            regime_since,
            seeded_warm: true,
            seeded_speed: true,
        }
    }

    /// Update regime from a full selection round's cohort samples (no clock rules!).
    /// - `passed_warm_ms`: warm latencies of HTTP-passed candidates (Top-5 median used).
    /// - `tested_mbps`: positive download speeds from speed-tested candidates (median used).
    pub fn update_from_round(
        &mut self,
        passed_warm_ms: &[f64],
        tested_mbps: &[f64],
        now_ts: i64,
    ) -> RegimeUpdate {
        let mut sorted_warm: Vec<f64> = passed_warm_ms
            .iter()
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
            .collect();
        sorted_warm.sort_by(|a, b| a.total_cmp(b));
        let top5_slice = &sorted_warm[..sorted_warm.len().min(5)];
        let round_warm_top5 = median(top5_slice);

        let pos_speeds: Vec<f64> = tested_mbps
            .iter()
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
            .collect();
        let round_speed_med = median(&pos_speeds);

        if let Some(w) = round_warm_top5 {
            self.env_warm_ms = if self.seeded_warm {
                (1.0 - REGIME_EMA_ALPHA) * self.env_warm_ms + REGIME_EMA_ALPHA * w
            } else {
                self.seeded_warm = true;
                w
            };
        }

        if let Some(s) = round_speed_med {
            self.env_speed_mbps = if self.seeded_speed {
                (1.0 - REGIME_EMA_ALPHA) * self.env_speed_mbps + REGIME_EMA_ALPHA * s
            } else {
                self.seeded_speed = true;
                s
            };
        }

        self.evaluate_transition(now_ts, round_warm_top5, round_speed_med)
    }

    /// Proactive degradation sensing from health quick-switch 5-seed small cohort (Spec §3.3).
    /// Writes the 5-seed median warm latency directly into `env_warm_ms` so sudden global
    /// congestion is sensed immediately without waiting for the next hourly selection round.
    pub fn update_from_health_cohort(
        &mut self,
        seed_warm_ms: &[f64],
        now_ts: i64,
    ) -> RegimeUpdate {
        let valid: Vec<f64> = seed_warm_ms
            .iter()
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
            .collect();
        let cohort_med = median(&valid);
        if let Some(med) = cohort_med {
            self.env_warm_ms = med;
            self.seeded_warm = true;
        }
        self.evaluate_transition(now_ts, cohort_med, None)
    }

    fn evaluate_transition(
        &mut self,
        now_ts: i64,
        round_warm_top5: Option<f64>,
        round_speed_med: Option<f64>,
    ) -> RegimeUpdate {
        let previous = self.regime;
        let next = match previous {
            Regime::Normal => {
                if self.env_warm_ms >= DEGRADED_ENTER_WARM_MS
                    || self.env_speed_mbps < DEGRADED_ENTER_SPEED_MBPS
                {
                    Regime::Degraded
                } else {
                    Regime::Normal
                }
            }
            Regime::Degraded => {
                if self.env_warm_ms <= NORMAL_RECOVER_WARM_MS
                    && self.env_speed_mbps >= NORMAL_RECOVER_SPEED_MBPS
                {
                    Regime::Normal
                } else {
                    Regime::Degraded
                }
            }
        };

        let transitioned = next != previous;
        if transitioned {
            self.regime = next;
            self.regime_since = now_ts;
        }

        RegimeUpdate {
            previous,
            current: self.regime,
            transitioned,
            env_warm_ms: self.env_warm_ms,
            env_speed_mbps: self.env_speed_mbps,
            round_warm_top5,
            round_speed_med,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enters_degraded_and_holds_hysteresis_without_oscillation() {
        let mut eng = RegimeEngine::new(1000);

        // Daytime baseline: warm top-5 median = 100ms, speed = 15 Mbps -> Normal
        let u1 = eng.update_from_round(&[95.0, 98.0, 100.0, 102.0, 105.0, 180.0], &[14.0, 15.0, 16.0], 1100);
        assert_eq!(u1.current, Regime::Normal);
        assert!(!u1.transitioned);
        assert!((u1.env_warm_ms - 100.0).abs() < 1e-6);

        // Sudden evening congestion: warm jumps to 210ms, speed drops to 3 Mbps
        // EMA: warm = 0.5*100 + 0.5*210 = 155 (>=150), speed = 0.5*15 + 0.5*3 = 9.0 -> enters Degraded!
        let u2 = eng.update_from_round(&[200.0, 205.0, 210.0, 215.0, 220.0], &[2.5, 3.0, 3.5], 1200);
        assert_eq!(u2.current, Regime::Degraded);
        assert!(u2.transitioned);
        assert_eq!(eng.regime_since, 1200);

        // Boundary hover: warm = 135ms, speed = 7.0 Mbps (inside hysteresis band: 130<w<150, 6<s<8)
        // MUST stay Degraded (zero oscillation!)
        let u3 = eng.update_from_round(&[115.0, 120.0, 125.0, 130.0, 135.0], &[6.0, 6.5, 7.0], 1300);
        // ema_w = 0.5*155 + 0.5*125 = 140 (> 130), ema_s = 0.5*9 + 0.5*6.5 = 7.75 (< 8.0)
        assert_eq!(u3.current, Regime::Degraded);
        assert!(!u3.transitioned);

        // Full recovery: warm = 100ms, speed = 12 Mbps -> ema_w = 120 (<=130) && ema_s = 9.875 (>=8.0)
        let u4 = eng.update_from_round(&[96.0, 98.0, 100.0, 102.0, 104.0], &[11.0, 12.0, 13.0], 1400);
        assert_eq!(u4.current, Regime::Normal);
        assert!(u4.transitioned);
        assert_eq!(eng.regime_since, 1400);
    }

    #[test]
    fn speed_collapse_alone_triggers_degraded_even_with_low_latency() {
        let mut eng = RegimeEngine::from_persisted(Regime::Normal, 105.0, 7.0, 1000);
        // Latency still crisp (105ms) but throughput collapses to 3.0 Mbps -> ema_s = 5.0 < 6.0
        let u = eng.update_from_round(&[100.0, 105.0, 110.0], &[2.5, 3.0, 3.5], 2000);
        assert_eq!(u.current, Regime::Degraded);
        assert!(u.transitioned);
    }

    #[test]
    fn health_5seed_cohort_proactively_triggers_degraded() {
        let mut eng = RegimeEngine::from_persisted(Regime::Normal, 105.0, 12.0, 1000);
        let u = eng.update_from_health_cohort(&[180.0, 195.0, 200.0, 210.0, 230.0], 2500);
        assert_eq!(u.current, Regime::Degraded);
        assert!(u.transitioned);
        assert!((u.env_warm_ms - 200.0).abs() < 1e-6);
    }
}
