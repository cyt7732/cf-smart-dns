pub mod regime;
pub mod score;
pub mod seed;
pub mod speed_gate;
pub mod subnet;
pub mod switch;

pub fn median(values: &[f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let mid = sorted.len() / 2;
    if sorted.len() % 2 == 1 {
        Some(sorted[mid])
    } else {
        Some((sorted[mid - 1] + sorted[mid]) / 2.0)
    }
}

/// Linear-interpolated percentile `p` in `[0.0, 1.0]`.
pub fn percentile(values: &[f64], p: f64) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let clamped_p = p.clamp(0.0, 1.0);
    let k = (sorted.len() - 1) as f64 * clamped_p;
    let lo = k.floor() as usize;
    let hi = (lo + 1).min(sorted.len() - 1);
    let frac = k - lo as f64;
    Some(sorted[lo] + (sorted[hi] - sorted[lo]) * frac)
}

/// Compute `(median, cv)` for a non-empty sample slice.
pub fn analyze_samples(values: &[f64]) -> (f64, f64) {
    let Some(med) = median(values) else {
        return (0.0, 0.0);
    };
    if values.len() < 2 {
        return (med, 0.0);
    }
    let mean = values.iter().sum::<f64>() / values.len() as f64;
    if mean <= 0.0 {
        return (med, 0.0);
    }
    let variance = values
        .iter()
        .map(|x| {
            let d = x - mean;
            d * d
        })
        .sum::<f64>()
        / values.len() as f64;
    (med, variance.sqrt() / mean)
}
