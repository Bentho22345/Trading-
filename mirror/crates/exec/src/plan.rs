//! Planning: turn "buy X lamports of mint M" / "sell T tokens of M" into
//! instructions + expected/min output, from in-memory state only (no RPC).
//! Native builders: pump curve (v3) and PumpSwap (v2, WSOL-quoted,
//! non-cashback). Everything else → Jupiter `/build` (async, HTTP).
use crate::jupiter::{Jupiter, Route};
use mirror_common::config::ExecCfg;
use mirror_common::ids::{self, pk};
use mirror_common::types::{Side, Venue};
use mirror_common::Pubkey;
use mirror_state::State;
use mirror_venues::pump::{self, with_slippage_down, CurveCtx};
use mirror_venues::pumpswap::{self, PoolCtx};
use mirror_venues::Programs;
use rand::seq::IndexedRandom;
use solana_sdk::instruction::Instruction;
use solana_sdk::message::AddressLookupTableAccount;
use std::str::FromStr;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteKind {
    Native,
    Jupiter,
}

#[derive(Debug, Clone)]
pub struct ExecPlan {
    pub venue: Venue,
    pub route: RouteKind,
    pub side: Side,
    pub mint: Pubkey,
    /// Lamports in (buy) or tokens in (sell).
    pub amount_in: u64,
    /// Tokens out (buy) or lamports out (sell), from the local quote.
    pub expected_out: u64,
    pub min_out: u64,
    pub ixs: Vec<Instruction>,
    pub alts: Vec<AddressLookupTableAccount>,
    pub cu_limit: u32,
}

impl ExecPlan {
    /// Our expected price in lamports per base unit.
    pub fn expected_price(&self) -> Option<f64> {
        match self.side {
            Side::Buy if self.expected_out > 0 => Some(self.amount_in as f64 / self.expected_out as f64),
            Side::Sell if self.amount_in > 0 => Some(self.expected_out as f64 / self.amount_in as f64),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum PlanError {
    /// No native route; caller may try Jupiter.
    NotNative(String),
    NoState(String),
    ZeroOut,
    Jupiter(String),
    /// Mayhem-mode coin: never traded, by any route (operator decision
    /// 2026-12-02; some mayhem trades break constant-product pricing, see
    /// venues/tests/trade_event.rs).
    Mayhem,
}

pub struct Planner {
    pub progs: Programs,
    pub state: Arc<State>,
    pub me: Pubkey,
    pub jupiter: Option<Jupiter>,
}

fn pick<T: Copy>(v: &[T]) -> Option<T> {
    v.choose(&mut rand::rng()).copied()
}

impl Planner {
    pub fn plan_native(&self, cfg: &ExecCfg, side: Side, venue: Venue, mint: &Pubkey, pool: &Pubkey, token_program: &Pubkey, amount_in: u64) -> Result<ExecPlan, PlanError> {
        match venue {
            Venue::PumpCurve => self.plan_curve(cfg, side, mint, token_program, amount_in),
            Venue::PumpSwap => self.plan_pumpswap(cfg, side, mint, pool, token_program, amount_in),
            v => Err(PlanError::NotNative(format!("{v} has no native builder"))),
        }
    }

    fn plan_curve(&self, cfg: &ExecCfg, side: Side, mint: &Pubkey, token_program: &Pubkey, amount_in: u64) -> Result<ExecPlan, PlanError> {
        let entry = self.state.curve_for_mint(&self.progs, mint).ok_or_else(|| PlanError::NoState("bonding curve not in state".into()))?;
        let c = &entry.curve;
        if c.complete {
            return Err(PlanError::NotNative("curve complete (migrated)".into()));
        }
        if c.is_mayhem_mode {
            return Err(PlanError::Mayhem);
        }
        if c.is_cashback_coin {
            return Err(PlanError::NotNative("cashback coin (v3 unsupported)".into()));
        }
        if !c.is_sol_curve() {
            return Err(PlanError::NotNative("non-SOL curve".into()));
        }
        let fc = self.state.pools.curve_fee_config.read().clone().ok_or_else(|| PlanError::NoState("pump fee config not loaded".into()))?;
        // TODO_VERIFY: creator_fee_configurable lives in pump Global (not parsed yet); false = schedule fees.
        let fees = fc.curve_fees(c, false);
        let recipients: Vec<Pubkey> = ids::PUMP_BUYBACK_FEE_RECIPIENTS.iter().map(|s| Pubkey::from_str(s).unwrap()).collect();
        let ctx = CurveCtx { program: self.progs.pump_curve, fee_program: self.progs.pump_fees, mint: *mint, base_token_program: *token_program, buyback_fee_recipient: pick(&recipients).unwrap() };
        let (expected, min, ixs) = match side {
            Side::Buy => {
                let out = pump::quote_buy_exact_in(c, &fees, amount_in);
                let min = with_slippage_down(out, cfg.slippage_buy_bps);
                (out, min, vec![pump::ix_create_ata_idempotent(&self.me, &self.me, mint, token_program), pump::ix_buy_exact_quote_in_v3(&ctx, &self.me, amount_in, min)])
            }
            Side::Sell => {
                let out = pump::quote_sell(c, &fees, amount_in);
                let min = with_slippage_down(out, cfg.slippage_sell_bps);
                (out, min, vec![pump::ix_sell_v3(&ctx, &self.me, amount_in, min)])
            }
        };
        if expected == 0 {
            return Err(PlanError::ZeroOut);
        }
        Ok(ExecPlan { venue: Venue::PumpCurve, route: RouteKind::Native, side, mint: *mint, amount_in, expected_out: expected, min_out: min, ixs, alts: vec![], cu_limit: cfg.cu_limit_pump_curve })
    }

    fn plan_pumpswap(&self, cfg: &ExecCfg, side: Side, mint: &Pubkey, pool_addr: &Pubkey, token_program: &Pubkey, amount_in: u64) -> Result<ExecPlan, PlanError> {
        let e = self.state.pools.amm.get(pool_addr).map(|e| e.clone()).ok_or_else(|| PlanError::NoState("pumpswap pool not in state".into()))?;
        if e.pool.is_mayhem_mode {
            return Err(PlanError::Mayhem);
        }
        if !e.pool.native_supported() {
            return Err(PlanError::NotNative("inverted or cashback pool".into()));
        }
        if e.pool.base_mint != *mint {
            return Err(PlanError::NotNative("pool base mint mismatch".into()));
        }
        let r = e.reserves().ok_or_else(|| PlanError::NoState("pool reserves not streamed yet".into()))?;
        let g = self.state.pools.amm_global.read().clone().ok_or_else(|| PlanError::NoState("amm global config not loaded".into()))?;
        let fc = self.state.pools.amm_fee_config.read().clone();
        let supply = self.state.pools.mints.get(mint).map(|m| m.1).unwrap_or(pump::DEFAULT_SUPPLY);
        let fees = pumpswap::pool_fees(&e.pool, &r, supply, fc.as_ref(), &g);
        let buyback = pick(&g.buyback_fee_recipients).ok_or_else(|| PlanError::NoState("no buyback recipients".into()))?;
        let ctx = PoolCtx {
            program: self.progs.pump_amm,
            fee_program: self.progs.pump_fees,
            pool_address: *pool_addr,
            pool: e.pool.clone(),
            base_token_program: *token_program,
            quote_token_program: pk::TOKEN_PROGRAM(),
            buyback_wallet: buyback,
        };
        let (expected, min, ixs) = match side {
            Side::Buy => {
                let out = pumpswap::quote_buy_exact_in(&e.pool, &r, &fees, amount_in);
                let min = with_slippage_down(out, cfg.slippage_buy_bps);
                (out, min, pumpswap::build_buy(&ctx, &self.me, amount_in, min))
            }
            Side::Sell => {
                let out = pumpswap::quote_sell(&e.pool, &r, &fees, amount_in);
                let min = with_slippage_down(out, cfg.slippage_sell_bps);
                (out, min, pumpswap::build_sell(&ctx, &self.me, amount_in, min))
            }
        };
        let ixs = ixs.ok_or_else(|| PlanError::NotNative("pool not native".into()))?;
        if expected == 0 {
            return Err(PlanError::ZeroOut);
        }
        Ok(ExecPlan { venue: Venue::PumpSwap, route: RouteKind::Native, side, mint: *mint, amount_in, expected_out: expected, min_out: min, ixs, alts: vec![], cu_limit: cfg.cu_limit_pumpswap })
    }

    pub async fn plan_jupiter(&self, cfg: &ExecCfg, side: Side, venue: Venue, mint: &Pubkey, amount_in: u64, slippage_bps: u64) -> Result<ExecPlan, PlanError> {
        let j = self.jupiter.as_ref().ok_or_else(|| PlanError::Jupiter("jupiter fallback disabled".into()))?;
        let wsol = pk::WSOL_MINT();
        let (input, output) = match side {
            Side::Buy => (wsol, *mint),
            Side::Sell => (*mint, wsol),
        };
        let r: Route = j.build(&input, &output, amount_in, &self.me, slippage_bps).await.map_err(|e| PlanError::Jupiter(format!("{e:#}")))?;
        if r.out_amount == 0 {
            return Err(PlanError::ZeroOut);
        }
        Ok(ExecPlan {
            venue,
            route: RouteKind::Jupiter,
            side,
            mint: *mint,
            amount_in: r.in_amount,
            expected_out: r.out_amount,
            min_out: r.min_out,
            ixs: r.instructions,
            alts: r.alts,
            cu_limit: cfg.cu_limit_jupiter,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mirror_state::AccountUpdate;

    fn planner_with_curve() -> (Planner, Pubkey) {
        let progs = Programs::mainnet();
        let me = Pubkey::new_unique();
        let state = Arc::new(State::new(me, [], &progs));
        let mint = Pubkey::new_unique();
        let curve_addr = mirror_venues::pda::pump_bonding_curve(&progs.pump_curve, &mint);
        let mut d = pump::BONDING_CURVE_DISC.to_vec();
        for v in [1_073_000_000_000_000u64, 30_000_000_000, 793_100_000_000_000, 0, pump::DEFAULT_SUPPLY] {
            d.extend_from_slice(&v.to_le_bytes());
        }
        d.push(0); // complete
        d.extend_from_slice(Pubkey::new_unique().as_ref()); // creator
        d.extend_from_slice(&[0, 0]); // mayhem, cashback
        d.extend_from_slice(&[0u8; 32]); // quote mint default → SOL
        state.apply(&AccountUpdate { pubkey: curve_addr, owner: progs.pump_curve, lamports: 1, data: d, slot: 1 });
        let fee_addr = mirror_venues::pda::pump_fee_config(&progs.pump_fees, &progs.pump_curve);
        let mut f = pump::FEE_CONFIG_DISC.to_vec();
        f.push(0);
        f.extend_from_slice(&[0u8; 32]);
        for v in [0u64, 95, 30] {
            f.extend_from_slice(&v.to_le_bytes());
        }
        f.extend_from_slice(&0u32.to_le_bytes());
        state.apply(&AccountUpdate { pubkey: fee_addr, owner: progs.pump_fees, lamports: 1, data: f, slot: 1 });
        (Planner { progs, state, me, jupiter: None }, mint)
    }

    #[test]
    fn curve_buy_and_sell_plans() {
        let (p, mint) = planner_with_curve();
        let cfg = ExecCfg::default();
        let buy = p.plan_native(&cfg, Side::Buy, Venue::PumpCurve, &mint, &Pubkey::default(), &pk::TOKEN_2022_PROGRAM(), 100_000_000).unwrap();
        assert_eq!(buy.ixs.len(), 2);
        assert!(buy.min_out < buy.expected_out && buy.expected_out > 0);
        assert_eq!(buy.min_out, with_slippage_down(buy.expected_out, cfg.slippage_buy_bps));
        let spec = mirror_venues::tables::lookup(Venue::PumpCurve, &buy.ixs[1].data, buy.ixs[1].accounts.len()).unwrap();
        assert_eq!(spec.name, "buy_exact_quote_in_v3");
        let sell = p.plan_native(&cfg, Side::Sell, Venue::PumpCurve, &mint, &Pubkey::default(), &pk::TOKEN_2022_PROGRAM(), buy.expected_out).unwrap();
        assert!(sell.expected_out < 100_000_000);
        assert!(matches!(p.plan_native(&cfg, Side::Buy, Venue::RaydiumCpmm, &mint, &mint, &mint, 1), Err(PlanError::NotNative(_))));
        assert!(matches!(p.plan_native(&cfg, Side::Buy, Venue::PumpCurve, &Pubkey::new_unique(), &mint, &mint, 1), Err(PlanError::NoState(_))));
        // mayhem curve → refused outright
        let addr = mirror_venues::pda::pump_bonding_curve(&p.progs.pump_curve, &mint);
        p.state.pools.curves.get_mut(&addr).unwrap().curve.is_mayhem_mode = true;
        assert_eq!(p.plan_native(&cfg, Side::Buy, Venue::PumpCurve, &mint, &Pubkey::default(), &pk::TOKEN_2022_PROGRAM(), 1_000_000).unwrap_err(), PlanError::Mayhem);
    }
}
