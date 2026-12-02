//! Proportional sizing (spec §5.5). Pure functions, no I/O: the hot path
//! calls these with numbers already in memory.
//!
//! Buy:  f_buy  = leader_spent / leader_basis          (leader's fraction of SOL)
//!       size   = f_buy × B × w_mult, then clamps
//! Sell: f_sell = tokens_sold / leader_tokens_before   (leader's fraction of holdings)
//!       ≥ full_exit_threshold, or leader left with dust → 100%
use mirror_common::config::{ChaseGuard, SizingCfg};
use mirror_common::{lamports_to_sol, sol_to_lamports};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum SkipReason {
    LeaderBasisZero,
    BelowMinTrade,
    FeeRatio,
    ChaseGuard,
    NoBankroll,
    CapExhausted,
    NothingToSell,
}

impl SkipReason {
    pub fn as_str(&self) -> &'static str {
        match self {
            SkipReason::LeaderBasisZero => "leader_basis_zero",
            SkipReason::BelowMinTrade => "below_min_trade",
            SkipReason::FeeRatio => "fee_ratio",
            SkipReason::ChaseGuard => "chase_guard",
            SkipReason::NoBankroll => "no_bankroll",
            SkipReason::CapExhausted => "cap_exhausted",
            SkipReason::NothingToSell => "nothing_to_sell",
        }
    }
}

/// Our bankroll B in lamports.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Wallet {
    pub sol: u64,
    pub wsol: u64,
    /// Cost basis of open positions (dynamic bankroll counts it).
    pub open_cost: u64,
}

pub fn bankroll(cfg: &SizingCfg, w: &Wallet) -> u64 {
    match cfg.bankroll_mode {
        mirror_common::config::BankrollMode::Fixed => sol_to_lamports(cfg.fixed_bankroll_sol),
        mirror_common::config::BankrollMode::Dynamic => {
            let free = w.sol + if cfg.include_wsol { w.wsol } else { 0 };
            (free + w.open_cost).saturating_sub(sol_to_lamports(cfg.reserve_sol))
        }
    }
}

/// SOL we can actually spend right now (never touches the reserve).
pub fn spendable(cfg: &SizingCfg, w: &Wallet) -> u64 {
    let free = w.sol + if cfg.include_wsol { w.wsol } else { 0 };
    free.saturating_sub(sol_to_lamports(cfg.reserve_sol))
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BuyInput {
    pub leader_spent: u64,
    /// Leader's SOL (+WSOL) before the trade.
    pub leader_basis: u64,
    pub w_mult: f64,
    pub bankroll: u64,
    pub spendable: u64,
    /// Remaining room under per-leader / per-mint caps (lamports).
    pub cap_room: u64,
    /// Estimated fixed costs of our tx (network fee + priority + tip + rent).
    pub est_fixed_costs: u64,
    /// (our expected price / leader price − 1) × 100, if known.
    pub entry_premium_pct: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BuyDecision {
    pub f_buy: f64,
    /// Our fraction of B actually used.
    pub my_fraction: f64,
    pub lamports: u64,
    pub clamped_max: bool,
    pub scaled_by_chase: bool,
}

pub fn size_buy(cfg: &SizingCfg, i: &BuyInput) -> Result<BuyDecision, SkipReason> {
    if i.leader_basis == 0 {
        return Err(SkipReason::LeaderBasisZero);
    }
    if i.bankroll == 0 || i.spendable == 0 {
        return Err(SkipReason::NoBankroll);
    }
    let f_buy = (i.leader_spent as f64 / i.leader_basis as f64).clamp(0.0, 1.0);
    let w = if i.w_mult.is_finite() { i.w_mult.max(0.0) } else { 0.0 };
    let mut size = f_buy * i.bankroll as f64 * w;
    let mut scaled = false;
    if let Some(p) = i.entry_premium_pct {
        if p > cfg.max_entry_premium_pct {
            match cfg.chase_guard {
                ChaseGuard::Skip => return Err(SkipReason::ChaseGuard),
                ChaseGuard::ScaleDown => {
                    // Linear: at the limit 100%, at twice the limit 0.
                    let k = (2.0 - p / cfg.max_entry_premium_pct.max(1e-9)).clamp(0.0, 1.0);
                    size *= k;
                    scaled = true;
                }
            }
        }
    }
    let max = sol_to_lamports(cfg.max_trade_sol) as f64;
    let clamped_max = size > max;
    size = size.min(max).min(i.spendable as f64);
    if i.cap_room == 0 {
        return Err(SkipReason::CapExhausted);
    }
    size = size.min(i.cap_room as f64);
    let lamports = size.floor() as u64;
    if lamports < sol_to_lamports(cfg.min_trade_sol) {
        return Err(SkipReason::BelowMinTrade);
    }
    if i.est_fixed_costs as f64 > cfg.max_fee_ratio * lamports as f64 {
        return Err(SkipReason::FeeRatio);
    }
    Ok(BuyDecision { f_buy, my_fraction: lamports as f64 / i.bankroll as f64, lamports, clamped_max, scaled_by_chase: scaled })
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SellInput {
    pub leader_sold: u64,
    pub leader_tokens_before: u64,
    pub leader_tokens_after: u64,
    /// Our tokens in the lots that follow this leader+mint.
    pub my_tokens: u64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SellDecision {
    pub f_sell: f64,
    pub tokens: u64,
    pub full_exit: bool,
}

pub fn size_sell(cfg: &SizingCfg, i: &SellInput) -> Result<SellDecision, SkipReason> {
    if i.my_tokens == 0 {
        return Err(SkipReason::NothingToSell);
    }
    if i.leader_tokens_before == 0 {
        // We hold but the leader had nothing recorded: treat as full exit.
        return Ok(SellDecision { f_sell: 1.0, tokens: i.my_tokens, full_exit: true });
    }
    let f_sell = (i.leader_sold as f64 / i.leader_tokens_before as f64).clamp(0.0, 1.0);
    let dust = (i.leader_tokens_after as f64) < cfg.leader_dust_ratio * i.leader_tokens_before as f64;
    let full_exit = f_sell >= cfg.full_exit_threshold || dust;
    let tokens = if full_exit { i.my_tokens } else { ((i.my_tokens as f64) * f_sell).floor() as u64 };
    if tokens == 0 {
        return Err(SkipReason::NothingToSell);
    }
    Ok(SellDecision { f_sell: if full_exit { 1.0 } else { f_sell }, tokens: tokens.min(i.my_tokens), full_exit })
}

/// Tip for a trade: ratio of size, clamped to [min_tip, max_tip].
pub fn tip_lamports(trade_lamports: u64, tip_ratio: f64, min_tip: u64, max_tip_sol: f64) -> u64 {
    let t = (trade_lamports as f64 * tip_ratio) as u64;
    t.clamp(min_tip, sol_to_lamports(max_tip_sol).max(min_tip))
}

/// Tracking error in bps: (ours / leader − 1) × 10_000; positive = worse.
pub fn tracking_error_bps(side_buy: bool, leader_price: f64, our_price: f64) -> f64 {
    if leader_price <= 0.0 {
        return 0.0;
    }
    let r = our_price / leader_price - 1.0;
    if side_buy { r * 10_000.0 } else { -r * 10_000.0 }
}

pub fn fmt_sol(l: u64) -> String {
    format!("{:.4}", lamports_to_sol(l))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn cfg() -> SizingCfg {
        SizingCfg::default()
    }

    fn input(spent: u64, basis: u64) -> BuyInput {
        BuyInput {
            leader_spent: spent,
            leader_basis: basis,
            w_mult: 1.0,
            bankroll: 2_000_000_000,
            spendable: 2_000_000_000,
            cap_room: u64::MAX,
            est_fixed_costs: 100_000,
            entry_premium_pct: None,
        }
    }

    #[test]
    fn proportional_example() {
        // Leader spends 10% of 50 SOL; B = 2 SOL → 0.2 SOL.
        let d = size_buy(&cfg(), &input(5_000_000_000, 50_000_000_000)).unwrap();
        assert_eq!(d.lamports, 200_000_000);
        assert!((d.f_buy - 0.1).abs() < 1e-12);
    }

    #[test]
    fn clamps_and_skips() {
        let c = cfg();
        assert_eq!(size_buy(&c, &input(50_000_000_000, 50_000_000_000)).unwrap().lamports, 250_000_000);
        assert_eq!(size_buy(&c, &input(1_000_000, 50_000_000_000)), Err(SkipReason::BelowMinTrade));
        let mut i = input(5_000_000_000, 50_000_000_000);
        i.est_fixed_costs = 10_000_000;
        assert_eq!(size_buy(&c, &i), Err(SkipReason::FeeRatio));
        i.est_fixed_costs = 0;
        i.entry_premium_pct = Some(20.0);
        assert_eq!(size_buy(&c, &i), Err(SkipReason::ChaseGuard));
        assert_eq!(size_buy(&c, &input(1, 0)), Err(SkipReason::LeaderBasisZero));
    }

    #[test]
    fn sell_rules() {
        let c = cfg();
        let s = |sold, before, after, mine| size_sell(&c, &SellInput { leader_sold: sold, leader_tokens_before: before, leader_tokens_after: after, my_tokens: mine });
        assert_eq!(s(50, 100, 50, 1000).unwrap().tokens, 500);
        assert!(s(98, 100, 2, 1000).unwrap().full_exit);
        assert_eq!(s(999_999, 1_000_000, 1, 1000).unwrap().tokens, 1000); // dust
        assert_eq!(s(10, 100, 90, 0), Err(SkipReason::NothingToSell));
    }

    proptest! {
        #[test]
        fn buy_never_exceeds_limits(spent in 0u64..10_000_000_000_000, basis in 1u64..10_000_000_000_000,
                                    w in 0.0f64..10.0, bank in 1u64..100_000_000_000, spend in 1u64..100_000_000_000,
                                    room in 0u64..10_000_000_000, prem in proptest::option::of(-50.0f64..100.0)) {
            let c = cfg();
            let i = BuyInput { leader_spent: spent, leader_basis: basis, w_mult: w, bankroll: bank, spendable: spend,
                               cap_room: room, est_fixed_costs: 50_000, entry_premium_pct: prem };
            if let Ok(d) = size_buy(&c, &i) {
                prop_assert!(d.lamports <= sol_to_lamports(c.max_trade_sol));
                prop_assert!(d.lamports >= sol_to_lamports(c.min_trade_sol));
                prop_assert!(d.lamports <= spend);
                prop_assert!(d.lamports <= room);
                prop_assert!((d.lamports as f64) <= (spent.min(basis) as f64 / basis as f64) * bank as f64 * w + 1.0);
                prop_assert!(50_000.0 <= c.max_fee_ratio * d.lamports as f64);
                if let Some(p) = prem { prop_assert!(p <= c.max_entry_premium_pct); }
            }
        }

        #[test]
        fn sell_never_oversells(sold in 0u64..u64::MAX/4, before in 0u64..u64::MAX/4, mine in 0u64..u64::MAX/4) {
            let after = before.saturating_sub(sold);
            if let Ok(d) = size_sell(&cfg(), &SellInput { leader_sold: sold, leader_tokens_before: before, leader_tokens_after: after, my_tokens: mine }) {
                prop_assert!(d.tokens <= mine && d.tokens > 0);
                if d.full_exit { prop_assert_eq!(d.tokens, mine); }
            }
        }

        #[test]
        fn monotone_in_leader_spend(a in 1u64..1_000_000_000_000, b in 1u64..1_000_000_000_000, basis in 1_000_000_000_000u64..2_000_000_000_000) {
            let (lo, hi) = (a.min(b), a.max(b));
            let c = cfg();
            let x = size_buy(&c, &input(lo, basis)).map(|d| d.lamports).unwrap_or(0);
            let y = size_buy(&c, &input(hi, basis)).map(|d| d.lamports).unwrap_or(0);
            prop_assert!(x <= y);
        }
    }
}
