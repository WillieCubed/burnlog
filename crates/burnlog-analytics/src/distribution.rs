//! Session cost percentiles, concentration shares, and cost per user prompt.

use serde::Serialize;

/// Skew and tail-concentration statistics across deduplicated session costs.
#[derive(Debug, Clone, Default, Serialize)]
pub struct CostDistribution {
    pub session_count: usize,
    pub p50_usd: f64,
    pub p90_usd: f64,
    pub p99_usd: f64,
    pub top_1pct_share_pct: f64,
    pub top_5pct_share_pct: f64,
    pub avg_cost_per_user_prompt: Option<f64>,
}

/// Compute distribution stats from `(session_cost_usd, user_prompts)` pairs.
pub fn compute_distribution(sessions: &[(f64, u64)]) -> CostDistribution {
    if sessions.is_empty() {
        return CostDistribution::default();
    }
    let mut costs: Vec<f64> = sessions.iter().map(|(c, _)| c.max(0.0)).collect();
    costs.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let total_cost: f64 = costs.iter().sum();

    let mut prompt_cost = 0.0f64;
    let mut total_prompts = 0u64;
    for &(cost, prompts) in sessions {
        if prompts > 0 {
            prompt_cost += cost.max(0.0);
            total_prompts = total_prompts.saturating_add(prompts);
        }
    }

    CostDistribution {
        session_count: costs.len(),
        p50_usd: percentile(&costs, 0.50),
        p90_usd: percentile(&costs, 0.90),
        p99_usd: percentile(&costs, 0.99),
        top_1pct_share_pct: top_share_pct(&costs, total_cost, 0.01),
        top_5pct_share_pct: top_share_pct(&costs, total_cost, 0.05),
        avg_cost_per_user_prompt: if total_prompts > 0 {
            Some(prompt_cost / total_prompts as f64)
        } else {
            None
        },
    }
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    let n = sorted.len();
    if n == 0 {
        return 0.0;
    }
    if n == 1 {
        return sorted[0];
    }
    let pos = p.clamp(0.0, 1.0) * (n - 1) as f64;
    let lo = pos.floor() as usize;
    let hi = pos.ceil() as usize;
    if lo == hi {
        sorted[lo]
    } else {
        let frac = pos - lo as f64;
        sorted[lo] + frac * (sorted[hi] - sorted[lo])
    }
}

fn top_share_pct(sorted_asc: &[f64], total_cost: f64, frac: f64) -> f64 {
    let n = sorted_asc.len();
    if n == 0 || total_cost <= 0.0 {
        return 0.0;
    }
    let k = ((n as f64 * frac).ceil() as usize).clamp(1, n);
    let top_sum: f64 = sorted_asc[n - k..].iter().sum();
    top_sum / total_cost * 100.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_percentiles_tail_shares_and_prompt_cost() {
        // 100 sessions: 95 at $1, 4 at $5, 1 at $100 => total $215
        let mut sessions: Vec<(f64, u64)> = (0..95).map(|_| (1.0, 2)).collect();
        sessions.extend((0..4).map(|_| (5.0, 5)));
        sessions.push((100.0, 0)); // excluded from avg_cost_per_user_prompt

        let dist = compute_distribution(&sessions);
        assert_eq!(dist.session_count, 100);
        assert!((dist.p50_usd - 1.0).abs() < 1e-6);
        assert!((dist.p90_usd - 1.0).abs() < 1e-6);
        assert!((dist.p99_usd - 5.95).abs() < 1e-6);
        assert!((dist.top_1pct_share_pct - (100.0 / 215.0 * 100.0)).abs() < 1e-6);
        assert!((dist.top_5pct_share_pct - (120.0 / 215.0 * 100.0)).abs() < 1e-6);
        // Only sessions with prompts > 0: cost = 95*1 + 4*5 = 115, prompts = 190 + 20 = 210
        assert!((dist.avg_cost_per_user_prompt.unwrap() - (115.0 / 210.0)).abs() < 1e-6);
    }

    #[test]
    fn handles_empty_and_zero_prompt_inputs() {
        let empty = compute_distribution(&[]);
        assert_eq!(empty.session_count, 0);
        assert_eq!(empty.avg_cost_per_user_prompt, None);

        let single = compute_distribution(&[(4.5, 0)]);
        assert_eq!(single.session_count, 1);
        assert!((single.p50_usd - 4.5).abs() < 1e-9);
        assert!((single.top_1pct_share_pct - 100.0).abs() < 1e-9);
        assert_eq!(single.avg_cost_per_user_prompt, None);
    }
}
