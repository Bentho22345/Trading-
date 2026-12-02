//! Shadow fills: what we would have received, priced from the same plan
//! the live path would send (local quote for native venues, Jupiter's
//! quoted outAmount otherwise), net of the fees we would have paid.
use crate::fees::FeePlan;
use crate::plan::ExecPlan;
use mirror_common::types::Side;

#[derive(Debug, Clone, PartialEq)]
pub struct ShadowFill {
    pub side: Side,
    /// Buy: lamports spent incl. fees/tip. Sell: lamports received net.
    pub sol: u64,
    pub tokens: u64,
    pub fees: u64,
    pub price: f64,
}

pub fn fill(plan: &ExecPlan, fees: &FeePlan, needs_ata_rent: bool) -> ShadowFill {
    let rent = if needs_ata_rent { crate::fees::TOKEN_ACCOUNT_RENT } else { 0 };
    match plan.side {
        Side::Buy => {
            let sol = plan.amount_in + fees.total + rent;
            ShadowFill { side: Side::Buy, sol, tokens: plan.expected_out, fees: fees.total, price: plan.amount_in as f64 / plan.expected_out.max(1) as f64 }
        }
        Side::Sell => {
            let net = plan.expected_out.saturating_sub(fees.total);
            ShadowFill { side: Side::Sell, sol: net, tokens: plan.amount_in, fees: fees.total, price: plan.expected_out as f64 / plan.amount_in.max(1) as f64 }
        }
    }
}
