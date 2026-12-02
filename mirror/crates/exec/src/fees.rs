//! Priority fee, tip and sender-tier selection.
//! Helius Sender (docs, 2026-12-02): every tx needs a tip to a designated
//! account AND a compute-unit price. Sender Max min tip 0.001 SOL (priority
//! buffer, all paths); SWQOS-only min 0.000005 SOL (`swqos_only=true`).
use mirror_common::config::{ExecCfg, SenderKind};
use mirror_common::sol_to_lamports;

pub const SENDER_MAX_MIN_TIP: u64 = 1_000_000;
pub const SENDER_SWQOS_MIN_TIP: u64 = 5_000;
pub const BASE_FEE_PER_SIG: u64 = 5_000;
/// Rent for a new token account (165 bytes). Refundable on close.
pub const TOKEN_ACCOUNT_RENT: u64 = 2_039_280;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FeePlan {
    pub tier: Option<SenderKind>,
    pub tip: u64,
    pub cu_price: u64,
    pub cu_limit: u32,
    /// Network fee + priority + tip (excludes refundable rent).
    pub total: u64,
}

pub fn priority_lamports(cu_price_micro: u64, cu_limit: u32) -> u64 {
    (cu_price_micro as u128 * cu_limit as u128).div_ceil(1_000_000) as u64
}

/// Choose tier/tip for a trade of `trade_lamports`. With `auto_sender_tier`,
/// Sender Max is used only when its minimum tip fits the fee budget.
pub fn plan(cfg: &ExecCfg, trade_lamports: u64, is_sell: bool, cu_limit: u32, network_cu_price: Option<u64>, max_fee_ratio: f64) -> FeePlan {
    let mut cu_price = network_cu_price.unwrap_or(cfg.priority_fee_micro_lamports).max(cfg.priority_fee_micro_lamports);
    if is_sell {
        cu_price = (cu_price as f64 * cfg.sell_urgency_mult) as u64;
    }
    cu_price = cu_price.min(cfg.max_priority_fee_micro_lamports);
    let cu_limit = (cu_limit as u64 * (100 + cfg.cu_margin_pct) / 100).min(1_400_000) as u32;
    let fixed = BASE_FEE_PER_SIG + priority_lamports(cu_price, cu_limit);
    let budget = (trade_lamports as f64 * max_fee_ratio) as u64;
    let want = ((trade_lamports as f64 * cfg.tip_ratio) as u64).min(sol_to_lamports(cfg.max_tip_sol));
    let has = |k| cfg.senders.contains(&k);
    let (tier, tip) = if has(SenderKind::HeliusSenderMax) || has(SenderKind::HeliusSenderSwqos) {
        let max_ok = has(SenderKind::HeliusSenderMax) && (!cfg.auto_sender_tier || fixed + SENDER_MAX_MIN_TIP <= budget || is_sell);
        if max_ok {
            (Some(SenderKind::HeliusSenderMax), want.max(SENDER_MAX_MIN_TIP))
        } else {
            (Some(SenderKind::HeliusSenderSwqos), want.max(SENDER_SWQOS_MIN_TIP))
        }
    } else {
        (None, 0)
    };
    let tip = tip.min(sol_to_lamports(cfg.max_tip_sol).max(if tier == Some(SenderKind::HeliusSenderMax) { SENDER_MAX_MIN_TIP } else { SENDER_SWQOS_MIN_TIP }));
    FeePlan { tier, tip, cu_price, cu_limit, total: fixed + tip }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tiering() {
        let cfg = ExecCfg::default();
        // 0.25 SOL buy: 3% budget = 7.5M → Sender Max fits.
        let p = plan(&cfg, 250_000_000, false, 150_000, None, 0.03);
        assert_eq!(p.tier, Some(SenderKind::HeliusSenderMax));
        assert!(p.tip >= SENDER_MAX_MIN_TIP);
        // 0.02 SOL buy: budget 0.6M < 1M min tip → SWQOS.
        let p = plan(&cfg, 20_000_000, false, 150_000, None, 0.03);
        assert_eq!(p.tier, Some(SenderKind::HeliusSenderSwqos));
        assert!(p.tip >= SENDER_SWQOS_MIN_TIP && p.tip < SENDER_MAX_MIN_TIP);
        // sells always take the fast path
        assert_eq!(plan(&cfg, 20_000_000, true, 150_000, None, 0.03).tier, Some(SenderKind::HeliusSenderMax));
        assert_eq!(priority_lamports(200_000, 150_000), 30_000);
        let p = plan(&cfg, 250_000_000, true, 150_000, Some(50_000_000), 0.03);
        assert_eq!(p.cu_price, cfg.max_priority_fee_micro_lamports);
    }
}
